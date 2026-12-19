//! Stateless building blocks for the views in `app`.

use gpui::{
    Div, ElementId, FontWeight, IntoElement, ParentElement, SharedString, Stateful, Styled, Svg,
    div, linear_color_stop, linear_gradient, prelude::*, px, rgb, rgba, svg,
};

use crate::assets::Icon;
use crate::jellyfin::{Item, TICKS_PER_SECOND};
use crate::theme::*;

pub fn icon(icon: Icon, size: f32, color: u32) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(rgb(color))
}

/// `color` with its alpha replaced: `with_alpha(BG, 0)` is a transparent BG.
pub fn with_alpha(color: u32, alpha: u8) -> u32 {
    ((color & 0x00ff_ffff) << 8) | alpha as u32
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonStyle {
    /// Filled with the accent color: the main action on a screen.
    Primary,
    /// Translucent, for use over artwork.
    Secondary,
}

/// A rounded button with an optional leading icon. `focused` draws the remote's ring.
pub fn pill_button(
    id: impl Into<ElementId>,
    leading: Option<Icon>,
    label: impl Into<SharedString>,
    style: ButtonStyle,
    focused: bool,
) -> Stateful<Div> {
    let (bg, hover, fg) = match style {
        ButtonStyle::Primary => (rgb(ACCENT), rgb(ACCENT_HOVER), ON_ACCENT),
        ButtonStyle::Secondary => (rgba(CHIP_BG), rgba(CHIP_HOVER), TEXT),
    };
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_6()
        .py(px(10.))
        .rounded_full()
        .border_2()
        .border_color(rgba(if focused { with_alpha(FOCUS, 0xff) } else { 0 }))
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .cursor_pointer()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .when_some(leading, |this, leading| this.child(icon(leading, 20., fg)))
        .child(label.into())
}

/// A round, translucent icon-only button.
pub fn icon_button(id: impl Into<ElementId>, glyph: Icon) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(44.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(CHIP_BG))
        .hover(|s| s.bg(rgba(CHIP_HOVER)))
        .cursor_pointer()
        .child(icon(glyph, 22., TEXT))
}

/// A small rounded label, e.g. a genre.
pub fn chip(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px_3()
        .py_1()
        .rounded_lg()
        .bg(rgba(CHIP_BG))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(TEXT))
        .child(text.into())
}

/// "2019 • 1h 32m • ★ 7.4 • PG-13", or None when there is nothing to show.
pub fn meta_line(item: &Item) -> Option<Div> {
    let mut parts: Vec<gpui::AnyElement> = Vec::new();
    let text = |s: String| div().child(s).into_any_element();
    if let Some(year) = item.production_year {
        parts.push(text(year.to_string()));
    }
    if let Some(ticks) = item.run_time_ticks.filter(|t| *t > 0) {
        parts.push(text(format_runtime(ticks / TICKS_PER_SECOND)));
    }
    if let Some(score) = item.community_rating {
        parts.push(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(icon(Icon::Star, 18., ACCENT))
                .child(format!("{score:.1}"))
                .into_any_element(),
        );
    }
    if let Some(rating) = &item.official_rating {
        parts.push(text(rating.clone()));
    }
    if parts.is_empty() {
        return None;
    }
    let mut row = div()
        .flex()
        .items_center()
        .gap_3()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT));
    for (ix, part) in parts.into_iter().enumerate() {
        if ix > 0 {
            row = row.child(div().text_color(rgb(TEXT_DIM)).child("•"));
        }
        row = row.child(part);
    }
    Some(row)
}

/// Genre chips, at most four.
pub fn genre_chips(item: &Item) -> Option<Div> {
    (!item.genres.is_empty()).then(|| {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(item.genres.iter().take(4).map(|g| chip(g.clone())))
    })
}

/// Fades a backdrop into the background on its left and bottom edges, so text
/// on top of it stays readable.
/// Two layers, each covering the whole backdrop: the Pi's GPU pays per layer.
pub fn backdrop_fades() -> [Div; 2] {
    [
        // Also dims the rest of the picture a quarter, for the text on top.
        div().absolute().inset_0().bg(linear_gradient(
            90.,
            linear_color_stop(rgb(BG), 0.),
            linear_color_stop(rgba(0x0000_0040), 0.55),
        )),
        div().absolute().inset_0().bg(linear_gradient(
            180.,
            linear_color_stop(rgba(with_alpha(BG, 0)), 0.4),
            linear_color_stop(rgb(BG), 0.97),
        )),
    ]
}

pub fn section_title(text: impl Into<SharedString>) -> Div {
    div()
        .text_2xl()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT))
        .child(text.into())
}

pub fn status(text: impl Into<SharedString>) -> Div {
    div().text_lg().text_color(rgb(TEXT_DIM)).child(text.into())
}

pub fn error_status(text: SharedString) -> Div {
    div().text_color(rgb(DANGER)).child(text).child(
        div()
            .text_sm()
            .text_color(rgb(TEXT_DIM))
            .child("Press F5 to retry."),
    )
}

/// Up to two initials for an avatar: "Ada Lovelace" → "AL", "tv" → "TV".
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let letters: String = match words.as_slice() {
        [] => String::new(),
        [one] => one.chars().take(2).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

/// 5520 → "1h 32m", 629 → "10m 29s".
pub fn format_runtime(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m >= 10 {
        format!("{m}m")
    } else {
        format!("{m}m {s:02}s")
    }
}

/// A playback position: 3725 → "1:02:05", 65 → "1:05".
pub fn format_time(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("tv"), "TV");
        assert_eq!(initials(""), "");
        assert_eq!(format_runtime(5520), "1h 32m");
        assert_eq!(format_runtime(629), "10m");
        assert_eq!(format_runtime(329), "5m 29s");
        assert_eq!(format_time(3725), "1:02:05");
        assert_eq!(with_alpha(0x111316, 0x80), 0x1113_1680);
    }
}
