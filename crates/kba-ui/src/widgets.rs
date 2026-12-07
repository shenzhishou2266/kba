//! View-agnostic GPUI widget primitives shared by kba screens.
//!
//! Every primitive here takes a plain GPUI click callback
//! (`Fn(&ClickEvent, &mut Window, &mut App)`) so it never mentions a view type.
//! Callers bind `Context::listener` (or any other callback source) at the call
//! site; the visual implementation stays private to this module.

use gpui::{
    AnyElement, App, ClickEvent, FontWeight, SharedString, Window, div, prelude::*, px, relative,
    rgb,
};

use crate::button::{ButtonKind, ButtonSpec, ButtonTone};
use crate::theme::Theme;

/// A round pill/toggle button used for mode switches and segmented controls.
///
/// When `enabled` is false the button is dimmed and takes no click handler.
pub fn pill(
    id: impl Into<SharedString>,
    theme: Theme,
    label: impl Into<String>,
    active: bool,
    enabled: bool,
    width: Option<f32>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::Pill, label)
        .active(active)
        .enabled(enabled)
        .optional_width(width)
        .on_click(on_click)
        .render(theme)
}

/// A square-ish text/icon button used in toolbars and headers.
pub fn header_button(
    id: impl Into<SharedString>,
    theme: Theme,
    label: impl Into<String>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::Header, label)
        .on_click(on_click)
        .render(theme)
}

/// A compact 24px icon button used in list rows.
pub fn icon_button(
    id: impl Into<SharedString>,
    theme: Theme,
    label: impl Into<String>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::Icon, label)
        .enabled(enabled)
        .on_click(on_click)
        .render(theme)
}

/// A circular icon button whose diameter and content are caller-controlled.
pub fn circle_icon_button(
    id: impl Into<SharedString>,
    theme: Theme,
    content: AnyElement,
    primary: bool,
    enabled: bool,
    diameter: f32,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::icon(id, ButtonKind::Circle, content)
        .tone(if primary {
            ButtonTone::Primary
        } else {
            ButtonTone::Neutral
        })
        .enabled(enabled)
        .diameter(diameter)
        .on_click(on_click)
        .render(theme)
}

/// A large filled circular primary action button.
pub fn primary_circle_button(
    id: impl Into<SharedString>,
    theme: Theme,
    content: AnyElement,
    enabled: bool,
    diameter: f32,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::icon(id, ButtonKind::PrimaryCircle, content)
        .enabled(enabled)
        .diameter(diameter)
        .on_click(on_click)
        .render(theme)
}

/// A rectangular primary/secondary action button.
pub fn action_button(
    id: impl Into<SharedString>,
    theme: Theme,
    label: impl Into<String>,
    primary: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::Action, label)
        .tone(if primary {
            ButtonTone::Primary
        } else {
            ButtonTone::Neutral
        })
        .enabled(enabled)
        .on_click(on_click)
        .render(theme)
}

/// An action button used inside modal save prompts.
pub fn save_prompt_button(
    id: impl Into<SharedString>,
    theme: Theme,
    label: impl Into<String>,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::Modal, label)
        .tone(if primary {
            ButtonTone::Primary
        } else {
            ButtonTone::Neutral
        })
        .on_click(on_click)
        .render(theme)
}

/// A flat navigation tab label.
pub fn nav_tab(
    id: impl Into<SharedString>,
    label: impl Into<String>,
    active: bool,
    theme: Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::NavTab, label)
        .active(active)
        .on_click(on_click)
        .render(theme)
}

/// The rounded "settings" entry in the top navigation bar.
///
/// Kept for call-site compatibility; the id and label are policy and now live
/// in [`settings_entry_named`].
pub fn settings_entry(
    theme: Theme,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    settings_entry_named("nav-settings", "设置", theme, active, on_click)
}

/// The same chip with caller-supplied id and label.
pub fn settings_entry_named(
    id: impl Into<SharedString>,
    label: impl Into<String>,
    theme: Theme,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    ButtonSpec::label(id, ButtonKind::Settings, label)
        .active(active)
        .on_click(on_click)
        .render(theme)
}

/// A titled settings card wrapping arbitrary content.
pub fn settings_section(
    theme: Theme,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    body: AnyElement,
) -> AnyElement {
    let title: String = title.into();
    let subtitle: String = subtitle.into();
    div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .p(px(20.0))
        .rounded(px(14.0))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(div().text_lg().font_weight(FontWeight::BOLD).child(title))
                .child(div().text_xs().text_color(rgb(theme.muted)).child(subtitle)),
        )
        .child(body)
        .into_any_element()
}

/// A thin horizontal progress bar with a rounded filled portion.
pub fn progress_bar(theme: Theme, fraction: f32) -> AnyElement {
    div()
        .w_full()
        .h(px(5.0))
        .rounded(px(999.0))
        .bg(rgb(theme.surface_raised))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0.0, 1.0)))
                .rounded(px(999.0))
                .bg(rgb(theme.accent)),
        )
        .into_any_element()
}

/// A legend entry: a small colour swatch followed by a muted label.
pub fn pitch_legend(theme: Theme, label: impl Into<String>, color: u32) -> AnyElement {
    let label: String = label.into();
    div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(div().size(px(7.0)).rounded(px(2.0)).bg(rgb(color)))
        .child(div().text_xs().text_color(rgb(theme.muted)).child(label))
        .into_any_element()
}

/// Text glyph sized for player step controls.
pub fn player_step_icon(symbol: impl Into<String>) -> AnyElement {
    let symbol: String = symbol.into();
    div().text_lg().child(symbol).into_any_element()
}

/// Text glyph sized for track skip controls.
pub fn player_track_icon(symbol: impl Into<String>) -> AnyElement {
    let symbol: String = symbol.into();
    div().text_sm().child(symbol).into_any_element()
}

/// The white pause glyph used by the player.
pub fn player_pause_icon() -> AnyElement {
    player_pause_icon_with_color(0xffffff)
}

/// The pause glyph painted in a caller-chosen colour.
pub fn player_pause_icon_with_color(color: u32) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(3.0))
        .child(div().w(px(3.0)).h(px(12.0)).rounded(px(1.5)).bg(rgb(color)))
        .child(div().w(px(3.0)).h(px(12.0)).rounded(px(1.5)).bg(rgb(color)))
        .into_any_element()
}
