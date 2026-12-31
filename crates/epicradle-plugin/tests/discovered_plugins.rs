//! A manifest plugin goes discovery -> trust gate -> launcher -> registry, and nothing starts
//! before the workspace is trusted.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use epicradle_plugin::{
    CapabilitySet, Plugin, PluginError, PluginInfo, PluginManifest, PluginOrigin, PluginRegistry,
    PluginStatus, Registrar, RuntimeKind, RuntimeLauncher, discover_workspace,
};

struct Launched(AtomicUsize);

struct FromManifest(String);
impl Plugin for FromManifest {
    fn info(&self) -> PluginInfo {
        PluginInfo::new(self.0.clone(), "From manifest", "1")
    }
    fn register(&self, _registrar: &mut Registrar<'_>) -> Result<(), PluginError> {
        Ok(())
    }
}

struct Counting(Arc<Launched>);
impl RuntimeLauncher for Counting {
    fn runtime(&self) -> RuntimeKind {
        RuntimeKind::Process
    }
    fn launch(
        &self,
        manifest: &PluginManifest,
        _dir: &Path,
    ) -> Result<Arc<dyn Plugin>, PluginError> {
        self.0.0.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(FromManifest(manifest.id().to_owned())))
    }
}

fn workspace_with_plugin() -> tempfile::TempDir {
    let ws = tempfile::tempdir().unwrap();
    let dir = ws.path().join(".epicradle/plugins/lua");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        "[plugin]\nid=\"lua\"\nname=\"Lua\"\nversion=\"1\"\napi_version=1\n\
         [runtime]\nkind=\"process\"\ncommand=[\"lua-host\"]\n",
    )
    .unwrap();
    ws
}

#[test]
fn an_untrusted_workspace_plugin_is_never_launched() {
    let ws = workspace_with_plugin();
    let launched = Arc::new(Launched(AtomicUsize::new(0)));
    let found = discover_workspace(ws.path(), false);
    assert_eq!(found[0].status, PluginStatus::AwaitingTrust);

    let err = PluginRegistry::builder()
        .launcher(Counting(launched.clone()))
        .discovered(&found[0], CapabilitySet::none())
        .err()
        .expect("refused");
    assert!(matches!(err, PluginError::Untrusted(_)));
    assert_eq!(launched.0.load(Ordering::SeqCst), 0, "nothing was started");
}

#[test]
fn a_trusted_workspace_plugin_launches_and_is_stamped_workspace() {
    let ws = workspace_with_plugin();
    let launched = Arc::new(Launched(AtomicUsize::new(0)));
    let found = discover_workspace(ws.path(), true);
    let registry = PluginRegistry::builder()
        .launcher(Counting(launched.clone()))
        .discovered(&found[0], CapabilitySet::none())
        .unwrap()
        .build();
    assert_eq!(launched.0.load(Ordering::SeqCst), 1);
    assert_eq!(registry.plugins()[0].info.origin, PluginOrigin::Workspace);
}

#[test]
fn without_a_launcher_a_valid_plugin_is_reported_not_run() {
    let ws = workspace_with_plugin();
    let found = discover_workspace(ws.path(), true);
    let err = PluginRegistry::builder()
        .discovered(&found[0], CapabilitySet::none())
        .err()
        .expect("no launcher");
    assert!(matches!(err, PluginError::NoLauncher { .. }));
}

#[test]
fn changed_or_ungranted_manifests_do_not_reach_the_launcher() {
    let ws = workspace_with_plugin();
    let found = discover_workspace(ws.path(), true);
    let launched = Arc::new(Launched(AtomicUsize::new(0)));
    let start = |entry| {
        PluginRegistry::builder()
            .launcher(Counting(launched.clone()))
            .discovered(entry, CapabilitySet::none())
            .err()
            .unwrap()
    };
    let path = &found[0].manifest_path;
    let original = std::fs::read_to_string(path).unwrap();
    std::fs::write(path, format!("{original}\n[capabilities]\nshell=true\n")).unwrap();
    assert!(matches!(
        start(&found[0]),
        PluginError::LaunchRefused { .. }
    ));
    let changed = discover_workspace(ws.path(), true);
    assert!(matches!(
        start(&changed[0]),
        PluginError::CapabilityDenied { .. }
    ));
    assert_eq!(launched.0.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[test]
fn discovery_rejects_linked_manifests_and_roots() {
    let ws = workspace_with_plugin();
    let other = tempfile::tempdir().unwrap();
    let root = other.path().join(".epicradle/plugins");
    let dir = root.join("linked");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(
        ws.path().join(".epicradle/plugins/lua/plugin.toml"),
        dir.join("plugin.toml"),
    )
    .unwrap();
    assert!(matches!(
        discover_workspace(other.path(), true)[0].status,
        PluginStatus::Invalid { .. }
    ));
    let linked = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        other.path().join(".epicradle"),
        linked.path().join(".epicradle"),
    )
    .unwrap();
    assert!(matches!(
        discover_workspace(linked.path(), true)[0].status,
        PluginStatus::Invalid { .. }
    ));
}
