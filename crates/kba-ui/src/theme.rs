/// Which colour scheme the app uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub const ALL: [Self; 2] = [Self::Dark, Self::Light];

    /// Maps a persisted setting to a mode; unknown values fall back to dark.
    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            _ => Self::Dark,
        }
    }

    pub fn as_setting(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Dark => "适合昏暗环境，突出舞台与封面",
            Self::Light => "明亮清爽，白天使用更舒适",
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// Colors are stored as `0xRRGGBB` so this crate stays independent of GPUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub background: u32,
    pub surface: u32,
    pub surface_raised: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub success: u32,
    pub danger: u32,
    /// Marks the reference (original vocal) pitch in the pitch graph.
    pub pitch_reference: u32,
}

impl Theme {
    pub const DARK: Self = Self {
        background: 0x0e0e11,
        surface: 0x17171c,
        surface_raised: 0x212129,
        border: 0x2a2a33,
        text: 0xf4f4f6,
        muted: 0x8d8d98,
        accent: 0xff4d6d,
        success: 0x4ade80,
        danger: 0xff6b6b,
        pitch_reference: 0x9dc0ff,
    };

    pub const LIGHT: Self = Self {
        background: 0xf4f5f7,
        surface: 0xffffff,
        surface_raised: 0xeceef2,
        border: 0xd9dde4,
        text: 0x1c1d22,
        muted: 0x686a75,
        accent: 0xd92f56,
        success: 0x15803d,
        danger: 0xb91c1c,
        pitch_reference: 0x3568c9,
    };

    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Light => Self::LIGHT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_roundtrips_for_every_mode() {
        for mode in ThemeMode::ALL {
            assert_eq!(ThemeMode::from_setting(mode.as_setting()), mode);
        }
    }

    #[test]
    fn from_setting_trims_and_ignores_case() {
        assert_eq!(ThemeMode::from_setting("light"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_setting("LIGHT"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_setting("  LiGhT \t"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_setting("Dark"), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_setting("  dark\n"), ThemeMode::Dark);
    }

    #[test]
    fn from_setting_falls_back_to_dark() {
        assert_eq!(ThemeMode::from_setting(""), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_setting("   "), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_setting("sepia"), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_setting("auto"), ThemeMode::Dark);
    }

    #[test]
    fn all_modes_are_distinct_and_described() {
        assert_eq!(ThemeMode::ALL.len(), 2);
        assert_ne!(ThemeMode::ALL[0], ThemeMode::ALL[1]);
        for mode in ThemeMode::ALL {
            assert!(!mode.label().is_empty());
            assert!(!mode.description().is_empty());
            assert!(!mode.as_setting().is_empty());
        }
        assert!(ThemeMode::Dark.is_dark());
        assert!(!ThemeMode::Light.is_dark());
    }
}
