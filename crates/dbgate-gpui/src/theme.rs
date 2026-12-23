use gpui::{App, Hsla, Window, px, rgb};
use gpui_component::{ActiveTheme, Theme, ThemeMode};

/// DbGate.rs semantic accent and domain palette synchronized with Dark / Light themes.
///
/// Colors are tuned directly against the DbGate.rs screenshots (`assets/screenshot-*.png`)
/// for crisp macOS native density while preserving clear engine, environment, dirty-edit,
/// and Redis data-type affordances.
#[derive(Clone, Copy, Debug)]
pub struct DbGatePalette {
    pub is_dark: bool,
    pub canvas: Hsla,
    pub panel: Hsla,
    pub toolbar: Hsla,
    pub field: Hsla,
    pub control: Hsla,
    pub control_hover: Hsla,
    pub line: Hsla,
    pub control_line: Hsla,
    pub line_subtle: Hsla,
    pub text: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub brand_suffix: Hsla,
    pub accent_blue: Hsla,
    pub accent_blue_bg: Hsla,
    pub pg_color: Hsla,
    pub pg_badge_bg: Hsla,
    pub pg_view_color: Hsla,
    pub pg_view_bg: Hsla,
    pub redis_color: Hsla,
    pub redis_badge_bg: Hsla,
    pub prod_fg: Hsla,
    pub prod_bg: Hsla,
    pub ssh_fg: Hsla,
    pub ssh_bg: Hsla,
    pub dirty_fg: Hsla,
    pub dirty_bg: Hsla,
    pub dirty_border: Hsla,
    pub deleted_bg: Hsla,
    pub inserted_bg: Hsla,
    pub selected_cell_bg: Hsla,
    pub selected_cell_border: Hsla,
    pub null_fg: Hsla,
    pub pk_fg: Hsla,
    pub fk_fg: Hsla,
    pub success_fg: Hsla,
    pub success_bg: Hsla,
    pub str_fg: Hsla,
    pub str_bg: Hsla,
    pub hash_fg: Hsla,
    pub hash_bg: Hsla,
    pub list_fg: Hsla,
    pub list_bg: Hsla,
    pub set_fg: Hsla,
    pub set_bg: Hsla,
    pub zset_fg: Hsla,
    pub zset_bg: Hsla,
}

impl DbGatePalette {
    pub fn for_cx(cx: &App) -> Self {
        if cx.theme().is_dark() {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn dark() -> Self {
        // Exact color tokens from existing DbGate.rs WorkbenchShell.svelte / ConnectionTree.svelte
        Self {
            is_dark: true,
            canvas: rgb(0x14181d).into(),
            panel: rgb(0x191e25).into(),
            toolbar: rgb(0x1c222a).into(),
            field: rgb(0x11151a).into(),
            control: rgb(0x252d37).into(),
            control_hover: rgb(0x2d3744).into(),
            line: rgb(0x2c343f).into(),
            control_line: rgb(0x384350).into(),
            line_subtle: rgb(0x262e38).into(),
            text: rgb(0xe7edf4).into(),
            text_secondary: rgb(0xc5d0dc).into(),
            text_muted: rgb(0xa3afbe).into(),
            brand_suffix: rgb(0xff8647).into(),
            accent_blue: rgb(0x69b4ff).into(),
            accent_blue_bg: rgb(0x1e3148).into(),
            pg_color: rgb(0x74baff).into(),
            pg_badge_bg: rgb(0x22354a).into(),
            pg_view_color: rgb(0xc8a2ff).into(),
            pg_view_bg: rgb(0x36294a).into(),
            redis_color: rgb(0xff9d70).into(),
            redis_badge_bg: rgb(0x3b211c).into(),
            prod_fg: rgb(0xff9999).into(),
            prod_bg: rgb(0x3a1f24).into(),
            ssh_fg: rgb(0xa9c7ff).into(),
            ssh_bg: rgb(0x1f2b48).into(),
            dirty_fg: rgb(0xffcc73).into(),
            dirty_bg: rgb(0x332a17).into(),
            dirty_border: rgb(0xcc9039).into(),
            deleted_bg: rgb(0x381d22).into(),
            inserted_bg: rgb(0x1a3026).into(),
            selected_cell_bg: rgb(0x263547).into(),
            selected_cell_border: rgb(0x69b4ff).into(),
            null_fg: rgb(0x7c8a99).into(),
            pk_fg: rgb(0xf5c35b).into(),
            fk_fg: rgb(0x82c2ff).into(),
            success_fg: rgb(0x45c486).into(),
            success_bg: rgb(0x193429).into(),
            str_fg: rgb(0x7ee3bd).into(),
            str_bg: rgb(0x1b3629).into(),
            hash_fg: rgb(0x82c2ff).into(),
            hash_bg: rgb(0x21344d).into(),
            list_fg: rgb(0xc8a2ff).into(),
            list_bg: rgb(0x382a4c).into(),
            set_fg: rgb(0xf3c47d).into(),
            set_bg: rgb(0x3d2c1b).into(),
            zset_fg: rgb(0xff9ec7).into(),
            zset_bg: rgb(0x3f2232).into(),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            canvas: rgb(0xf5f7fa).into(),
            panel: rgb(0xffffff).into(),
            toolbar: rgb(0xf1f4f8).into(),
            field: rgb(0xffffff).into(),
            control: rgb(0xedf1f6).into(),
            control_hover: rgb(0xe1e8f0).into(),
            line: rgb(0xd4dde7).into(),
            control_line: rgb(0xc2cedb).into(),
            line_subtle: rgb(0xe5ebf2).into(),
            text: rgb(0x16202c).into(),
            text_secondary: rgb(0x3d4d5e).into(),
            text_muted: rgb(0x687788).into(),
            brand_suffix: rgb(0xd95f24).into(),
            accent_blue: rgb(0x1672d6).into(),
            accent_blue_bg: rgb(0xdbeeff).into(),
            pg_color: rgb(0x1b6ec2).into(),
            pg_badge_bg: rgb(0xdcebff).into(),
            pg_view_color: rgb(0x7242c4).into(),
            pg_view_bg: rgb(0xeee5ff).into(),
            redis_color: rgb(0xc9422c).into(),
            redis_badge_bg: rgb(0xfde6e2).into(),
            prod_fg: rgb(0xb82433).into(),
            prod_bg: rgb(0xfde4e7).into(),
            ssh_fg: rgb(0x2750a8).into(),
            ssh_bg: rgb(0xe2ecff).into(),
            dirty_fg: rgb(0x9a5b00).into(),
            dirty_bg: rgb(0xfff4d6).into(),
            dirty_border: rgb(0xd68a19).into(),
            deleted_bg: rgb(0xfde4e7).into(),
            inserted_bg: rgb(0xe2f7ec).into(),
            selected_cell_bg: rgb(0xdbedff).into(),
            selected_cell_border: rgb(0x1c7be0).into(),
            null_fg: rgb(0x8a97a6).into(),
            pk_fg: rgb(0xa86c00).into(),
            fk_fg: rgb(0x1672d6).into(),
            success_fg: rgb(0x137a4c).into(),
            success_bg: rgb(0xdef7eb).into(),
            str_fg: rgb(0x157347).into(),
            str_bg: rgb(0xdff5e9).into(),
            hash_fg: rgb(0x1a63b8).into(),
            hash_bg: rgb(0xdfedff).into(),
            list_fg: rgb(0x6f39ba).into(),
            list_bg: rgb(0xefe6ff).into(),
            set_fg: rgb(0x9a5d00).into(),
            set_bg: rgb(0xfff1d6).into(),
            zset_fg: rgb(0xb83529).into(),
            zset_bg: rgb(0xfde5e3).into(),
        }
    }

    pub fn redis_type_colors(&self, key_type: &str) -> (Hsla, Hsla) {
        match key_type.to_ascii_lowercase().as_str() {
            "string" => (self.str_fg, self.str_bg),
            "hash" => (self.hash_fg, self.hash_bg),
            "list" => (self.list_fg, self.list_bg),
            "set" => (self.set_fg, self.set_bg),
            "zset" => (self.zset_fg, self.zset_bg),
            _ => (self.text_secondary, self.control),
        }
    }
}

/// Base rem size for `gpui-component` Tailwind spacing & typography tokens (`text_xs = 11.25px`,
/// `text_sm = 13.125px`, `Button::small` / `Input::small` = `22.5px` height & `13.125px` text).
/// Kept stable across `A- / A+` data-font adjustments so toolbar chrome never shrinks out of proportion.
pub const DEFAULT_UI_REM_SIZE_PX: f32 = 15.0;

/// Default data-grid / editor monospace font size (`13px`, matching `--data-font-size` in the web UI).
pub const DEFAULT_DATA_FONT_SIZE_PX: f32 = 13.0;

/// Applies DbGate.rs colors onto `gpui_component::Theme` so built-in components
/// (`Table`, `Input`, `Button`, `Resizable`, `Scrollbars`) match the DbGate.rs aesthetic.
pub fn apply_dbgate_theme(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    apply_dbgate_theme_with_font_size(mode, DEFAULT_DATA_FONT_SIZE_PX, window, cx);
}

pub fn apply_dbgate_theme_with_font_size(
    mode: ThemeMode,
    data_font_size_px: f32,
    mut window: Option<&mut Window>,
    cx: &mut App,
) {
    Theme::change(mode, window.as_deref_mut(), cx);
    let palette = if mode.is_dark() {
        DbGatePalette::dark()
    } else {
        DbGatePalette::light()
    };

    Theme::update(cx, |theme| {
        theme.font_size = px(DEFAULT_UI_REM_SIZE_PX);
        theme.mono_font_size = px(data_font_size_px.clamp(10.0, 22.0));
        theme.radius = px(5.);
        theme.radius_lg = px(8.);

        let c = &mut theme.colors;
        c.background = palette.canvas;
        c.foreground = palette.text;
        c.border = palette.line;
        c.input = palette.control_line;
        c.muted = palette.control;
        c.muted_foreground = palette.text_muted;
        c.accent = palette.control_hover;
        c.accent_foreground = palette.text;
        c.popover = palette.panel;
        c.popover_foreground = palette.text;
        c.primary = palette.accent_blue;
        c.primary_hover = if palette.is_dark {
            rgb(0x7cc0ff).into()
        } else {
            rgb(0x1f7fe8).into()
        };
        c.primary_active = if palette.is_dark {
            rgb(0x52a0f2).into()
        } else {
            rgb(0x125fb5).into()
        };
        c.primary_foreground = if palette.is_dark {
            rgb(0x0b1929).into()
        } else {
            rgb(0xffffff).into()
        };
        c.secondary = palette.control;
        c.secondary_hover = palette.control_hover;
        c.secondary_active = palette.line;
        c.secondary_foreground = palette.text;
        c.button = palette.control;
        c.button_hover = palette.control_hover;
        c.button_active = palette.line;
        c.button_foreground = palette.text;
        c.button_primary = c.primary;
        c.button_primary_hover = c.primary_hover;
        c.button_primary_active = c.primary_active;
        c.button_primary_foreground = c.primary_foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;
        c.button_secondary_foreground = c.secondary_foreground;
        c.sidebar = palette.canvas;
        c.sidebar_foreground = palette.text;
        c.sidebar_border = palette.line;
        c.sidebar_accent = palette.control;
        c.sidebar_accent_foreground = palette.text;
        c.sidebar_primary = c.primary;
        c.sidebar_primary_foreground = c.primary_foreground;
        c.title_bar = palette.field;
        c.title_bar_border = palette.line;
        c.status_bar = palette.panel;
        c.status_bar_border = palette.line;
        c.link = palette.accent_blue;
        c.link_hover = c.primary_hover;
        c.link_active = c.primary_active;
        c.tab_bar = palette.canvas;
        c.tab = palette.canvas;
        c.tab_active = palette.control;
        c.tab_foreground = palette.text_secondary;
        c.tab_active_foreground = palette.text;
        c.table = palette.canvas;
        c.table_even = if palette.is_dark {
            rgb(0x161b22).into()
        } else {
            rgb(0xf9fafc).into()
        };
        c.table_head = palette.panel;
        c.table_head_foreground = palette.text;
        c.table_hover = if palette.is_dark {
            rgb(0x1c2530).into()
        } else {
            rgb(0xedf4fc).into()
        };
        c.table_active = palette
            .accent_blue
            .opacity(if palette.is_dark { 0.14 } else { 0.12 });
        c.table_active_border = palette.selected_cell_border;
        c.table_row_border = palette.line_subtle;
        c.list = palette.panel;
        c.list_even = palette.panel;
        c.list_hover = palette.control;
        c.list_active = palette
            .accent_blue
            .opacity(if palette.is_dark { 0.18 } else { 0.14 });
        c.list_active_border = palette.accent_blue;
        c.ring = palette.accent_blue;
        c.caret = palette.accent_blue;
        c.selection = palette
            .accent_blue
            .opacity(if palette.is_dark { 0.28 } else { 0.24 });
        c.scrollbar = palette.canvas;
        c.scrollbar_thumb = if palette.is_dark {
            rgb(0x394656).into()
        } else {
            rgb(0xb8c4d2).into()
        };
        c.scrollbar_thumb_hover = if palette.is_dark {
            rgb(0x4d5f75).into()
        } else {
            rgb(0x95a5b8).into()
        };

        let hl = std::sync::Arc::make_mut(&mut theme.highlight_theme);
        hl.style.editor_background = Some(palette.canvas);
        hl.style.editor_active_line = Some(palette.panel);
        hl.style.editor_line_number = Some(palette.text_muted);
        hl.style.editor_active_line_number = Some(palette.text);
    });

    if let Some(window) = window {
        window.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn apply_dbgate_theme_syncs_component_button_and_semantic_tokens(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);

            apply_dbgate_theme(ThemeMode::Dark, None, cx);
            let dark = DbGatePalette::dark();
            let theme = cx.theme();
            assert_eq!(theme.font_size, px(DEFAULT_UI_REM_SIZE_PX));
            assert_eq!(theme.mono_font_size, px(DEFAULT_DATA_FONT_SIZE_PX));
            assert_eq!(theme.colors.button_primary, dark.accent_blue);
            assert_eq!(theme.tokens.button_primary.color, dark.accent_blue);
            assert_eq!(theme.colors.button_primary_foreground, rgb(0x0b1929).into());
            assert_eq!(theme.colors.button_primary_hover, rgb(0x7cc0ff).into());
            assert_eq!(theme.colors.button_primary_active, rgb(0x52a0f2).into());
            assert_eq!(theme.colors.button, dark.control);
            assert_eq!(theme.colors.button_foreground, dark.text);
            assert_eq!(theme.colors.button_secondary, dark.control);
            assert_eq!(theme.colors.sidebar_primary, dark.accent_blue);
            assert_eq!(theme.colors.status_bar, dark.panel);
            assert_eq!(theme.colors.link, dark.accent_blue);
            // DataTable paints `table_active` as an absolute overlay on top of cell content;
            // opaque overlays hide selected cell text completely.
            assert!(
                theme.colors.table_active.a > 0.0 && theme.colors.table_active.a < 0.35,
                "table_active overlay must stay translucent in dark mode, got alpha={}",
                theme.colors.table_active.a
            );
            assert!(
                theme.tokens.table_active.color.a > 0.0 && theme.tokens.table_active.color.a < 0.35
            );
            assert!(theme.colors.list_active.a > 0.0 && theme.colors.list_active.a < 0.35);
            assert!(theme.colors.selection.a > 0.0 && theme.colors.selection.a < 0.5);

            apply_dbgate_theme_with_font_size(ThemeMode::Light, 16.0, None, cx);
            let light = DbGatePalette::light();
            let theme = cx.theme();
            assert_eq!(theme.font_size, px(DEFAULT_UI_REM_SIZE_PX));
            assert_eq!(theme.mono_font_size, px(16.0));
            assert_eq!(theme.colors.button_primary, light.accent_blue);
            assert_eq!(theme.tokens.button_primary.color, light.accent_blue);
            assert_eq!(theme.colors.button_primary_foreground, rgb(0xffffff).into());
            assert_eq!(theme.colors.button_primary_hover, rgb(0x1f7fe8).into());
            assert_eq!(theme.colors.button_primary_active, rgb(0x125fb5).into());
            assert_eq!(theme.colors.button, light.control);
            assert_eq!(theme.colors.button_foreground, light.text);
            assert_eq!(theme.colors.sidebar_primary, light.accent_blue);
            assert!(
                theme.colors.table_active.a > 0.0 && theme.colors.table_active.a < 0.35,
                "table_active overlay must stay translucent in light mode, got alpha={}",
                theme.colors.table_active.a
            );
            assert!(theme.colors.list_active.a > 0.0 && theme.colors.list_active.a < 0.35);
            assert!(theme.colors.selection.a > 0.0 && theme.colors.selection.a < 0.5);
        });
    }
}
