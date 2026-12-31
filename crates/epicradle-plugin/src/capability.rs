//! What a plugin may ask the host for. Plugins never get ambient authority: they declare
//! [`Capability`] values, the host grants a [`CapabilitySet`], and every use goes through a
//! [`crate::host::Host`] that the host controls (and that, in epiCradle, ends in the same Cedar
//! authorization, approval and taint path as a model tool call).

use std::fmt;

use serde::{Deserialize, Serialize};

/// One thing a plugin may need.
///
/// Path and name lists are conservative patterns: `*` or `**` covers everything, `dir/**` covers
/// a folder, and anything else only matches itself. See [`pattern_covers`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Capability {
    /// Read files below these workspace-relative patterns.
    FsRead {
        /// Patterns, see [`pattern_covers`].
        paths: Vec<String>,
    },
    /// Write files below these workspace-relative patterns.
    FsWrite {
        /// Patterns, see [`pattern_covers`].
        paths: Vec<String>,
    },
    /// Run shell commands (each one still asks the host's policy).
    Shell,
    /// Reach these remote hosts.
    Net {
        /// Host names, `*` for any.
        hosts: Vec<String>,
    },
    /// Call these epiCradle tools by name, through the host's normal tool path.
    Tools {
        /// Tool names, `*` for any.
        names: Vec<String>,
    },
}

/// The kind of a [`Capability`], without its scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CapabilityKind {
    /// [`Capability::FsRead`]
    FsRead,
    /// [`Capability::FsWrite`]
    FsWrite,
    /// [`Capability::Shell`]
    Shell,
    /// [`Capability::Net`]
    Net,
    /// [`Capability::Tools`]
    Tools,
}

impl CapabilityKind {
    /// Stable lowercase name, as used in manifests and views.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FsRead => "fs_read",
            Self::FsWrite => "fs_write",
            Self::Shell => "shell",
            Self::Net => "net",
            Self::Tools => "tools",
        }
    }
}

impl Capability {
    /// The scope-free kind of this capability.
    #[must_use]
    pub const fn kind(&self) -> CapabilityKind {
        match self {
            Self::FsRead { .. } => CapabilityKind::FsRead,
            Self::FsWrite { .. } => CapabilityKind::FsWrite,
            Self::Shell => CapabilityKind::Shell,
            Self::Net { .. } => CapabilityKind::Net,
            Self::Tools { .. } => CapabilityKind::Tools,
        }
    }

    /// Whether holding `self` is enough to do what `wanted` describes.
    #[must_use]
    pub fn covers(&self, wanted: &Self) -> bool {
        match (self, wanted) {
            (Self::Shell, Self::Shell) => true,
            (Self::FsRead { paths: have }, Self::FsRead { paths: want })
            | (Self::FsWrite { paths: have }, Self::FsWrite { paths: want })
            | (Self::Net { hosts: have }, Self::Net { hosts: want })
            | (Self::Tools { names: have }, Self::Tools { names: want }) => want
                .iter()
                .all(|w| have.iter().any(|h| pattern_covers(h, w))),
            _ => false,
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shell => f.write_str("shell"),
            Self::FsRead { paths } | Self::FsWrite { paths } => {
                write!(f, "{}({})", self.kind().as_str(), paths.join(", "))
            }
            Self::Net { hosts } => write!(f, "net({})", hosts.join(", ")),
            Self::Tools { names } => write!(f, "tools({})", names.join(", ")),
        }
    }
}

/// Whether the granted `pattern` covers the requested `wanted` entry.
///
/// Deliberately small and conservative so it can be audited at a glance: `*` and `**` cover
/// everything, `dir/**` covers `dir` and everything below it, and any other pattern covers only
/// itself. A `wanted` entry containing `..` is never covered.
#[must_use]
pub fn pattern_covers(pattern: &str, wanted: &str) -> bool {
    if wanted.split(['/', '\\']).any(|part| part == "..") {
        return false;
    }
    if pattern == "*" || pattern == "**" {
        return true;
    }
    if let Some(dir) = pattern.strip_suffix("/**") {
        let dir = dir.trim_end_matches('/');
        return wanted == dir
            || wanted
                .strip_prefix(dir)
                .is_some_and(|rest| rest.starts_with('/'));
    }
    pattern == wanted
}

/// A set of capabilities: what a plugin declares, or what the host grants.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CapabilitySet {
    items: Vec<Capability>,
}

impl CapabilitySet {
    /// The empty set: pure computation only.
    #[must_use]
    pub const fn none() -> Self {
        Self { items: Vec::new() }
    }

    /// Adds a capability (builder style).
    #[must_use]
    pub fn with(mut self, capability: Capability) -> Self {
        self.insert(capability);
        self
    }

    /// Adds a capability, ignoring exact duplicates.
    pub fn insert(&mut self, capability: Capability) {
        if !self.items.contains(&capability) {
            self.items.push(capability);
            self.items.sort();
        }
    }

    /// Whether the set holds nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The capabilities in a stable order.
    pub fn iter(&self) -> std::slice::Iter<'_, Capability> {
        self.items.iter()
    }

    /// Whether the set allows `wanted`. A request is allowed when one held capability covers it.
    #[must_use]
    pub fn permits(&self, wanted: &Capability) -> bool {
        self.items.iter().any(|held| held.covers(wanted))
    }

    /// The first capability of `self` that `granted` does not cover, if any.
    #[must_use]
    pub fn first_uncovered<'a>(&'a self, granted: &Self) -> Option<&'a Capability> {
        self.items.iter().find(|wanted| !granted.permits(wanted))
    }
}

impl<'a> IntoIterator for &'a CapabilitySet {
    type Item = &'a Capability;
    type IntoIter = std::slice::Iter<'a, Capability>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl FromIterator<Capability> for CapabilitySet {
    fn from_iter<T: IntoIterator<Item = Capability>>(iter: T) -> Self {
        let mut set = Self::none();
        for capability in iter {
            set.insert(capability);
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(paths: &[&str]) -> Capability {
        Capability::FsRead {
            paths: paths.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn patterns_are_conservative() {
        assert!(pattern_covers("**", "a/b"));
        assert!(pattern_covers("src/**", "src"));
        assert!(pattern_covers("src/**", "src/a/b.rs"));
        assert!(!pattern_covers("src/**", "srcs/a.rs"));
        assert!(!pattern_covers("src/**", "src/../etc/passwd"));
        assert!(!pattern_covers("**", "../x"));
        assert!(pattern_covers("a.txt", "a.txt"));
        assert!(!pattern_covers("a.txt", "b.txt"));
        assert!(
            !pattern_covers("*.rs", "a.rs"),
            "only *, ** and dir/** are wildcards"
        );
    }

    #[test]
    fn a_set_permits_what_a_held_capability_covers() {
        let held = CapabilitySet::none()
            .with(read(&["src/**"]))
            .with(Capability::Shell);
        assert!(held.permits(&read(&["src/lib.rs", "src/a/b.rs"])));
        assert!(!held.permits(&read(&["docs/a.md"])));
        assert!(held.permits(&Capability::Shell));
        assert!(!held.permits(&Capability::Net {
            hosts: vec!["x".into()]
        }));
        assert!(!CapabilitySet::none().permits(&Capability::Shell));
    }

    #[test]
    fn first_uncovered_names_the_offender() {
        let wants = CapabilitySet::none()
            .with(Capability::Shell)
            .with(read(&["a"]));
        let granted = CapabilitySet::none().with(read(&["**"]));
        assert_eq!(wants.first_uncovered(&granted), Some(&Capability::Shell));
        assert_eq!(wants.first_uncovered(&wants), None);
    }

    #[test]
    fn capabilities_round_trip_through_json() {
        let set = CapabilitySet::none()
            .with(Capability::Shell)
            .with(read(&["a/**"]));
        let json = serde_json::to_string(&set).unwrap();
        assert_eq!(serde_json::from_str::<CapabilitySet>(&json).unwrap(), set);
    }
}
