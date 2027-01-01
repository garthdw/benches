//! Pure theme and widget primitives shared across views without depending on `view` or `app`.

use benches_core::grid::Rgb;
use rune::color::srgb_decode;
use rune::{
    Color, ColorScheme, Cursor, Drag, El, IntoTextStr, Phase, Span, Tx, el, row, text, tok,
};

pub(crate) const PILL_RADIUS: f32 = 6.0;
pub(crate) const PILL_PADDING: f32 = 10.0;

/// How wide the strip along an edge is that resizes what it borders.
const RESIZE_GRIP: f32 = 6.0;
/// The sidebar's top padding too, so the traffic lights clear the first project.
pub(crate) const TAB_STRIP_HEIGHT: f32 = 36.0;
pub(crate) const TAB_MAX_WIDTH: f32 = 220.0;
/// How far a digit's badge sticks out of its item: the gap between tabs, so the next can't cover it.
pub(crate) const DIGIT_OVERHANG: f32 = 4.0;
const SCROLL_FADE: f32 = 16.0;

fn background_color(background: Rgb) -> Color {
    let [r, g, b] = [background.r, background.g, background.b]
        .map(|channel| srgb_decode(f32::from(channel) / 255.0));
    Color { r, g, b, a: 1.0 }
}

/// Whether the chrome around a terminal `background` is dark.
pub(crate) fn dark_chrome(background: Rgb) -> bool {
    background_color(background).to_oklab()[0] < 0.6
}

/// Gives the window the native appearance that suits `background`, unless it's `shown` already.
pub(crate) fn match_color_scheme(shown: &mut Option<ColorScheme>, background: Rgb, tx: &mut Tx) {
    let scheme = if dark_chrome(background) {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    };
    if shown.replace(scheme) != Some(scheme) {
        tx.set_color_scheme(scheme);
    }
}

/// Rune's colours with the surfaces in the terminal background's hue, so the window reads as one.
pub(crate) fn chrome_theme(background: Rgb) -> tok::Theme {
    let bg = background_color(background);
    let [lightness, green_red, blue_yellow, _] = bg.to_oklab();
    let dark = dark_chrome(background);
    let base = tok::theme(dark);
    let surface = |lightness| Color::from_oklab([lightness, green_red, blue_yellow, 1.0]);
    let (card, indicator) = if dark {
        // The floor keeps surfaces visible on black, where a step in lightness barely shows.
        ((lightness + 0.045).max(0.2), lightness + 0.2)
    } else {
        (lightness - 0.03, lightness - 0.08)
    };
    tok::Theme {
        bg,
        card: surface(card),
        indicator: surface(indicator),
        card_border: base.card_border.alpha(0.1),
        ..base
    }
}

/// Marks failures, and controls that end a program.
pub(crate) fn danger() -> Color {
    rune::color::oklch(0.66, 0.2, 25.0)
}

/// Marks what runs.
pub(crate) fn success() -> Color {
    rune::color::oklch(0.74, 0.17, 150.0)
}

/// Marks what is paused.
pub(crate) fn warning() -> Color {
    rune::color::oklch(0.8, 0.15, 85.0)
}

pub(crate) fn button(theme: &tok::Theme, key: String, label: &str, active: bool) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .items_center()
        .gap(6.0)
        .fill(if active {
            theme.control_off
        } else {
            Color::TRANSPARENT
        })
}

/// Lightens a control under the pointer. Overlays, so an active control keeps its fill.
pub(crate) fn reactive(theme: &tok::Theme, control: El) -> El {
    control.hover(theme.control_track).press(theme.control_off)
}

pub(crate) fn pill(
    theme: &tok::Theme,
    key: String,
    label: &str,
    active: bool,
    markers: impl IntoIterator<Item = El>,
) -> El {
    let title = pill_title(theme, label, active);
    reactive(
        theme,
        pill_around(theme, key, label, active, markers, title),
    )
}

/// A pill whose label shows in full in a tooltip while it is cut short.
pub(crate) fn tab_pill(
    theme: &tok::Theme,
    key: String,
    label: &str,
    active: bool,
    markers: impl IntoIterator<Item = El>,
) -> El {
    let title = pill_title(theme, label, active).help_when_truncated(label);
    reactive(
        theme,
        pill_around(theme, key, label, active, markers, title),
    )
}

fn pill_title(theme: &tok::Theme, label: &str, active: bool) -> El {
    let medium = active.then(|| Span::new(0, label.len()).weight(500.0));
    pill_text(theme, label, medium.into_iter().collect())
}

fn pill_text(theme: &tok::Theme, label: &str, spans: Vec<Span>) -> El {
    text(label.to_owned())
        .color(theme.text)
        .spans(spans)
        .truncate()
}

/// A pill whose label is styled by `spans`.
pub(crate) fn pill_spans(
    theme: &tok::Theme,
    key: String,
    label: &str,
    active: bool,
    markers: impl IntoIterator<Item = El>,
    spans: Vec<Span>,
) -> El {
    let title = pill_text(theme, label, spans);
    pill_around(theme, key, label, active, markers, title)
}

fn pill_around(
    theme: &tok::Theme,
    key: String,
    label: &str,
    active: bool,
    markers: impl IntoIterator<Item = El>,
    title: El,
) -> El {
    button(theme, key, label, active)
        .px(PILL_PADDING)
        .py(4.0)
        .radius(PILL_RADIUS)
        .children(markers)
        .child(title)
}

pub(crate) fn keycap(theme: &tok::Theme, hint: impl IntoTextStr) -> El {
    keycap_in(theme, tok::type_::LABEL, hint)
}

pub(crate) fn keycap_in(theme: &tok::Theme, font: tok::TextStyle, hint: impl IntoTextStr) -> El {
    el().px(5.0)
        .py(0.5)
        .radius(4.0)
        .fill(theme.control_track)
        .child(text(hint).font(font).color(theme.text_secondary))
}

pub(crate) fn pane_key(session: u64) -> String {
    format!("pane-{session}")
}

/// Keeps `shown` on screen in a scrolling list, also when the list is resized.
pub(crate) fn reveal_shown<S: 'static>(list: El, shown: Option<String>) -> El {
    list.scroll_edge_fade(SCROLL_FADE)
        .scroll_margin(SCROLL_FADE)
        .on_layout_tx(move |_: &mut S, _, tx: &mut Tx| {
            if let Some(shown) = &shown {
                tx.scroll_into_view(shown.clone());
            }
            tx.live_only();
        })
}

/// Tabs in a row, which scrolls when they don't fit, with `shown` kept on screen.
pub(crate) fn scrolling_tabs<S: 'static>(key: &str, shown: Option<String>, tabs: Vec<El>) -> El {
    let list = row()
        .key(key.to_owned())
        .h_full()
        .shrink()
        .gap(4.0)
        // Room for the last tab's digit, which would be clipped.
        .pr(DIGIT_OVERHANG)
        .items_center()
        .scroll_x()
        .scroll_x_wheel(true);
    reveal_shown::<S>(list, shown).children(tabs)
}

/// A strip along an edge that resizes what it borders, now `width` wide: `resize` takes the
/// width a drag began at and how far right it has gone.
pub(crate) fn resize_grip<S: 'static>(key: &str, width: f32, resize: fn(&mut S, f32, f32)) -> El {
    el().key(key.to_owned())
        .w(RESIZE_GRIP)
        .cursor(Cursor::ResizeColumn)
        .on_drag(move |state: &mut S, drag: &mut Drag, tx: &mut Tx| {
            if drag.phase == Phase::Down {
                drag.data = width;
            }
            resize(state, drag.data, drag.dx);
            tx.instant();
        })
}
