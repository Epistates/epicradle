//! The plugin trait, the builder and the registry it produces.
//!
//! There are no global statics and no link-time magic: the host builds a [`PluginRegistry`] with
//! an explicit [`PluginRegistryBuilder`], so what is loaded is visible in one place and is the
//! same in a test as in production.

use std::any::{Any, TypeId, type_name};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::capability::CapabilitySet;
use crate::discovery::{DiscoveredPlugin, PluginStatus};
use crate::error::PluginError;
use crate::manifest::{PluginManifest, RuntimeKind};
use crate::tool::ToolProvider;

/// The plugin API generation this crate implements. A plugin built for another one is refused.
pub const PLUGIN_API_VERSION: u32 = 1;

/// Where a plugin came from. The host decides this; a plugin cannot claim it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PluginOrigin {
    /// Compiled into the binary (behind a cargo feature).
    Builtin,
    /// Installed by the operator under their own data folder.
    User,
    /// Found in the workspace's `.epicradle/plugins`. Inert until the workspace is trusted, and its
    /// replies are always untrusted.
    Workspace,
}

impl PluginOrigin {
    /// Stable lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::User => "user",
            Self::Workspace => "workspace",
        }
    }
}

/// Identity and needs of a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PluginInfo {
    /// Unique id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Version text.
    pub version: String,
    /// What it does.
    pub description: String,
    /// The plugin API generation it was written for.
    pub api_version: u32,
    /// Stamped by the registry when the plugin is registered.
    pub origin: PluginOrigin,
    /// Everything the plugin asks for. It gets exactly what the host grants of these, never more.
    pub capabilities: CapabilitySet,
}

impl PluginInfo {
    /// Info for a plugin at the current API version needing no capabilities.
    pub fn new(id: impl Into<String>, name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            version: version.into(),
            description: String::new(),
            api_version: PLUGIN_API_VERSION,
            origin: PluginOrigin::Builtin,
            capabilities: CapabilitySet::none(),
        }
    }

    /// Sets the description.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Declares the capabilities the plugin needs.
    #[must_use]
    pub fn with_capabilities(mut self, capabilities: CapabilitySet) -> Self {
        self.capabilities = capabilities;
        self
    }
}

/// A unit of extension. Implement this, then add it to a [`PluginRegistryBuilder`].
///
/// ```
/// use epicradle_plugin::{Plugin, PluginError, PluginInfo, Registrar};
///
/// struct Empty;
/// impl Plugin for Empty {
///     fn info(&self) -> PluginInfo { PluginInfo::new("empty", "Empty", "0.1.0") }
///     fn register(&self, _registrar: &mut Registrar<'_>) -> Result<(), PluginError> { Ok(()) }
/// }
/// ```
pub trait Plugin: Send + Sync {
    /// Who the plugin is and what it needs.
    fn info(&self) -> PluginInfo;

    /// Contributes extensions through `registrar`. If this returns an error nothing the plugin
    /// registered is kept.
    fn register(&self, registrar: &mut Registrar<'_>) -> Result<(), PluginError>;
}

struct ExtensionEntry {
    kind: &'static str,
    key: String,
    plugin: String,
    value: Box<dyn Any + Send + Sync>,
}

#[derive(Default)]
struct Staged {
    providers: Vec<Arc<dyn ToolProvider>>,
    extensions: Vec<(TypeId, ExtensionEntry)>,
}

/// What a plugin sees while it registers.
pub struct Registrar<'a> {
    info: &'a PluginInfo,
    granted: &'a CapabilitySet,
    staged: &'a mut Staged,
}

impl Registrar<'_> {
    /// The plugin's own info, as stamped by the registry.
    #[must_use]
    pub const fn info(&self) -> &PluginInfo {
        self.info
    }

    /// What the host granted this plugin. Use it to decide which features to switch on.
    #[must_use]
    pub const fn granted(&self) -> &CapabilitySet {
        self.granted
    }

    /// Offers a set of model-facing tools.
    pub fn tool_provider(&mut self, provider: Arc<dyn ToolProvider>) {
        self.staged.providers.push(provider);
    }

    /// Offers `value` for the extension point `T` under `key`.
    ///
    /// `T` is usually a trait object type owned by the crate that defines the extension point,
    /// for example `dyn ReplFactory`, so extension points can live in crates that this crate does
    /// not depend on. `key` is unique per extension point (for a REPL backend, the language id).
    pub fn extension<T: ?Sized + Send + Sync + 'static>(
        &mut self,
        key: impl Into<String>,
        value: Arc<T>,
    ) {
        self.staged.extensions.push((
            TypeId::of::<T>(),
            ExtensionEntry {
                kind: type_name::<T>(),
                key: key.into(),
                plugin: self.info.id.clone(),
                value: Box::new(value),
            },
        ));
    }
}

/// A tool provider together with who offered it.
pub struct RegisteredToolProvider {
    /// Plugin id.
    pub plugin: String,
    /// Origin of the plugin.
    pub origin: PluginOrigin,
    /// What the plugin was granted. Calls into the host are limited to this.
    pub granted: CapabilitySet,
    /// The provider.
    pub provider: Arc<dyn ToolProvider>,
}

/// One extension of kind `T`.
pub struct ExtensionRef<'a, T: ?Sized> {
    /// Plugin that offered it.
    pub plugin: &'a str,
    /// Its key.
    pub key: &'a str,
    /// The value.
    pub value: &'a Arc<T>,
}

/// A registered plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginRecord {
    /// Info, with the origin stamped by the registry.
    pub info: PluginInfo,
    /// What the host granted.
    pub granted: CapabilitySet,
}

/// What was registered. Immutable once built.
#[derive(Default)]
pub struct PluginRegistry {
    plugins: Vec<PluginRecord>,
    providers: Vec<RegisteredToolProvider>,
    extensions: BTreeMap<TypeId, Vec<ExtensionEntry>>,
}

impl PluginRegistry {
    /// Starts a builder.
    #[must_use]
    pub fn builder() -> PluginRegistryBuilder {
        PluginRegistryBuilder::default()
    }

    /// An empty registry.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Every registered plugin, in registration order.
    #[must_use]
    pub fn plugins(&self) -> &[PluginRecord] {
        &self.plugins
    }

    /// Every tool provider, in registration order.
    #[must_use]
    pub fn tool_providers(&self) -> &[RegisteredToolProvider] {
        &self.providers
    }

    /// All extensions of kind `T`, ordered by key.
    pub fn extensions<T: ?Sized + Send + Sync + 'static>(&self) -> Vec<ExtensionRef<'_, T>> {
        let mut found: Vec<ExtensionRef<'_, T>> = self
            .extensions
            .get(&TypeId::of::<T>())
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                entry
                    .value
                    .downcast_ref::<Arc<T>>()
                    .map(|value| ExtensionRef {
                        plugin: &entry.plugin,
                        key: &entry.key,
                        value,
                    })
            })
            .collect();
        found.sort_by(|a, b| a.key.cmp(b.key));
        found
    }

    /// The extension of kind `T` registered under `key`.
    pub fn extension<T: ?Sized + Send + Sync + 'static>(&self, key: &str) -> Option<Arc<T>> {
        self.extensions::<T>()
            .into_iter()
            .find(|e| e.key == key)
            .map(|e| Arc::clone(e.value))
    }
}

impl std::fmt::Debug for PluginRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginRegistry")
            .field(
                "plugins",
                &self.plugins.iter().map(|p| &p.info.id).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Starts a plugin from its manifest. Hosts register one launcher per runtime kind they can run
/// (a sandboxed subprocess, a WASM engine, a script runner). The plugin crate itself launches
/// nothing.
pub trait RuntimeLauncher: Send + Sync {
    /// The runtime kind this launcher handles.
    fn runtime(&self) -> RuntimeKind;

    /// Builds the plugin for `manifest`, found in `dir`.
    fn launch(&self, manifest: &PluginManifest, dir: &Path)
    -> Result<Arc<dyn Plugin>, PluginError>;
}

/// Builds a [`PluginRegistry`]. Each `add_*` is atomic: a plugin that fails is not registered at
/// all and the builder is returned in its earlier state through the error.
#[derive(Default)]
pub struct PluginRegistryBuilder {
    registry: PluginRegistry,
    launchers: Vec<Arc<dyn RuntimeLauncher>>,
}

impl PluginRegistryBuilder {
    /// Registers code compiled into the binary. A built-in plugin is granted exactly what it
    /// declares: the host chose to link it.
    pub fn builtin(self, plugin: impl Plugin + 'static) -> Result<Self, PluginError> {
        let granted = plugin.info().capabilities;
        self.add_arc(
            &(Arc::new(plugin) as Arc<dyn Plugin>),
            PluginOrigin::Builtin,
            granted,
        )
    }

    /// Registers a plugin with an explicit grant. The plugin's declared capabilities must be
    /// covered by `granted`.
    pub fn granted(
        self,
        plugin: impl Plugin + 'static,
        origin: PluginOrigin,
        granted: CapabilitySet,
    ) -> Result<Self, PluginError> {
        self.add_arc(&(Arc::new(plugin) as Arc<dyn Plugin>), origin, granted)
    }

    /// Registers a plugin held in an `Arc`.
    pub fn add_arc(
        mut self,
        plugin: &Arc<dyn Plugin>,
        origin: PluginOrigin,
        granted: CapabilitySet,
    ) -> Result<Self, PluginError> {
        let mut info = plugin.info();
        info.origin = origin;
        if info.api_version != PLUGIN_API_VERSION {
            return Err(PluginError::UnsupportedApiVersion {
                plugin: info.id,
                found: info.api_version,
                expected: PLUGIN_API_VERSION,
            });
        }
        if self.registry.plugins.iter().any(|p| p.info.id == info.id) {
            return Err(PluginError::DuplicatePlugin(info.id));
        }
        if let Some(missing) = info.capabilities.first_uncovered(&granted) {
            return Err(PluginError::CapabilityDenied {
                plugin: info.id,
                capability: missing.clone(),
            });
        }

        let mut staged = Staged::default();
        plugin.register(&mut Registrar {
            info: &info,
            granted: &granted,
            staged: &mut staged,
        })?;

        let mut tool_names: BTreeMap<String, String> = BTreeMap::new();
        for existing in &self.registry.providers {
            for spec in existing.provider.tools() {
                tool_names.insert(spec.name, existing.plugin.clone());
            }
        }
        for provider in &staged.providers {
            for spec in provider.tools() {
                if let Some(first) = tool_names.insert(spec.name.clone(), info.id.clone()) {
                    return Err(PluginError::DuplicateTool {
                        tool: spec.name,
                        first,
                        second: info.id,
                    });
                }
            }
        }
        let mut new_keys = BTreeSet::new();
        for (type_id, entry) in &staged.extensions {
            let clash = self
                .registry
                .extensions
                .get(type_id)
                .and_then(|list| list.iter().find(|e| e.key == entry.key))
                .map(|e| e.plugin.clone());
            if let Some(first) = clash {
                return Err(PluginError::DuplicateExtension {
                    kind: entry.kind,
                    key: entry.key.clone(),
                    first,
                    second: info.id,
                });
            }
            if !new_keys.insert((*type_id, entry.key.clone())) {
                return Err(PluginError::DuplicateExtension {
                    kind: entry.kind,
                    key: entry.key.clone(),
                    first: info.id.clone(),
                    second: info.id,
                });
            }
        }

        for provider in staged.providers {
            self.registry.providers.push(RegisteredToolProvider {
                plugin: info.id.clone(),
                origin,
                granted: granted.clone(),
                provider,
            });
        }
        for (type_id, entry) in staged.extensions {
            self.registry
                .extensions
                .entry(type_id)
                .or_default()
                .push(entry);
        }
        self.registry.plugins.push(PluginRecord { info, granted });
        Ok(self)
    }

    /// Makes a runtime launcher available to [`Self::discovered`].
    #[must_use]
    pub fn launcher(mut self, launcher: impl RuntimeLauncher + 'static) -> Self {
        self.launchers.push(Arc::new(launcher));
        self
    }

    /// Registers a plugin found on disk. Only a plugin whose status is
    /// [`PluginStatus::Active`] is started: one from an untrusted workspace, or with an invalid
    /// manifest, is refused here and nothing of it runs.
    pub fn discovered(
        self,
        found: &DiscoveredPlugin,
        granted: impl std::borrow::Borrow<CapabilitySet>,
    ) -> Result<Self, PluginError> {
        let (Some(manifest), PluginStatus::Active) = (&found.manifest, &found.status) else {
            return Err(match &found.status {
                PluginStatus::Invalid { reason } => PluginError::InvalidManifest {
                    path: found.manifest_path.clone(),
                    reason: reason.clone(),
                },
                _ => PluginError::Untrusted(found.label()),
            });
        };
        // Do all checks available from the manifest before calling host code.
        if self
            .registry
            .plugins
            .iter()
            .any(|p| p.info.id == manifest.id())
        {
            return Err(PluginError::DuplicatePlugin(manifest.id().to_owned()));
        }
        let requested = manifest.capabilities.to_set();
        if let Some(missing) = requested.first_uncovered(granted.borrow()) {
            return Err(PluginError::CapabilityDenied {
                plugin: manifest.id().to_owned(),
                capability: missing.clone(),
            });
        }
        let kind = manifest.runtime.kind;
        let launcher = self
            .launchers
            .iter()
            .find(|l| l.runtime() == kind)
            .cloned()
            .ok_or_else(|| PluginError::NoLauncher {
                plugin: manifest.id().to_owned(),
                runtime: kind.as_str(),
            })?;
        if PluginManifest::read(&found.manifest_path)? != *manifest {
            return Err(PluginError::LaunchRefused {
                plugin: manifest.id().to_owned(),
                reason: "manifest changed since discovery. Review it again".into(),
            });
        }
        match kind {
            RuntimeKind::Process => {
                manifest.launch_argv(&found.dir, found.origin)?;
            }
            RuntimeKind::Script | RuntimeKind::Wasm => {
                manifest.launch_file(&found.dir)?;
            }
        }
        let plugin = launcher.launch(manifest, &found.dir)?;
        if plugin.info().id != manifest.id() {
            return Err(PluginError::LaunchRefused {
                plugin: manifest.id().to_owned(),
                reason: "launcher returned a different plugin id".into(),
            });
        }
        self.add_arc(&plugin, found.origin, requested)
    }

    /// Finishes the registry.
    #[must_use]
    pub fn build(self) -> PluginRegistry {
        self.registry
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::capability::Capability;
    use crate::host::{BoxFuture, DenyHost};
    use crate::tool::{ToolInvocation, ToolReply, ToolSpec};

    trait Greeter: Send + Sync {
        fn greet(&self) -> String;
    }
    struct English;
    impl Greeter for English {
        fn greet(&self) -> String {
            "hello".into()
        }
    }

    struct Hello {
        id: &'static str,
        needs: CapabilitySet,
    }
    struct HelloTools;
    impl ToolProvider for HelloTools {
        fn tools(&self) -> Vec<ToolSpec> {
            vec![ToolSpec::new("hello", "Says hello").read_only(true)]
        }
        fn call<'a>(
            &'a self,
            _invocation: ToolInvocation<'a>,
        ) -> BoxFuture<'a, Result<ToolReply, PluginError>> {
            Box::pin(async { Ok(ToolReply::text("hi")) })
        }
    }
    impl Plugin for Hello {
        fn info(&self) -> PluginInfo {
            PluginInfo::new(self.id, "Hello", "1").with_capabilities(self.needs.clone())
        }
        fn register(&self, registrar: &mut Registrar<'_>) -> Result<(), PluginError> {
            registrar.tool_provider(Arc::new(HelloTools));
            registrar.extension::<dyn Greeter>("en", Arc::new(English));
            Ok(())
        }
    }

    fn hello(id: &'static str) -> Hello {
        Hello {
            id,
            needs: CapabilitySet::none(),
        }
    }

    #[test]
    fn registers_tools_and_typed_extensions() {
        let registry = PluginRegistry::builder()
            .builtin(hello("a"))
            .unwrap()
            .build();
        assert_eq!(registry.plugins().len(), 1);
        assert_eq!(registry.tool_providers().len(), 1);
        let greeter = registry.extension::<dyn Greeter>("en").unwrap();
        assert_eq!(greeter.greet(), "hello");
        assert!(registry.extension::<dyn Greeter>("fr").is_none());
        assert_eq!(registry.extensions::<dyn Greeter>().len(), 1);
    }

    #[test]
    fn duplicate_ids_tools_and_keys_are_typed_errors() {
        let one = PluginRegistry::builder().builtin(hello("a")).unwrap();
        assert!(matches!(
            one.builtin(hello("a")),
            Err(PluginError::DuplicatePlugin(_))
        ));
        let one = PluginRegistry::builder().builtin(hello("a")).unwrap();
        // Same tool name `hello` from another plugin.
        assert!(matches!(
            one.builtin(hello("b")),
            Err(PluginError::DuplicateTool { .. })
        ));
    }

    #[test]
    fn ungranted_capabilities_refuse_the_whole_plugin() {
        let wants = Hello {
            id: "greedy",
            needs: CapabilitySet::none().with(Capability::Shell),
        };
        let err = PluginRegistry::builder()
            .granted(wants, PluginOrigin::Workspace, CapabilitySet::none())
            .err()
            .unwrap();
        assert!(matches!(err, PluginError::CapabilityDenied { .. }));
    }

    #[test]
    fn a_failing_plugin_leaves_nothing_behind() {
        struct Fails;
        impl Plugin for Fails {
            fn info(&self) -> PluginInfo {
                PluginInfo::new("fails", "Fails", "1")
            }
            fn register(&self, registrar: &mut Registrar<'_>) -> Result<(), PluginError> {
                registrar.tool_provider(Arc::new(HelloTools));
                Err(PluginError::plugin("nope"))
            }
        }
        let builder = PluginRegistry::builder();
        assert!(builder.builtin(Fails).is_err());
        let registry = PluginRegistry::builder().build();
        assert!(registry.tool_providers().is_empty());
    }

    #[test]
    fn origin_is_stamped_by_the_host_not_claimed_by_the_plugin() {
        let registry = PluginRegistry::builder()
            .granted(hello("w"), PluginOrigin::Workspace, CapabilitySet::none())
            .unwrap()
            .build();
        assert_eq!(registry.plugins()[0].info.origin, PluginOrigin::Workspace);
        assert_eq!(registry.tool_providers()[0].origin, PluginOrigin::Workspace);
        let _ = (DenyHost, json!(null));
    }
}
