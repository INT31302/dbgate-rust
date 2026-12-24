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

#[cfg(test)]
mod tests {
    use super::fit;
    use gpui::{Context, IntoElement, Render, Window, div, px};

    struct DummyView;
    impl Render for DummyView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn fit_measures_longest_ascii_and_multibyte_cells_within_clamped_bounds(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let (_, vcx) = cx.add_window_view(|_, _| DummyView);

        vcx.update(|window, cx| {
            let min_width = fit(window, cx, px(10.), ["a"].into_iter(), 13.0, 160, false);
            assert_eq!(min_width, px(64.));

            let short_ascii = fit(window, cx, px(10.), ["abcdefghij"].into_iter(), 13.0, 160, false);
            let with_shorter_after = fit(
                window,
                cx,
                px(10.),
                ["abcdefghij", "abc", "x"].into_iter(),
                13.0,
                160,
                false,
            );
            assert_eq!(with_shorter_after, short_ascii);

            let wider_korean = fit(
                window,
                cx,
                px(10.),
                ["abcdefghij", "한글데이터테스트문자열입니다"].into_iter(),
                13.0,
                160,
                false,
            );
            assert!(wider_korean > short_ascii);

            let long_val = "x".repeat(400);
            let truncated_with_badge = fit(
                window,
                cx,
                px(10.),
                [long_val.as_str()].into_iter(),
                13.0,
                160,
                false,
            );
            let truncated_without_badge = fit(
                window,
                cx,
                px(10.),
                [long_val.as_str()].into_iter(),
                13.0,
                161,
                false,
            );
            assert!(truncated_with_badge <= px(1200.));
            assert!(truncated_without_badge <= px(1200.));

            let huge = "W".repeat(500);
            let clamped = fit(
                window,
                cx,
                px(10.),
                [huge.as_str()].into_iter(),
                13.0,
                500,
                false,
            );
            assert_eq!(clamped, px(1200.));
        });
    }
}
