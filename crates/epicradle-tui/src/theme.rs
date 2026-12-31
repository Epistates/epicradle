//! Cohesive semantic RGB color palette, theme presets, and style helpers for epiCradle.

use ratatui::style::{Color, Modifier, Style};

// Keep each preset's name, shortcut label, configuration key and palette together.
macro_rules! presets {
    ($($(#[$attr:meta])* $variant:ident, $name:literal, $icon:literal, $key:literal, $palette:expr;)*) => {
        /// Selectable workspace palettes in picker order.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub enum ThemePreset {
            $( $(#[$attr])* #[doc = $name] $variant,)*
        }
        impl ThemePreset {
            /// All choices, including the terminal's native palette.
            pub const ALL: [Self; epicradle_types::THEME_KEYS.len()] = [$(Self::$variant,)*];
            /// Human-readable name.
            pub const fn display_name(self) -> &'static str { match self {$(Self::$variant => $name,)*} }
            /// Name and icon.
            pub const fn label(self) -> &'static str { match self {$(Self::$variant => concat!($icon," ",$name),)*} }
            /// Compact button for the workspace header.
            pub const fn pill_label(self) -> &'static str { match self {$(Self::$variant => concat!("[",$icon," ",$name,"]"),)*} }
            /// Canonical key for persistence.
            pub const fn config_key(self) -> &'static str { match self {$(Self::$variant => $key,)*} }
        }
        impl Theme {
            /// Resolve the semantic colors of a preset.
            pub const fn for_preset(preset:ThemePreset) -> Self { match preset {$(ThemePreset::$variant => $palette,)*} }
        }
    }
}

presets! {
    #[default] Dark, "Dark", "◐", "dark", Theme::dark();
    Light, "Light", "☀", "light", Theme::light();
    HighContrast, "Contrast", "◑", "contrast", Theme::high_contrast();
    SolarizedDark, "Solarized Dark", "◐", "solarized-dark", Theme::solarized_dark();
    SolarizedLight, "Solarized Light", "☀", "solarized-light", Theme::solarized_light();
    Nord, "Nord", "❄", "nord", Theme::nord();
    Dracula, "Dracula", "☾", "dracula", Theme::dracula();
    GruvboxDark, "Gruvbox Dark", "◐", "gruvbox-dark", Theme::gruvbox_dark();
    TokyoNight, "Tokyo Night", "◐", "tokyo-night", Theme::tokyo_night();
    CatppuccinMocha, "Catppuccin Mocha", "◐", "catppuccin-mocha", Theme::catppuccin_mocha();
    OceanDark, "Ocean Dark", "◐", "ocean-dark", Theme::rgb([
        0x2b_30_3b, 0x34_3d_46, 0x3b_44_51,
        0x4f_5b_66, 0xc0_c5_ce, 0xa7_ad_ba,
        0x64_c8_ff, 0xc0_8f_ff, 0x7a_a6_ff,
        0xa3_be_8c, 0xff_cc_66, 0xff_86_8c,
    ]);
    Monokai, "Monokai", "◐", "monokai", Theme::rgb([
        0x27_28_22, 0x003e_3d32, 0x41_41_37,
        0x75_71_5e, 0xf8_f8_f2, 0xb3_ae_94,
        0x66_d9_ef, 0xae_81_ff, 0x66_d9_ef,
        0xa6_e2_2e, 0xe6_db_74, 0xff_53_7d,
    ]);
    OneDark, "One Dark", "◐", "one-dark", Theme::rgb([
        0x28_2c_34, 0x3e_44_51, 0x42_49_59,
        0x5c_63_70, 0xc8_cc_d4, 0xa7_ad_ba,
        0x61_af_ef, 0xc8_7a_df, 0x61_af_ef,
        0x98_c3_79, 0xe5_c0_7b, 0xff_73_80,
    ]);
    RosePine, "Rose Pine", "◐", "rose-pine", Theme::rgb([
        0x19_17_24, 0x26_23_3a, 0x30_2c_44,
        0x52_4f_67, 0xe0_de_f4, 0x90_8c_aa,
        0xc4_a7_e7, 0xeb_bc_ba, 0x9c_cf_d8,
        0x9c_cf_d8, 0xf6_c1_77, 0xeb_6f_92,
    ]);
    Kanagawa, "Kanagawa", "◐", "kanagawa", Theme::rgb([
        0x1f_1f_28, 0x2a_2a_37, 0x36_36_46,
        0x54_54_6d, 0xdc_d7_ba, 0xa8_a6_9a,
        0x7e_9c_d8, 0xa9_92_cd, 0x7f_b4_ca,
        0x98_bb_6c, 0xe6_c3_84, 0xff_77_7c,
    ]);
    Everforest, "Everforest", "◐", "everforest", Theme::rgb([
        0x2d_35_3b, 0x3d_48_4d, 0x43_4f_54,
        0x56_63_5f, 0xd3_c6_aa, 0xaa_b5_ad,
        0xa7_c0_80, 0xd6_99_b6, 0x7f_bb_b3,
        0x83_c0_92, 0xdb_bc_7f, 0xff_87_87,
    ]);
    GitHubDark, "GitHub Dark", "◐", "github-dark", Theme::rgb([
        0x0d_11_17, 0x21_26_2d, 0x29_2e_36,
        0x30_36_3d, 0xd1_d9_e0, 0x91_98_a1,
        0x58_a6_ff, 0xd2_a8_ff, 0x58_a6_ff,
        0x7e_e7_87, 0xe3_b3_41, 0xff_7b_72,
    ]);
    CatppuccinLatte, "Catppuccin Latte", "☀", "catppuccin-latte", Theme::rgb([
        0xef_f1_f5, 0xdc_e0_e8, 0xcc_d0_da,
        0x9c_a0_b0, 0x4c_4f_69, 0x5c_5f_77,
        0x1e_66_f5, 0x88_39_ef, 0x1e_5f_d6,
        0x2f_7d_20, 0xa1_5c_00, 0xd2_0f_39,
    ]);
    GitHubLight, "GitHub Light", "☀", "github-light", Theme::rgb([
        0xff_ff_ff, 0xef_f2_f5, 0xe1_e7_ed,
        0xd1_d9_e0, 0x1f_23_28, 0x59_63_6e,
        0x09_69_da, 0x82_50_df, 0x09_69_da,
        0x1a_7f_37, 0x9a_67_00, 0xcf_22_2e,
    ]);
    CatppuccinFrappe, "Catppuccin Frappe", "◐", "catppuccin-frappe", Theme::rgb([
        0x23_26_34, 0x30_34_46, 0x41_45_59,
        0x62_68_80, 0xc6_d0_f5, 0xa5_ad_ce,
        0x8c_aa_ee, 0xca_9e_e6, 0x81_c8_be,
        0xa6_d1_89, 0xe5_c8_90, 0xe7_82_84,
    ]);
    CatppuccinMacchiato, "Catppuccin Macchiato", "◐", "catppuccin-macchiato", Theme::rgb([
        0x18_19_26, 0x24_27_3a, 0x36_3a_4f,
        0x5b_60_78, 0xca_d3_f5, 0xa5_ad_cb,
        0x8a_ad_f4, 0xc6_a0_f6, 0x91_d7_e3,
        0xa6_da_95, 0xee_d4_9f, 0xed_87_96,
    ]);
    GruvboxLight, "Gruvbox Light", "☀", "gruvbox-light", Theme::rgb([
        0xfb_f1_c7, 0xf2_e5_bc, 0xeb_db_b2,
        0xbd_ae_93, 0x3c_38_36, 0x66_5c_54,
        0x07_66_78, 0x8f_3f_71, 0x42_7b_58,
        0x62_69_00, 0xaf_52_00, 0x9d_00_06,
    ]);
    RosePineDawn, "Rose Pine Dawn", "☀", "rose-pine-dawn", Theme::rgb([
        0xfa_f4_ed, 0xff_fa_f3, 0xf2_e9_e1,
        0xc8_bd_b8, 0x57_52_79, 0x79_75_93,
        0x28_69_83, 0x90_7a_a9, 0x4f_8d_98,
        0x39_77_68, 0xa4_5f_20, 0xb4_63_7a,
    ]);
    AyuMirage, "Ayu Mirage", "◐", "ayu-mirage", Theme::rgb([
        0x1f_24_30, 0x24_29_36, 0x32_39_4a,
        0x53_60_74, 0xcc_ca_c2, 0xa2_aa_bc,
        0xff_cc_66, 0xd4_bf_ff, 0x73_d0_ff,
        0xba_e6_7e, 0xff_a7_59, 0xff_66_66,
    ]);
    AyuLight, "Ayu Light", "☀", "ayu-light", Theme::rgb([
        0xfa_fa_fa, 0xf3_f4_f5, 0xe7_eb_ed,
        0xb8_c1_c7, 0x57_5f_66, 0x65_72_7a,
        0xa9_65_00, 0x82_48_b0, 0x00_6c_97,
        0x55_80_00, 0xa8_4a_00, 0xc7_2d_42,
    ]);
    Midnight, "Midnight OLED", "◐", "midnight-oled", Theme::rgb([
        0x00_00_00, 0x09_0b_10, 0x11_16_22,
        0x35_43_63, 0xf5_f8_ff, 0x93_a4_bf,
        0x62_ef_ff, 0xbf_99_ff, 0x96_bb_ff,
        0x67_f7_b4, 0xff_c4_68, 0xff_74_9b,
    ]);
    Amber, "Amber CRT", "◐", "amber-crt", Theme::rgb([
        0x12_0c_03, 0x20_15_05, 0x30_21_09,
        0x90_61_25, 0xff_d9_95, 0x00c1_9c64,
        0xff_bc_45, 0xff_d9_86, 0xff_f1_ba,
        0xe7_df_84, 0xff_a9_3a, 0xff_86_61,
    ]);
    Terminal, "Terminal", "◇", "terminal", Theme::terminal();
}

impl ThemePreset {
    /// Cycle in picker order.
    #[must_use]
    pub const fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }
    /// Accept configuration keys and treemd aliases.
    pub fn from_config_str(value: &str) -> Option<Self> {
        let key = epicradle_types::normalize_theme_key(value)?;
        Self::ALL
            .into_iter()
            .find(|preset| preset.config_key() == key)
    }
}

/// Semantic UI theme tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    /// Primary brand accent (focused panes, active tabs, mode pill).
    pub accent: Color,
    /// Secondary highlight (skills, links, metadata).
    pub secondary: Color,
    /// Hover highlight color for interactive elements.
    pub hover: Color,
    /// Inactive pane border color.
    pub border_dim: Color,
    /// Muted status / secondary prose.
    pub muted: Color,
    /// Standard foreground text.
    pub text: Color,
    /// Base canvas, including unstyled text and empty cells.
    pub canvas: Color,
    /// Elevated panel / modal background.
    pub surface_bg: Color,
    /// Subtle pill / chip background.
    pub chip_bg: Color,
    /// Success / additions / high cache hit.
    pub ok: Color,
    /// Warning / medium risk / budget caution.
    pub warn: Color,
    /// Error / deletions / high risk.
    pub danger: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    // Palette rows are backgrounds, foregrounds, accents and status colors.
    // The treemd palettes retain their original grounds, with contrast adjustments
    // where epiCradle also uses a color on the third (chip) background.
    const fn rgb(colors: [u32; 12]) -> Self {
        const fn rgb(hex: u32) -> Color {
            Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
        }
        let [
            canvas,
            surface,
            chip,
            border,
            text,
            muted,
            accent,
            secondary,
            hover,
            ok,
            warn,
            danger,
        ] = colors;
        Self {
            canvas: rgb(canvas),
            surface_bg: rgb(surface),
            chip_bg: rgb(chip),
            border_dim: rgb(border),
            text: rgb(text),
            muted: rgb(muted),
            accent: rgb(accent),
            secondary: rgb(secondary),
            hover: rgb(hover),
            ok: rgb(ok),
            warn: rgb(warn),
            danger: rgb(danger),
        }
    }

    const fn terminal() -> Self {
        Self {
            canvas: Color::Reset,
            surface_bg: Color::Reset,
            chip_bg: Color::DarkGray,
            border_dim: Color::DarkGray,
            text: Color::Reset,
            muted: Color::Gray,
            accent: Color::Cyan,
            secondary: Color::LightMagenta,
            hover: Color::LightCyan,
            ok: Color::Green,
            warn: Color::Yellow,
            danger: Color::LightRed,
        }
    }

    /// Legible foreground for buttons with an accent background.
    pub(crate) const fn on_accent(self) -> Color {
        if matches!(self.canvas, Color::Reset) {
            Color::Black
        } else {
            self.canvas
        }
    }

    /// High-contrast dark slate theme tuned for truecolor terminals.
    pub const fn dark() -> Self {
        Self {
            accent: Color::Rgb(99, 220, 215),
            secondary: Color::Rgb(182, 164, 255),
            hover: Color::Rgb(150, 225, 255),
            border_dim: Color::Rgb(78, 86, 104),
            muted: Color::Rgb(157, 171, 195),
            text: Color::Rgb(230, 235, 245),
            canvas: Color::Rgb(15, 19, 30),
            surface_bg: Color::Rgb(24, 27, 36),
            chip_bg: Color::Rgb(38, 43, 58),
            ok: Color::Rgb(105, 215, 150),
            warn: Color::Rgb(245, 190, 90),
            danger: Color::Rgb(245, 110, 120),
        }
    }

    /// Clean daylight studio light theme.
    pub const fn light() -> Self {
        Self {
            accent: Color::Rgb(12, 83, 170),
            secondary: Color::Rgb(108, 62, 210),
            hover: Color::Rgb(0, 90, 137),
            border_dim: Color::Rgb(168, 176, 194),
            muted: Color::Rgb(78, 88, 110),
            text: Color::Rgb(26, 32, 44),
            canvas: Color::Rgb(255, 255, 255),
            surface_bg: Color::Rgb(244, 246, 250),
            chip_bg: Color::Rgb(224, 230, 240),
            ok: Color::Rgb(12, 104, 60),
            warn: Color::Rgb(135, 78, 0),
            danger: Color::Rgb(165, 32, 55),
        }
    }

    /// High-contrast accessibility palette.
    pub const fn high_contrast() -> Self {
        Self {
            accent: Color::Rgb(0, 255, 255),
            secondary: Color::Rgb(255, 215, 0),
            hover: Color::Rgb(255, 255, 255),
            border_dim: Color::Rgb(145, 145, 145),
            muted: Color::Rgb(195, 195, 195),
            text: Color::Rgb(255, 255, 255),
            canvas: Color::Rgb(0, 0, 0),
            surface_bg: Color::Rgb(0, 0, 0),
            chip_bg: Color::Rgb(32, 32, 32),
            ok: Color::Rgb(0, 255, 127),
            warn: Color::Rgb(255, 215, 0),
            danger: Color::Rgb(255, 85, 85),
        }
    }

    /// Solarized Dark: `base03` canvas, `base02` surfaces, `base1` text.
    pub const fn solarized_dark() -> Self {
        Self {
            accent: Color::Rgb(60, 156, 226),
            secondary: Color::Rgb(133, 138, 216),
            hover: Color::Rgb(48, 178, 168),
            border_dim: Color::Rgb(88, 110, 117),
            muted: Color::Rgb(131, 148, 150),
            text: Color::Rgb(147, 161, 161),
            canvas: Color::Rgb(0, 43, 54),
            surface_bg: Color::Rgb(7, 54, 66),
            chip_bg: Color::Rgb(11, 62, 75),
            ok: Color::Rgb(145, 167, 0),
            warn: Color::Rgb(196, 150, 0),
            danger: Color::Rgb(236, 78, 74),
        }
    }

    /// Solarized Light: `base3` canvas, `base2` surfaces, deepened accents for contrast.
    pub const fn solarized_light() -> Self {
        Self {
            accent: Color::Rgb(24, 116, 182),
            secondary: Color::Rgb(94, 99, 186),
            hover: Color::Rgb(25, 125, 118),
            border_dim: Color::Rgb(147, 161, 161),
            muted: Color::Rgb(88, 110, 117),
            text: Color::Rgb(7, 54, 66),
            canvas: Color::Rgb(253, 246, 227),
            surface_bg: Color::Rgb(238, 232, 213),
            chip_bg: Color::Rgb(226, 219, 197),
            ok: Color::Rgb(104, 122, 0),
            warn: Color::Rgb(150, 108, 0),
            danger: Color::Rgb(206, 40, 38),
        }
    }

    /// Nord: Polar Night grounds with Frost accents and Aurora status colors.
    pub const fn nord() -> Self {
        Self {
            accent: Color::Rgb(136, 192, 208),
            secondary: Color::Rgb(190, 152, 183),
            hover: Color::Rgb(143, 188, 187),
            border_dim: Color::Rgb(76, 86, 106),
            muted: Color::Rgb(160, 171, 190),
            text: Color::Rgb(216, 222, 233),
            canvas: Color::Rgb(46, 52, 64),
            surface_bg: Color::Rgb(59, 66, 82),
            chip_bg: Color::Rgb(67, 76, 94),
            ok: Color::Rgb(163, 190, 140),
            warn: Color::Rgb(235, 203, 139),
            danger: Color::Rgb(216, 128, 138),
        }
    }

    /// Dracula: deep purple-black grounds with the classic pastel accents.
    pub const fn dracula() -> Self {
        Self {
            accent: Color::Rgb(189, 147, 249),
            secondary: Color::Rgb(255, 121, 198),
            hover: Color::Rgb(139, 233, 253),
            border_dim: Color::Rgb(98, 114, 164),
            muted: Color::Rgb(150, 163, 210),
            text: Color::Rgb(248, 248, 242),
            canvas: Color::Rgb(33, 34, 44),
            surface_bg: Color::Rgb(40, 42, 54),
            chip_bg: Color::Rgb(62, 65, 84),
            ok: Color::Rgb(80, 250, 123),
            warn: Color::Rgb(255, 184, 108),
            danger: Color::Rgb(255, 100, 100),
        }
    }

    /// Gruvbox Dark: warm retro browns with yellow accent.
    pub const fn gruvbox_dark() -> Self {
        Self {
            accent: Color::Rgb(250, 189, 47),
            secondary: Color::Rgb(214, 140, 160),
            hover: Color::Rgb(142, 192, 124),
            border_dim: Color::Rgb(102, 92, 84),
            muted: Color::Rgb(176, 162, 141),
            text: Color::Rgb(235, 219, 178),
            canvas: Color::Rgb(40, 40, 40),
            surface_bg: Color::Rgb(60, 56, 54),
            chip_bg: Color::Rgb(76, 70, 66),
            ok: Color::Rgb(184, 187, 38),
            warn: Color::Rgb(254, 128, 25),
            danger: Color::Rgb(255, 110, 90),
        }
    }

    /// Tokyo Night: indigo night grounds with blue/violet accents.
    pub const fn tokyo_night() -> Self {
        Self {
            accent: Color::Rgb(122, 162, 247),
            secondary: Color::Rgb(187, 154, 247),
            hover: Color::Rgb(125, 207, 255),
            border_dim: Color::Rgb(59, 66, 97),
            muted: Color::Rgb(140, 148, 185),
            text: Color::Rgb(192, 202, 245),
            canvas: Color::Rgb(26, 27, 38),
            surface_bg: Color::Rgb(31, 35, 53),
            chip_bg: Color::Rgb(41, 46, 66),
            ok: Color::Rgb(158, 206, 106),
            warn: Color::Rgb(224, 175, 104),
            danger: Color::Rgb(247, 118, 142),
        }
    }

    /// Catppuccin Mocha: soft pastel accents on `crust`/`base`/`surface0` grounds.
    pub const fn catppuccin_mocha() -> Self {
        Self {
            accent: Color::Rgb(137, 180, 250),
            secondary: Color::Rgb(203, 166, 247),
            hover: Color::Rgb(137, 220, 235),
            border_dim: Color::Rgb(69, 71, 90),
            muted: Color::Rgb(166, 173, 200),
            text: Color::Rgb(205, 214, 244),
            canvas: Color::Rgb(17, 17, 27),
            surface_bg: Color::Rgb(30, 30, 46),
            chip_bg: Color::Rgb(49, 50, 68),
            ok: Color::Rgb(166, 227, 161),
            warn: Color::Rgb(250, 179, 135),
            danger: Color::Rgb(243, 139, 168),
        }
    }

    /// Style for inactive pane borders.
    pub const fn inactive_border(self) -> Style {
        Style::new().fg(self.border_dim)
    }

    /// Style for hovered dividers / controls.
    pub const fn hover_border(self) -> Style {
        Style::new().fg(self.hover)
    }

    /// Style for the focused pane border.
    pub const fn active_border(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// Style for muted labels.
    pub const fn muted_style(self) -> Style {
        Style::new().fg(self.muted)
    }

    /// Style for clickable chips/pills, brightened on hover.
    pub const fn pill_style(self, fg: Color, hovered: bool) -> Style {
        let base = Style::new().fg(fg).bg(self.chip_bg);
        if hovered {
            base.add_modifier(Modifier::BOLD.union(Modifier::REVERSED))
        } else {
            base.add_modifier(Modifier::BOLD)
        }
    }

    /// Style for highlighted list selections.
    pub const fn highlight_style(self) -> Style {
        Style::new()
            .fg(self.accent)
            .add_modifier(Modifier::BOLD.union(Modifier::REVERSED))
    }
}
