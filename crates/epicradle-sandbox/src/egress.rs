//! Hostname matching for policy checks. Native shell launchers reject domain filters.

use serde::{Deserialize, Serialize};

/// Outbound network egress policy enforced around sandboxed executions.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressPolicy {
    /// Whether outbound network sockets are permitted at all.
    pub allow_network: bool,
    /// Allowed hostnames or `*.domain` wildcard suffixes when `allow_network == true`.
    pub allowed_domains: Vec<String>,
}

impl EgressPolicy {
    /// Denies all outbound network connections.
    pub const fn deny_all() -> Self {
        Self {
            allow_network: false,
            allowed_domains: Vec::new(),
        }
    }

    /// Permits outbound connections only to `allowed_domains`.
    pub fn allow_domains(domains: Vec<String>) -> Self {
        Self {
            allow_network: !domains.is_empty(),
            allowed_domains: domains,
        }
    }

    /// Check a bare ASCII DNS name or IP address. This checks policy only.
    /// A wildcard covers the base name and complete subdomain labels, never IPs.
    pub fn is_host_allowed(&self, host: &str) -> bool {
        if !self.allow_network {
            return false;
        }
        let Some(target) = normalized_host(host) else {
            return false;
        };
        if self.allowed_domains.is_empty() {
            return true;
        }
        self.allowed_domains.iter().any(|rule| {
            if let Some(suffix) = rule.strip_prefix("*.") {
                let Some(base) = normalized_host(suffix) else {
                    return false;
                };
                target.parse::<std::net::IpAddr>().is_err()
                    && base.parse::<std::net::IpAddr>().is_err()
                    && (target == base
                        || target.strip_suffix(&base).is_some_and(|s| s.ends_with('.')))
            } else {
                normalized_host(rule).as_ref() == Some(&target)
            }
        })
    }
}

fn normalized_host(value: &str) -> Option<String> {
    if let Ok(ip) = value.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    let name = value.strip_suffix('.').unwrap_or(value);
    if name.len() > 253
        || name.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    Some(name.to_ascii_lowercase())
}
