//! Theme preset parsing, cycling and readability checks.

use std::collections::HashSet;

use epicradle_tui::{Theme, ThemePreset};
use ratatui::style::Color;

fn channel(value: u8) -> f64 {
    let c = f64::from(value) / 255.0;
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(color: Color) -> Option<f64> {
    let Color::Rgb(r, g, b) = color else {
        return None;
    };
    Some(0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b))
}

/// WCAG contrast ratio, or `None` when either color is not RGB.
fn contrast(a: Color, b: Color) -> Option<f64> {
    let (first, second) = (luminance(a)?, luminance(b)?);
    let (hi, lo) = if first >= second {
        (first, second)
    } else {
        (second, first)
    };
    Some((hi + 0.05) / (lo + 0.05))
}

fn assert_contrast(preset: ThemePreset, what: &str, fg: Color, bg: Color, min: f64) {
    let Some(ratio) = contrast(fg, bg) else {
        return;
    };
    assert!(
        ratio >= min,
        "{preset:?}: {what} contrast {ratio:.2} is below {min} ({fg:?} on {bg:?})"
    );
}

#[test]
fn every_preset_parses_from_its_key_and_round_trips() {
    for preset in ThemePreset::ALL {
        let key = preset.config_key();
        assert_eq!(
            ThemePreset::from_config_str(key),
            Some(preset),
            "key `{key}` must parse"
        );
        assert_eq!(
            ThemePreset::from_config_str(&key.to_uppercase()),
            Some(preset),
            "key `{key}` must parse case-insensitively"
        );
        assert_eq!(
            ThemePreset::from_config_str(&key.replace('-', "_")),
            Some(preset)
        );
        assert_eq!(
            ThemePreset::from_config_str(&format!("  {}  ", key.replace('-', " "))),
            Some(preset)
        );
        assert_eq!(
            ThemePreset::from_config_str(preset.config_key()).map(ThemePreset::config_key),
            Some(key)
        );
    }
}

#[test]
fn existing_keys_and_aliases_are_unchanged() {
    assert_eq!(
        ThemePreset::from_config_str("dark"),
        Some(ThemePreset::Dark)
    );
    assert_eq!(
        ThemePreset::from_config_str("Light"),
        Some(ThemePreset::Light)
    );
    for alias in [
        "contrast",
        "high_contrast",
        "high-contrast",
        "HIGH CONTRAST",
    ] {
        assert_eq!(
            ThemePreset::from_config_str(alias),
            Some(ThemePreset::HighContrast),
            "alias `{alias}`"
        );
    }
    assert_eq!(ThemePreset::HighContrast.config_key(), "contrast");
    assert_eq!(ThemePreset::default(), ThemePreset::Dark);
}

#[test]
fn new_presets_accept_documented_spellings() {
    let cases = [
        ("solarized-dark", ThemePreset::SolarizedDark),
        ("Solarized Light", ThemePreset::SolarizedLight),
        ("NORD", ThemePreset::Nord),
        ("dracula", ThemePreset::Dracula),
        ("gruvbox_dark", ThemePreset::GruvboxDark),
        ("Tokyo Night", ThemePreset::TokyoNight),
        ("tokyo-night", ThemePreset::TokyoNight),
        ("catppuccin-mocha", ThemePreset::CatppuccinMocha),
    ];
    for (raw, want) in cases {
        assert_eq!(ThemePreset::from_config_str(raw), Some(want), "`{raw}`");
    }
    for bad in ["", "neon", "dark-light", "nordic"] {
        assert_eq!(ThemePreset::from_config_str(bad), None, "`{bad}`");
    }
}

#[test]
fn all_has_no_duplicates_and_matches_shared_key_list() {
    let keys: Vec<&str> = ThemePreset::ALL.iter().map(|p| p.config_key()).collect();
    let unique: HashSet<&str> = keys.iter().copied().collect();
    assert_eq!(unique.len(), keys.len(), "duplicate config keys: {keys:?}");
    let labels: HashSet<&str> = ThemePreset::ALL.iter().map(|p| p.label()).collect();
    assert_eq!(labels.len(), keys.len(), "duplicate labels");
    assert_eq!(
        ThemePreset::ALL[0],
        ThemePreset::Dark,
        "default comes first"
    );
    assert!(ThemePreset::ALL.len() >= 8, "expected the new presets");
    assert_eq!(
        keys.as_slice(),
        epicradle_types::THEME_KEYS.as_slice(),
        "ThemePreset::ALL must match epicradle_types::THEME_KEYS"
    );
    for key in epicradle_types::THEME_KEYS {
        assert_eq!(epicradle_types::normalize_theme_key(key), Some(key));
    }
    assert_eq!(
        epicradle_types::normalize_theme_key("High-Contrast"),
        Some("contrast")
    );
}

#[test]
fn cycling_visits_every_preset_in_order_and_wraps() {
    let mut seen = Vec::new();
    let mut current = ThemePreset::ALL[0];
    for _ in 0..ThemePreset::ALL.len() {
        seen.push(current);
        current = current.next();
    }
    assert_eq!(seen.as_slice(), ThemePreset::ALL.as_slice());
    assert_eq!(current, ThemePreset::ALL[0], "cycle wraps to the first");
    let last = ThemePreset::ALL[ThemePreset::ALL.len() - 1];
    assert_eq!(last.next(), ThemePreset::ALL[0]);
    assert_eq!(ThemePreset::Dark.next(), ThemePreset::Light);
    assert_eq!(ThemePreset::Light.next(), ThemePreset::HighContrast);
}

#[test]
fn labels_are_consistent() {
    for preset in ThemePreset::ALL {
        assert_eq!(
            preset.pill_label(),
            format!("[{}]", preset.label()),
            "{preset:?}"
        );
        assert!(
            preset.label().ends_with(preset.display_name()),
            "{preset:?} label should end with its name"
        );
    }
}

#[test]
fn rgb_palettes_are_distinct_and_terminal_uses_ansi() {
    let mut palettes = HashSet::new();
    for preset in ThemePreset::ALL {
        let t = Theme::for_preset(preset);
        let fields = [
            t.accent,
            t.secondary,
            t.hover,
            t.border_dim,
            t.muted,
            t.text,
            t.canvas,
            t.surface_bg,
            t.chip_bg,
            t.ok,
            t.warn,
            t.danger,
        ];
        if preset == ThemePreset::Terminal {
            assert_eq!(t.canvas, Color::Reset);
            assert_eq!(t.text, Color::Reset);
            assert!(
                fields
                    .iter()
                    .all(|c| !matches!(c, Color::Rgb(..) | Color::Indexed(_)))
            );
            continue;
        }
        for color in fields {
            assert!(
                matches!(color, Color::Rgb(..)),
                "{preset:?} uses non-RGB {color:?}"
            );
        }
        assert_ne!(t.text, t.surface_bg, "{preset:?}");
        assert_ne!(t.surface_bg, t.chip_bg, "{preset:?}");
        assert!(
            palettes.insert(format!("{fields:?}")),
            "{preset:?} duplicates another palette"
        );
    }
}

#[test]
fn text_and_muted_are_readable_on_every_background() {
    for preset in ThemePreset::ALL {
        let t = Theme::for_preset(preset);
        assert_contrast(preset, "text on surface_bg", t.text, t.surface_bg, 4.5);
        assert_contrast(preset, "text on canvas", t.text, t.canvas, 4.5);
        assert_contrast(preset, "text on chip_bg", t.text, t.chip_bg, 3.0);
        assert_contrast(preset, "muted on surface_bg", t.muted, t.surface_bg, 3.0);
        assert_contrast(preset, "muted on canvas", t.muted, t.canvas, 3.0);
        assert_contrast(preset, "muted on chip_bg", t.muted, t.chip_bg, 3.0);
    }
}

#[test]
fn accents_and_status_colors_are_legible() {
    for preset in ThemePreset::ALL {
        let t = Theme::for_preset(preset);
        for (name, color) in [
            ("accent", t.accent),
            ("secondary", t.secondary),
            ("hover", t.hover),
            ("ok", t.ok),
            ("warn", t.warn),
            ("danger", t.danger),
        ] {
            assert_contrast(
                preset,
                &format!("{name} on surface_bg"),
                color,
                t.surface_bg,
                3.0,
            );
            assert_contrast(preset, &format!("{name} on canvas"), color, t.canvas, 3.0);
            assert_contrast(preset, &format!("{name} on chip_bg"), color, t.chip_bg, 3.0);
        }
        // The brand block and selected rows draw canvas-colored text on the accent.
        assert_contrast(preset, "canvas on accent", t.canvas, t.accent, 3.0);
    }
}

#[test]
fn treemd_config_names_are_all_accepted() {
    for key in [
        "OceanDark",
        "Nord",
        "Dracula",
        "Solarized",
        "Monokai",
        "Gruvbox",
        "TokyoNight",
        "CatppuccinMocha",
        "OneDark",
        "RosePine",
        "Kanagawa",
        "Everforest",
        "GitHubDark",
        "CatppuccinLatte",
        "SolarizedLight",
        "GitHubLight",
        "Terminal",
    ] {
        assert!(ThemePreset::from_config_str(key).is_some(), "{key}");
    }
    assert_eq!(
        ThemePreset::from_config_str("Solarized"),
        Some(ThemePreset::SolarizedDark)
    );
    assert_eq!(
        ThemePreset::from_config_str("Gruvbox"),
        Some(ThemePreset::GruvboxDark)
    );
}
