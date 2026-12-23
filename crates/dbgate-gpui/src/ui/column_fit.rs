use gpui::*;
use gpui_component::ActiveTheme;

pub(super) fn measure(
    window: &Window,
    text: &str,
    size: f32,
    weight: FontWeight,
    family: Option<SharedString>,
) -> Pixels {
    let mut style = window.text_style();
    style.font_weight = weight;
    if let Some(family) = family {
        style.font_family = family;
    }
    window
        .text_system()
        .layout_line(text.to_owned(), px(size), &[style.to_run(text.len())], None)
        .width
}

pub(super) fn fit<'a>(
    window: &Window,
    cx: &App,
    header: Pixels,
    values: impl Iterator<Item = &'a str>,
    size: f32,
    limit: usize,
    status: bool,
) -> Pixels {
    let mut width = header;
    let family = cx.theme().mono_font_family.clone();
    // With a fixed-pitch font only the longest single-byte line needs shaping.
    let mut longest_ascii = 0;
    for value in values {
        if width >= px(1200.) {
            break;
        }
        let display = dbgate_core::format_cell_display(Some(value), limit);
        let text = display.text;
        if !status && text.is_ascii() {
            if text.len() <= longest_ascii {
                continue;
            }
            longest_ascii = text.len();
        }
        let cell = if status {
            measure(
                window,
                &text,
                (size - 1.).max(11.),
                FontWeight::MEDIUM,
                None,
            ) + px(12.)
        } else {
            measure(
                window,
                &text,
                size,
                FontWeight::NORMAL,
                Some(family.clone()),
            )
        };
        let badge = if display.truncated && limit == 160 {
            measure(window, &display.size_label, 10., FontWeight::NORMAL, None) + px(12.)
        } else {
            px(0.)
        };
        width = width.max(cell + badge);
    }
    (width + window.rem_size() + px(2.)).clamp(px(64.), px(1200.))
}
