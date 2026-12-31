//! Optional deployment settings. A malformed limit must never silently disable a check.
pub fn setting(key: &str) -> Option<usize> {
    std::env::var_os(format!("EPICRADLE_BENCH_{key}")).map(|value| {
        value
            .to_str()
            .and_then(|s| s.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or_else(|| panic!("EPICRADLE_BENCH_{key} must be a positive integer"))
    })
}

pub fn check(key: &str, value: u128) {
    if let Some(limit) = setting(key) {
        assert!(
            value <= limit as u128,
            "EPICRADLE_BENCH_{key} exceeded: {value} > {limit}"
        );
    }
}
