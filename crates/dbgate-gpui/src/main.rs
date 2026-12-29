use dbgate_gpui::backend::DbGateBackend;
use dbgate_gpui::backend::live::CoreBackend;
use dbgate_gpui::backend::mock::MockBackend;
use dbgate_gpui::tokio_bridge::TokioBridge;
use dbgate_gpui::ui::{DemoScene, WorkbenchApp};
use gpui::*;
use gpui_component::{Root, TitleBar};
use gpui_kit_assets::Assets;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LaunchConfig {
    use_mock: bool,
    demo_scene: DemoScene,
}

impl LaunchConfig {
    fn from_args_and_env<I, S>(args: I, mock_env: Option<&str>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let collected: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
        let has_mock_flag = collected.iter().any(|a| a == "--mock");
        let has_mock_env = mock_env.is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        });
        Self {
            use_mock: has_mock_flag || has_mock_env,
            demo_scene: DemoScene::from_args_iter(collected.iter().map(String::as_str)),
        }
    }

    fn detect() -> Self {
        let env_val = std::env::var("DBGATE_GPUI_MOCK").ok();
        Self::from_args_and_env(std::env::args().skip(1), env_val.as_deref())
    }
}

#[cfg(target_os = "macos")]
mod instance;

fn show_window(cx: &mut App) {
    cx.activate(true);
    if let Some(window) = cx.windows().first() {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

#[cfg(target_os = "macos")]
fn close_to_hide(window:&Window,cx:&App,hide:impl Fn(&mut App)+'static){
    window.on_window_should_close(cx, move |_, cx| {
        hide(cx);
        false
    });
}

fn main() {
    dbgate_core::init_crypto_provider();
    let launch = LaunchConfig::detect();
    #[cfg(target_os = "macos")]
    let instance = if launch.use_mock {
        None
    } else if let Some(dir) = dbgate_core::default_app_data_dir() {
        match instance::Instance::acquire(&dir) {
            Ok(Some(owner)) => Some(owner),
            Ok(None) => return,
            Err(err) => {
                eprintln!("single-instance IPC unavailable, continuing standalone: {err}");
                None
            }
        }
    } else {
        None
    };
    let app = gpui_platform::application().with_assets(Assets);

    app.on_reopen(show_window);
    app.run(move |cx| {
        #[cfg(target_os = "macos")]
        if let Some(owner) = instance {
            cx.spawn(async move |cx| owner.listen(cx).await).detach();
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        gpui_component::init(cx);
        TokioBridge::init(cx);
        cx.activate(true);

        let backend: Arc<dyn DbGateBackend> = if launch.use_mock {
            Arc::new(MockBackend::new())
        } else {
            Arc::new(CoreBackend::new_default())
        };
        let window_bounds = WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1440.), px(900.)),
            cx,
        ));
        let options = WindowOptions {
            window_bounds: Some(window_bounds),
            window_min_size: Some(size(px(960.), px(620.))),
            ..TitleBar::window_options()
        };

        let demo_scene = launch.demo_scene;
        cx.spawn(async move |cx| {
            cx.open_window(options, move |window, cx| {
                let workbench = cx.new(|cx| WorkbenchApp::new(backend, demo_scene, window, cx));
                #[cfg(target_os = "macos")]
                close_to_hide(window,cx,|cx|cx.hide());
                cx.new(|cx| Root::new(workbench, window, cx))
            })
            .await?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::LaunchConfig;
    use dbgate_gpui::backend::mock::MockBackend;
    use dbgate_gpui::ui::workbench::{DemoScene, WorkbenchApp};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn launch_config_defaults_to_live_and_opts_in_to_mock() {
        let default_cfg = LaunchConfig::from_args_and_env::<_, &str>([], None);
        assert!(!default_cfg.use_mock);
        assert_eq!(default_cfg.demo_scene, DemoScene::DefaultData);

        let flag_cfg = LaunchConfig::from_args_and_env(["--mock", "--demo-scene=sql"], None);
        assert!(flag_cfg.use_mock);
        assert_eq!(flag_cfg.demo_scene, DemoScene::SqlEditor);

        let env_cfg = LaunchConfig::from_args_and_env::<_, &str>([], Some("1"));
        assert!(env_cfg.use_mock);

        let env_true = LaunchConfig::from_args_and_env::<_, &str>([], Some("true"));
        assert!(env_true.use_mock);

        let env_zero = LaunchConfig::from_args_and_env::<_, &str>([], Some("0"));
        assert!(!env_zero.use_mock);
    }

    #[gpui::test]
    fn native_shortcuts_follow_the_active_tab_and_protect_edits(cx: &mut gpui::TestAppContext) {
        use dbgate_gpui::tokio_bridge::TokioBridge;
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_component::init(cx);
            TokioBridge::init(cx);
        });
        let (wb, vcx) = cx.add_window_view(|window, cx| {
            #[cfg(target_os = "macos")]
            super::close_to_hide(window, cx, |_| {});
            WorkbenchApp::new(
                Arc::new(MockBackend::new()),
                DemoScene::DefaultData,
                window,
                cx,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(8);
        while vcx.update(|_, cx| {
            wb.read(cx)
                .first_pg_grid()
                .is_none_or(|v| v.read(cx).is_loading())
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let (grid, id) = vcx.update(|_, cx| {
            let ids = wb.read(cx).open_tab_ids();
            let sql = ids.iter().find(|id| id.starts_with("pg-sql-")).unwrap();
            let data = ids.iter().find(|id| id.starts_with("pg-data-")).unwrap();
            wb.update(cx, |app, cx| {
                app.select_tab(sql, cx);
                app.select_tab(data, cx);
            });
            (wb.read(cx).first_pg_grid().unwrap(), data.clone())
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("cmd-backspace");
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
        #[cfg(target_os = "macos")]
        assert!(!vcx.simulate_close());
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 1);
        vcx.simulate_keystrokes("cmd-q");
        assert!(!vcx.update(|_, cx| wb.read(cx).is_quit_confirm_open()));
        vcx.simulate_keystrokes("cmd-q");
        assert!(vcx.update(|_, cx| wb.read(cx).is_quit_confirm_open()));
        vcx.simulate_keystrokes("escape");
        vcx.simulate_keystrokes("cmd-w");
        assert!(
            vcx.update(|_, cx| wb.read(cx).pending_guard_action().is_some()
                && wb.read(cx).open_tab_ids().contains(&id))
        );
        vcx.simulate_keystrokes("escape");
        vcx.simulate_keystrokes("cmd-backspace");
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        vcx.simulate_keystrokes("ctrl-tab");
        assert!(vcx.update(|_, cx| {
            wb.read(cx)
                .active_tab_id()
                .is_some_and(|t| t.starts_with("pg-sql-"))
        }));
        vcx.update(|window, cx| {
            wb.update(cx, |app, cx| app.select_tab(&id, cx));
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 6, window, cx);
                g.set_inline_edit_text("{", window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("cmd-enter");
        assert!(vcx.update(|_, cx| grid.read(cx).has_uncommitted_inline_edit(cx)));
        vcx.simulate_keystrokes("escape");
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 8, window, cx);
            })
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 7, window, cx);
                g.set_inline_edit_text("shortcut save", window, cx);
            })
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("cmd-enter");
        let deadline = Instant::now() + Duration::from_secs(5);
        while vcx.update(|_, cx| {
            grid.read(cx).has_dirty_changes(cx)
                || grid.read(cx).is_loading()
                || grid.read(cx).is_applying()
        }) && Instant::now() < deadline
        {
            vcx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(vcx.update(|_, cx| grid.read(cx).dirty_count(cx)), 0);
        assert_eq!(
            vcx.update(|_, cx| grid
                .read(cx)
                .build_effective_export_table_data(cx)
                .unwrap()
                .rows[0]
                .cells[7]
                .clone()),
            Some("shortcut save".into())
        );
        vcx.update(|window, cx| {
            grid.update(cx, |g, cx| {
                g.begin_edit_cell(0, 2, window, cx);
                g.commit_inline_edit(window, cx);
            })
        });
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| grid.read(cx).table_selection_config(cx).2),
            Some((0, 3))
        );
        vcx.simulate_keystrokes("cmd-down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| wb.read(cx).pg_grids().len()), 2);
        let related_grid = vcx.update(|_, cx| wb.read(cx).pg_grids()[1].clone());
        assert_eq!(
            vcx.update(|_, cx| related_grid.read(cx).where_text(cx)),
            "id = 1042",
            "⌘↓ FK jump must pre-populate the destination SQL WHERE bar with typed SQL"
        );
        let related = vcx.update(|_, cx| wb.read(cx).active_tab_id().unwrap().to_owned());
        assert_ne!(related, id);
        vcx.simulate_keystrokes("ctrl-tab");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(id.as_str())));
        vcx.simulate_keystrokes("ctrl-tab");
        vcx.run_until_parked();
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(related.as_str())));
        let ctrl = gpui::Modifiers { control: true, ..Default::default() };
        vcx.simulate_modifiers_change(ctrl);
        vcx.simulate_keystrokes("ctrl-tab ctrl-tab escape");
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(related.as_str())));
        vcx.simulate_keystrokes("ctrl-tab");
        vcx.simulate_modifiers_change(gpui::Modifiers::default());
        vcx.simulate_keystrokes("escape");
        assert!(vcx.update(|_, cx| wb.read(cx).active_tab_id() == Some(id.as_str())));
    }
}
