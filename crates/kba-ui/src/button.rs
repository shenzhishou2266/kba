//! One deep module for every clickable surface in kba.
//!
//! A [`ButtonSpec`] carries the data (id, kind, content, state, callback) and
//! [`ButtonSpec::render`] is the single place that turns it into GPUI markup.
//! Geometry, radius, typography, colours, hover/press/disabled behaviour live
//! here once, so the public helpers in [`crate::widgets`] only map their old
//! signatures onto a spec.
//!
//! The policy half of this module (everything down to [`resolve_style`]) uses
//! no GPUI types at all, which keeps the state-precedence rules unit-testable
//! without a window or an app context.

use gpui::{
    AnyElement, App, ClickEvent, FontWeight, SharedString, Window, div, prelude::*, px, rgb,
};

use crate::theme::Theme;

const WHITE: u32 = 0xffffff;

/// The internal differences between clickable surfaces.
///
/// `NavTab` and `Settings` are listed alongside the generic button kinds so the
/// compatibility helpers for the flat nav tab and the settings chip can share
/// the exact same renderer instead of duplicating a div chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// Rounded toggle/segmented-control pill.
    Pill,
    /// Square-ish toolbar/header button.
    Header,
    /// Compact list-row icon button.
    Icon,
    /// Circular icon button with a caller-controlled diameter.
    Circle,
    /// Large filled circular primary action.
    PrimaryCircle,
    /// Rectangular primary/secondary action.
    Action,
    /// Action button inside a modal save prompt.
    Modal,
    /// Flat navigation tab label.
    NavTab,
    /// Rounded "settings" chip in the navigation bar.
    Settings,
    /// Small rounded tab/filter chip (library tabs, leaderboard ranges).
    Chip,
    /// Compact text action used inside dense list rows.
    Compact,
}

/// Emphasised (filled accent) versus neutral surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonTone {
    #[default]
    Neutral,
    Primary,
}

/// Which GPUI text step a kind uses. `Inherit` leaves the size untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextSize {
    Inherit,
    Xs,
    Sm,
    Lg,
    TwoXl,
}

/// Interaction state after disabled/hover/pressed precedence is applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PseudoState {
    Rest,
    Hover,
    Pressed,
}

/// Fixed geometry for a kind. Zero padding/radius means "emit nothing".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonMetrics {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub padding_x: f32,
    pub padding_y: f32,
    pub shrink: bool,
    pub radius: f32,
}

/// Resolved colours. `background: None` means the surface stays transparent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonColors {
    pub background: Option<u32>,
    pub foreground: u32,
    pub hover_background: Option<u32>,
    pub hover_foreground: Option<u32>,
}

/// Fully resolved visual policy for one button state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ButtonStyle {
    pub metrics: ButtonMetrics,
    pub colors: ButtonColors,
    pub text_size: TextSize,
    pub bold: bool,
    pub opacity: f32,
    pub pressed_opacity: f32,
}

/// Inputs the pure policy needs; mirrors the relevant [`ButtonSpec`] fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleRequest {
    pub kind: ButtonKind,
    pub tone: ButtonTone,
    pub active: bool,
    pub enabled: bool,
    pub width: Option<f32>,
    pub diameter: Option<f32>,
}

/// Disabled state always wins: a disabled surface never takes hover or press
/// styling, even when it is logically active.
pub fn pseudo_state(enabled: bool, hovered: bool, pressed: bool) -> PseudoState {
    if !enabled {
        PseudoState::Rest
    } else if pressed {
        PseudoState::Pressed
    } else if hovered {
        PseudoState::Hover
    } else {
        PseudoState::Rest
    }
}

fn disabled_opacity(kind: ButtonKind) -> f32 {
    match kind {
        ButtonKind::Icon => 0.35,
        ButtonKind::Circle => 0.38,
        ButtonKind::Action => 0.45,
        ButtonKind::Pill
        | ButtonKind::Header
        | ButtonKind::PrimaryCircle
        | ButtonKind::Modal
        | ButtonKind::NavTab
        | ButtonKind::Settings
        | ButtonKind::Chip => 0.4,
        ButtonKind::Compact => 0.45,
    }
}

fn metrics(kind: ButtonKind, width: Option<f32>, diameter: Option<f32>) -> ButtonMetrics {
    let circle = ButtonMetrics {
        width: Some(diameter.unwrap_or(40.0)),
        height: Some(diameter.unwrap_or(40.0)),
        padding_x: 0.0,
        padding_y: 0.0,
        shrink: false,
        radius: 999.0,
    };

    match kind {
        ButtonKind::Pill => ButtonMetrics {
            width,
            height: None,
            padding_x: if width.is_some() { 0.0 } else { 18.0 },
            padding_y: 10.0,
            shrink: false,
            radius: 999.0,
        },
        ButtonKind::Header => ButtonMetrics {
            width: Some(40.0),
            height: Some(40.0),
            padding_x: 0.0,
            padding_y: 0.0,
            shrink: false,
            radius: 999.0,
        },
        ButtonKind::Icon => ButtonMetrics {
            width: Some(24.0),
            height: Some(24.0),
            padding_x: 0.0,
            padding_y: 0.0,
            shrink: true,
            radius: 5.0,
        },
        ButtonKind::Circle => ButtonMetrics {
            shrink: true,
            ..circle
        },
        ButtonKind::PrimaryCircle => circle,
        ButtonKind::Action => ButtonMetrics {
            width: None,
            height: None,
            padding_x: 14.0,
            padding_y: 7.0,
            shrink: false,
            radius: 6.0,
        },
        ButtonKind::Modal => ButtonMetrics {
            width: None,
            height: None,
            padding_x: 14.0,
            padding_y: 8.0,
            shrink: false,
            radius: 6.0,
        },
        ButtonKind::NavTab => ButtonMetrics {
            width: None,
            height: None,
            padding_x: 4.0,
            padding_y: 2.0,
            shrink: false,
            radius: 0.0,
        },
        ButtonKind::Settings => ButtonMetrics {
            width: None,
            height: None,
            padding_x: 12.0,
            padding_y: 5.0,
            shrink: false,
            radius: 999.0,
        },
        ButtonKind::Chip => ButtonMetrics {
            width,
            height: None,
            padding_x: if width.is_some() { 0.0 } else { 14.0 },
            padding_y: 6.0,
            shrink: false,
            radius: 999.0,
        },
        ButtonKind::Compact => ButtonMetrics {
            width: None,
            height: None,
            padding_x: 10.0,
            padding_y: 4.0,
            shrink: false,
            radius: 4.0,
        },
    }
}

fn text_size(kind: ButtonKind) -> TextSize {
    match kind {
        ButtonKind::Pill
        | ButtonKind::Action
        | ButtonKind::Modal
        | ButtonKind::Settings
        | ButtonKind::Chip => TextSize::Sm,
        ButtonKind::Compact => TextSize::Xs,
        ButtonKind::Header => TextSize::Lg,
        ButtonKind::Icon => TextSize::Xs,
        ButtonKind::Circle | ButtonKind::NavTab => TextSize::Inherit,
        ButtonKind::PrimaryCircle => TextSize::TwoXl,
    }
}

/// Resolve the full visual policy for a button.
///
/// Precedence, in order:
/// 1. disabled: dim opacity, fall back to a neutral background where the kind
///    has an enabled-only fill, and never gain hover/press styling;
/// 2. active: for `Pill`/`Settings` an active surface keeps its accent fill,
///    including on hover;
/// 3. tone: `Primary` means accent fill plus white text.
pub fn resolve_style(request: StyleRequest, theme: Theme) -> ButtonStyle {
    let StyleRequest {
        kind,
        tone,
        active,
        enabled,
        width,
        diameter,
    } = request;

    let (background, foreground, hover_background, hover_foreground, pressed_opacity) = match kind {
        ButtonKind::Pill => {
            let background = if active {
                theme.accent
            } else {
                theme.surface_raised
            };
            let foreground = if active { WHITE } else { theme.text };
            (Some(background), foreground, None, None, 0.8)
        }
        ButtonKind::Header => (
            Some(theme.surface),
            theme.muted,
            Some(theme.surface_raised),
            Some(theme.text),
            1.0,
        ),
        ButtonKind::Icon => (
            Some(theme.surface),
            if enabled { theme.text } else { theme.muted },
            Some(theme.border),
            None,
            1.0,
        ),
        ButtonKind::Circle => {
            if tone == ButtonTone::Primary {
                (Some(theme.accent), WHITE, Some(theme.accent), None, 0.75)
            } else {
                (
                    Some(theme.surface_raised),
                    theme.text,
                    Some(theme.border),
                    None,
                    0.75,
                )
            }
        }
        ButtonKind::PrimaryCircle => (
            Some(if enabled {
                theme.accent
            } else {
                theme.surface_raised
            }),
            WHITE,
            None,
            None,
            0.85,
        ),
        ButtonKind::Action | ButtonKind::Modal => {
            let primary = tone == ButtonTone::Primary;
            (
                Some(if primary {
                    theme.accent
                } else {
                    theme.surface_raised
                }),
                if primary { WHITE } else { theme.text },
                None,
                None,
                0.8,
            )
        }
        ButtonKind::NavTab => (
            None,
            if active { theme.text } else { theme.muted },
            None,
            Some(theme.text),
            1.0,
        ),
        ButtonKind::Settings => {
            let background = if active {
                theme.accent
            } else {
                theme.surface_raised
            };
            (
                Some(background),
                if active { WHITE } else { theme.text },
                Some(if active { theme.accent } else { theme.border }),
                None,
                1.0,
            )
        }
        ButtonKind::Chip => (
            Some(if active { theme.accent } else { theme.surface }),
            if active { WHITE } else { theme.muted },
            None,
            Some(if active { WHITE } else { theme.text }),
            1.0,
        ),
        ButtonKind::Compact => (
            Some(theme.surface_raised),
            theme.text,
            Some(theme.border),
            None,
            1.0,
        ),
    };

    ButtonStyle {
        metrics: metrics(kind, width, diameter),
        colors: ButtonColors {
            background,
            foreground,
            hover_background,
            hover_foreground,
        },
        text_size: text_size(kind),
        bold: kind == ButtonKind::PrimaryCircle,
        opacity: if enabled { 1.0 } else { disabled_opacity(kind) },
        pressed_opacity,
    }
}

/// What a button renders inside its surface.
pub enum ButtonContent {
    Label(String),
    Icon(AnyElement),
}

/// The complete description of one clickable surface.
///
/// Built with the chainable helpers, then rendered with [`Self::render`].
pub struct ButtonSpec {
    id: SharedString,
    kind: ButtonKind,
    content: ButtonContent,
    tone: ButtonTone,
    active: bool,
    enabled: bool,
    width: Option<f32>,
    diameter: Option<f32>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl ButtonSpec {
    /// A text-labelled button.
    pub fn label(id: impl Into<SharedString>, kind: ButtonKind, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind,
            content: ButtonContent::Label(label.into()),
            tone: ButtonTone::Neutral,
            active: false,
            enabled: true,
            width: None,
            diameter: None,
            on_click: None,
        }
    }

    /// A button wrapping caller-built content (icons, custom glyphs).
    pub fn icon(id: impl Into<SharedString>, kind: ButtonKind, content: AnyElement) -> Self {
        Self {
            id: id.into(),
            kind,
            content: ButtonContent::Icon(content),
            tone: ButtonTone::Neutral,
            active: false,
            enabled: true,
            width: None,
            diameter: None,
            on_click: None,
        }
    }

    pub fn tone(mut self, tone: ButtonTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn primary(self) -> Self {
        self.tone(ButtonTone::Primary)
    }

    /// Active means "selected" for `Pill`/`NavTab`/`Settings`; other kinds
    /// ignore it.
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Fixed width for `Pill`; other kinds derive their width from metrics.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn optional_width(mut self, width: Option<f32>) -> Self {
        self.width = width;
        self
    }

    pub fn diameter(mut self, diameter: f32) -> Self {
        self.diameter = Some(diameter);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// The single renderer for every supported surface.
    pub fn render(self, theme: Theme) -> AnyElement {
        let Self {
            id,
            kind,
            content,
            tone,
            active,
            enabled,
            width,
            diameter,
            on_click,
        } = self;

        let style = resolve_style(
            StyleRequest {
                kind,
                tone,
                active,
                enabled,
                width,
                diameter,
            },
            theme,
        );
        let ButtonStyle {
            metrics,
            colors,
            text_size,
            bold,
            opacity,
            pressed_opacity,
        } = style;

        let mut element = div().id(id).flex().items_center().justify_center();

        if let Some(width) = metrics.width {
            element = element.w(px(width));
        }
        if let Some(height) = metrics.height {
            element = element.h(px(height));
        }
        if metrics.shrink {
            element = element.flex_shrink_0();
        }
        if metrics.padding_x > 0.0 {
            element = element.px(px(metrics.padding_x));
        }
        if metrics.padding_y > 0.0 {
            element = element.py(px(metrics.padding_y));
        }
        if metrics.radius > 0.0 {
            element = element.rounded(px(metrics.radius));
        }
        if let Some(background) = colors.background {
            element = element.bg(rgb(background));
        }
        element = match text_size {
            TextSize::Inherit => element,
            TextSize::Xs => element.text_xs(),
            TextSize::Sm => element.text_sm(),
            TextSize::Lg => element.text_lg(),
            TextSize::TwoXl => element.text_2xl(),
        };
        if bold {
            element = element.font_weight(FontWeight::BOLD);
        }
        element = element.text_color(rgb(colors.foreground));
        if opacity < 1.0 {
            element = element.opacity(opacity);
        }

        let hover_background = colors.hover_background;
        let hover_foreground = colors.hover_foreground;
        element = element.when(enabled, move |this| {
            let this = this.cursor_pointer().hover(move |this| {
                let this = if let Some(background) = hover_background {
                    this.bg(rgb(background))
                } else {
                    this
                };
                if let Some(foreground) = hover_foreground {
                    this.text_color(rgb(foreground))
                } else {
                    this
                }
            });
            let this = if pressed_opacity < 1.0 {
                this.active(move |this| this.opacity(pressed_opacity))
            } else {
                this
            };
            match on_click {
                Some(handler) => this.on_click(handler),
                None => this,
            }
        });

        match content {
            ButtonContent::Label(label) => element.child(label).into_any_element(),
            ButtonContent::Icon(content) => element.child(content).into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Theme, ThemeMode};

    fn request(kind: ButtonKind) -> StyleRequest {
        StyleRequest {
            kind,
            tone: ButtonTone::Neutral,
            active: false,
            enabled: true,
            width: None,
            diameter: None,
        }
    }

    #[test]
    fn geometry_matches_existing_primitives() {
        let pill = resolve_style(request(ButtonKind::Pill), Theme::DARK);
        assert_eq!(pill.metrics.padding_x, 18.0);
        assert_eq!(pill.metrics.padding_y, 10.0);
        assert_eq!(pill.metrics.radius, 999.0);
        assert_eq!(pill.metrics.width, None);

        let fixed_pill = resolve_style(
            StyleRequest {
                width: Some(120.0),
                ..request(ButtonKind::Pill)
            },
            Theme::DARK,
        );
        assert_eq!(fixed_pill.metrics.width, Some(120.0));
        assert_eq!(fixed_pill.metrics.padding_x, 0.0);
        assert_eq!(fixed_pill.metrics.padding_y, 10.0);

        let icon = resolve_style(request(ButtonKind::Icon), Theme::DARK);
        assert_eq!(
            (icon.metrics.width, icon.metrics.height),
            (Some(24.0), Some(24.0))
        );
        assert!(icon.metrics.shrink);
        assert_eq!(icon.metrics.radius, 5.0);

        let action = resolve_style(request(ButtonKind::Action), Theme::DARK);
        assert_eq!(
            (action.metrics.padding_x, action.metrics.padding_y),
            (14.0, 7.0)
        );
        assert_eq!(action.metrics.radius, 6.0);

        let modal = resolve_style(request(ButtonKind::Modal), Theme::DARK);
        assert_eq!(
            (modal.metrics.padding_x, modal.metrics.padding_y),
            (14.0, 8.0)
        );
    }

    #[test]
    fn circle_diameter_drives_both_axes() {
        let circle = resolve_style(
            StyleRequest {
                diameter: Some(52.0),
                ..request(ButtonKind::Circle)
            },
            Theme::DARK,
        );
        assert_eq!(
            (circle.metrics.width, circle.metrics.height),
            (Some(52.0), Some(52.0))
        );
        assert!(circle.metrics.shrink);

        let primary = resolve_style(
            StyleRequest {
                diameter: Some(82.0),
                ..request(ButtonKind::PrimaryCircle)
            },
            Theme::DARK,
        );
        assert_eq!(
            (primary.metrics.width, primary.metrics.height),
            (Some(82.0), Some(82.0))
        );
        assert!(!primary.metrics.shrink);
    }

    #[test]
    fn kind_selects_typography() {
        assert_eq!(text_size(ButtonKind::Pill), TextSize::Sm);
        assert_eq!(text_size(ButtonKind::Header), TextSize::Lg);
        assert_eq!(text_size(ButtonKind::Icon), TextSize::Xs);
        assert_eq!(text_size(ButtonKind::Circle), TextSize::Inherit);
        assert_eq!(text_size(ButtonKind::PrimaryCircle), TextSize::TwoXl);
        assert_eq!(text_size(ButtonKind::Action), TextSize::Sm);
        assert_eq!(text_size(ButtonKind::NavTab), TextSize::Inherit);

        let primary = resolve_style(request(ButtonKind::PrimaryCircle), Theme::DARK);
        assert!(primary.bold);
        let action = resolve_style(request(ButtonKind::Action), Theme::DARK);
        assert!(!action.bold);
    }

    #[test]
    fn primary_tone_uses_accent_fill_and_white_text() {
        let action = resolve_style(
            StyleRequest {
                tone: ButtonTone::Primary,
                ..request(ButtonKind::Action)
            },
            Theme::LIGHT,
        );
        assert_eq!(action.colors.background, Some(Theme::LIGHT.accent));
        assert_eq!(action.colors.foreground, WHITE);

        let neutral = resolve_style(request(ButtonKind::Action), Theme::LIGHT);
        assert_eq!(neutral.colors.background, Some(Theme::LIGHT.surface_raised));
        assert_eq!(neutral.colors.foreground, Theme::LIGHT.text);
    }

    #[test]
    fn disabled_state_has_priority_over_hover_and_press() {
        assert_eq!(pseudo_state(false, false, false), PseudoState::Rest);
        assert_eq!(pseudo_state(false, true, false), PseudoState::Rest);
        assert_eq!(pseudo_state(false, true, true), PseudoState::Rest);

        let disabled = resolve_style(
            StyleRequest {
                enabled: false,
                ..request(ButtonKind::PrimaryCircle)
            },
            Theme::DARK,
        );
        assert_eq!(disabled.colors.background, Some(Theme::DARK.surface_raised));
        assert_eq!(disabled.opacity, 0.4);

        let enabled = resolve_style(request(ButtonKind::PrimaryCircle), Theme::DARK);
        assert_eq!(enabled.colors.background, Some(Theme::DARK.accent));
        assert_eq!(enabled.opacity, 1.0);
    }

    #[test]
    fn pressed_state_has_priority_over_hover() {
        assert_eq!(pseudo_state(true, false, false), PseudoState::Rest);
        assert_eq!(pseudo_state(true, true, false), PseudoState::Hover);
        assert_eq!(pseudo_state(true, false, true), PseudoState::Pressed);
        assert_eq!(pseudo_state(true, true, true), PseudoState::Pressed);
    }

    #[test]
    fn active_pill_keeps_accent_and_white_text() {
        let active = resolve_style(
            StyleRequest {
                active: true,
                ..request(ButtonKind::Pill)
            },
            Theme::DARK,
        );
        assert_eq!(active.colors.background, Some(Theme::DARK.accent));
        assert_eq!(active.colors.foreground, WHITE);
        assert_eq!(active.colors.hover_background, None);

        let inactive = resolve_style(request(ButtonKind::Pill), Theme::DARK);
        assert_eq!(inactive.colors.background, Some(Theme::DARK.surface_raised));
        assert_eq!(inactive.colors.foreground, Theme::DARK.text);
    }

    #[test]
    fn active_settings_chip_wins_over_hover() {
        let active = resolve_style(
            StyleRequest {
                active: true,
                ..request(ButtonKind::Settings)
            },
            Theme::DARK,
        );
        assert_eq!(active.colors.background, Some(Theme::DARK.accent));
        assert_eq!(active.colors.hover_background, Some(Theme::DARK.accent));

        let inactive = resolve_style(request(ButtonKind::Settings), Theme::DARK);
        assert_eq!(inactive.colors.hover_background, Some(Theme::DARK.border));
    }

    #[test]
    fn disabled_pill_is_dimmed_but_keeps_its_active_fill() {
        let disabled_active = resolve_style(
            StyleRequest {
                active: true,
                enabled: false,
                ..request(ButtonKind::Pill)
            },
            Theme::DARK,
        );
        assert_eq!(disabled_active.colors.background, Some(Theme::DARK.accent));
        assert_eq!(disabled_active.opacity, 0.4);

        let disabled_icon = resolve_style(
            StyleRequest {
                enabled: false,
                ..request(ButtonKind::Icon)
            },
            Theme::DARK,
        );
        assert_eq!(disabled_icon.colors.foreground, Theme::DARK.muted);
        assert_eq!(disabled_icon.opacity, 0.35);
    }

    #[test]
    fn nav_tab_and_settings_keep_transparent_or_chip_surfaces() {
        let tab = resolve_style(request(ButtonKind::NavTab), Theme::DARK);
        assert_eq!(tab.colors.background, None);
        assert_eq!(tab.colors.foreground, Theme::DARK.muted);
        assert_eq!(tab.colors.hover_foreground, Some(Theme::DARK.text));

        let active_tab = resolve_style(
            StyleRequest {
                active: true,
                ..request(ButtonKind::NavTab)
            },
            Theme::DARK,
        );
        assert_eq!(active_tab.colors.foreground, Theme::DARK.text);

        let settings = resolve_style(request(ButtonKind::Settings), Theme::DARK);
        assert_eq!(settings.colors.background, Some(Theme::DARK.surface_raised));
        assert_eq!(settings.metrics.padding_x, 12.0);
        assert_eq!(settings.metrics.padding_y, 5.0);
    }

    #[test]
    fn chip_matches_library_and_leaderboard_filters() {
        let chip = resolve_style(request(ButtonKind::Chip), Theme::DARK);
        assert_eq!(
            (chip.metrics.padding_x, chip.metrics.padding_y),
            (14.0, 6.0)
        );
        assert_eq!(chip.metrics.radius, 999.0);
        assert_eq!(chip.text_size, TextSize::Sm);
        assert_eq!(chip.colors.background, Some(Theme::DARK.surface));
        assert_eq!(chip.colors.foreground, Theme::DARK.muted);
        assert_eq!(chip.colors.hover_background, None);
        assert_eq!(chip.colors.hover_foreground, Some(Theme::DARK.text));
        assert_eq!(chip.opacity, 1.0);
    }

    #[test]
    fn active_chip_uses_accent_fill_and_keeps_white_on_hover() {
        let active = resolve_style(
            StyleRequest {
                active: true,
                ..request(ButtonKind::Chip)
            },
            Theme::DARK,
        );
        assert_eq!(active.colors.background, Some(Theme::DARK.accent));
        assert_eq!(active.colors.foreground, WHITE);
        assert_eq!(active.colors.hover_background, None);
        assert_eq!(active.colors.hover_foreground, Some(WHITE));
    }

    #[test]
    fn fixed_width_chip_drops_horizontal_padding() {
        let fixed = resolve_style(
            StyleRequest {
                width: Some(88.0),
                ..request(ButtonKind::Chip)
            },
            Theme::DARK,
        );
        assert_eq!(fixed.metrics.width, Some(88.0));
        assert_eq!(fixed.metrics.padding_x, 0.0);
        assert_eq!(fixed.metrics.padding_y, 6.0);
    }

    #[test]
    fn compact_action_matches_dense_row_button() {
        let compact = resolve_style(request(ButtonKind::Compact), Theme::DARK);
        assert_eq!(
            (compact.metrics.padding_x, compact.metrics.padding_y),
            (10.0, 4.0)
        );
        assert_eq!(compact.metrics.radius, 4.0);
        assert_eq!(compact.text_size, TextSize::Xs);
        assert_eq!(compact.colors.background, Some(Theme::DARK.surface_raised));
        assert_eq!(compact.colors.foreground, Theme::DARK.text);
        assert_eq!(compact.colors.hover_background, Some(Theme::DARK.border));
        assert_eq!(compact.colors.hover_foreground, None);
        assert_eq!(compact.opacity, 1.0);

        let disabled = resolve_style(
            StyleRequest {
                enabled: false,
                ..request(ButtonKind::Compact)
            },
            Theme::DARK,
        );
        assert_eq!(disabled.opacity, 0.45);
    }

    #[test]
    fn style_is_pure_per_theme() {
        let dark = resolve_style(
            request(ButtonKind::Header),
            Theme::for_mode(ThemeMode::Dark),
        );
        let light = resolve_style(
            request(ButtonKind::Header),
            Theme::for_mode(ThemeMode::Light),
        );
        assert_eq!(dark.colors.background, Some(Theme::DARK.surface));
        assert_eq!(light.colors.background, Some(Theme::LIGHT.surface));
        assert_ne!(dark.colors.foreground, light.colors.foreground);
    }
}
