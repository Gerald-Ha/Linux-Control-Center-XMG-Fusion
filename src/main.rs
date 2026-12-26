// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

use gpui::*;
use gpui_platform::application;
use lcc::app::LccApp;
use lcc::config;
use lcc::lifecycle::{self, InstanceError};
use lcc::model::*;
use lcc::tray::{self, TrayAction, TrayHandle, TrayLabels};
use lcc::version;
use std::cell::RefCell;
use std::rc::Rc;

fn usage() -> String {
    format!(
        "Linux Control Center for XMG (lcc) V{}\n\nNative GPUI control center with productive read-only telemetry,\nqualified hardware control through the privileged helper, and an\noptional StatusNotifierItem system tray.\n\nUSAGE:\n  lcc [OPTIONS]\n\nOPTIONS:\n  --page <overview|cooling|keyboard_rgb|battery_health|performance|profiles|settings|diagnostics>\n  --backend <productive|mock>  Select productive hardware backend or mock simulation\n  --lang <en|de>            Initial language (default en; also --en / --de)\n  --scenario <normal|unavailable|unsupported|fault|thermal|diverged>  (mock only)\n  --size <WxH>              Initial window size in logical pixels (default 1360x860)\n  --read-only               Start in read-only mode (blocks writes)\n  --writable                Start writable\n  --accept-safety           Mark the version-bound mock prototype safety notice acknowledged\n  --reset-safety            Clear acknowledgement and show first-start dialog\n  --show-safety             Show the safety dialog on start (even if accepted)\n  --force-titlebar          Force the native custom titlebar even when compositor reports server decorations\n  --help, -h                Show this help\n  --version, -V             Show version\n\nENV:\n  XDG_CONFIG_HOME / XDG_DATA_HOME (config and exports; default ~/.config/lcc, ~/.local/share/lcc)\n  LCC_HELPER_PATH          Override helper path for offline tests only\n",
        version()
    )
}

fn window_options(win_w: f32, win_h: f32) -> WindowOptions {
    let _ = (win_w, win_h);
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Linux Control Center".into()),
            ..Default::default()
        }),
        app_id: Some(tray::APP_ID.into()),
        focus: true,
        show: true,
        is_resizable: true,
        window_min_size: Some(size(px(1100.), px(680.))),
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{}", usage());
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("lcc V{} (productive + optional system tray)", version());
        return;
    }
    let mut initial_page = Page::Overview;
    let mut win_w = 1360.0f32;
    let mut win_h = 860.0f32;
    let mut force_safety = false;
    let mut force_titlebar = false;
    let mut autostart = false;
    let mut filtered: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let take_next = |i: &mut usize| -> Option<String> {
            if *i + 1 < args.len() {
                *i += 1;
                Some(args[*i].clone())
            } else {
                None
            }
        };
        if a == "--page" {
            if let Some(v) = take_next(&mut i) {
                if let Some(p) = Page::from_key(&v) {
                    initial_page = p;
                } else {
                    eprintln!("warning: unknown page '{v}', using overview");
                }
            }
        } else if let Some(v) = a.strip_prefix("--page=") {
            if let Some(p) = Page::from_key(v) {
                initial_page = p;
            } else {
                eprintln!("warning: unknown page '{v}'");
            }
        } else if a == "--size" {
            if let Some(v) = take_next(&mut i) {
                if let Some((w, h)) = parse_size(&v) {
                    win_w = w;
                    win_h = h;
                } else {
                    eprintln!("warning: invalid --size '{v}', expected WxH");
                }
            }
        } else if let Some(v) = a.strip_prefix("--size=") {
            if let Some((w, h)) = parse_size(v) {
                win_w = w;
                win_h = h;
            }
        } else if a == "--show-safety" {
            force_safety = true;
        } else if a == "--force-titlebar" {
            force_titlebar = true;
        } else if a == "--autostart" {
            autostart = true;
        } else if a == "--en" {
            filtered.push("--lang=en".into());
        } else if a == "--de" {
            filtered.push("--lang=de".into());
        } else {
            filtered.push(a.to_string());
        }
        i += 1;
    }
    let mut cfg = config::load_config();
    let warnings = config::cli_overrides(&mut cfg, &filtered);
    for w in warnings {
        eprintln!("warning: {w}");
    }
    let app_cfg = config::sanitize_config(cfg);
    // One GUI instance per user/session. A second manual launch exits unless
    // the first instance exits; package upgrades stop the old instance
    // gracefully before unpacking the new binary.
    let _instance_guard = match lifecycle::acquire_single_instance() {
        Ok(guard) => guard,
        Err(InstanceError::AlreadyRunning) => {
            if !autostart && let Err(e) = lifecycle::request_activation() {
                eprintln!(
                    "lcc: Linux Control Center is already running for this user session; could not activate its window: {e}"
                );
            }
            return;
        }
        Err(InstanceError::Io(e)) => {
            eprintln!("lcc: could not create single-instance lock: {e}");
            return;
        }
    };
    let (_activation_server, activation_rx) = match lifecycle::start_activation_listener() {
        Ok((server, rx)) => (Some(server), Some(rx)),
        Err(e) => {
            eprintln!("lcc: single-instance activation listener unavailable: {e}");
            (None, None)
        }
    };
    lifecycle::install_signal_handlers();
    // Configure the application identity and explicit quit handling. Last
    // window closure is decided by the close-to-tray preference, never by the
    // platform default, so a hidden-to-tray app cannot become an inaccessible
    // background process when no tray exists.
    application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            cx.set_app_identity(tray::APP_ID, "Linux Control Center for XMG");
            let language = app_cfg.language;
            let show_tray = app_cfg.show_tray_icon;
            let start_in_tray = autostart && show_tray;
            let (tray, tray_actions) = tray::start(TrayLabels::loading(language), show_tray);
            let tray_controller = tray.clone();
            let initial_cfg = app_cfg.clone();
            let app_holder: Rc<RefCell<Option<Entity<LccApp>>>> = Rc::new(RefCell::new(None));
            if let Some(rx) = activation_rx {
                let opener = tray_controller.clone();
                cx.spawn(async move |_cx| {
                    while rx.recv().await.is_ok() {
                        opener.request_open();
                    }
                })
                .detach();
            }
            if start_in_tray {
                // Headless central entity: no platform window is mapped, so
                // nothing can flash before tray availability is confirmed.
                let tray_for_headless = tray.clone();
                let entity = cx.new(|cx| {
                    LccApp::new_headless(
                        cx,
                        initial_cfg.clone(),
                        initial_page,
                        force_safety,
                        force_titlebar,
                        Some(tray_for_headless),
                    )
                });
                *app_holder.borrow_mut() = Some(entity);
            } else {
                let bounds = Bounds::centered(None, size(px(win_w), px(win_h)), cx);
                let mut options = window_options(win_w, win_h);
                options.window_bounds = Some(WindowBounds::Windowed(bounds));
                let tray_for_window = tray.clone();
                let app_holder_for_window = app_holder.clone();
                cx.open_window(options, move |window, cx| {
                    let entity = cx.new(|cx| {
                        LccApp::new(
                            window,
                            cx,
                            initial_cfg.clone(),
                            initial_page,
                            force_safety,
                            force_titlebar,
                            Some(tray_for_window),
                        )
                    });
                    *app_holder_for_window.borrow_mut() = Some(entity.clone());
                    entity
                })
                .detach_and_log_err(cx);
                cx.activate(true);
            }

            cx.spawn(async move |cx| {
                while let Ok(action) = tray_actions.recv().await {
                    if action == TrayAction::Quit {
                        cx.update(|cx| {
                            if let Some(entity) = app_holder.borrow().clone() {
                                entity.update(cx, |app, _| app.shutdown_for_quit());
                            }
                        });
                        tray_controller.shutdown();
                        cx.update(|cx| cx.quit());
                        return;
                    }
                    if action == TrayAction::TrayReady {
                        // Headless tray-mode autostart stays windowless.
                        continue;
                    }
                    if action == TrayAction::TrayUnavailable {
                        // Only needed as fallback when no window exists yet.
                        let existing = cx.update(|cx| cx.windows().into_iter().next());
                        if existing.is_some() {
                            continue;
                        }
                    }
                    if action == TrayAction::PowerError {
                        let _ = cx.update(|cx| {
                            app_holder
                                .borrow()
                                .clone()
                                .map(|entity| {
                                    entity.update(cx, |app, cx| app.handle_tray_power_error(cx))
                                })
                                .unwrap_or(false)
                        });
                        continue;
                    }
                    let page = match action {
                        TrayAction::ShowFan => Some(Page::Cooling),
                        TrayAction::ShowBattery => Some(Page::BatteryHealth),
                        TrayAction::Open
                        | TrayAction::ToggleFanBoost
                        | TrayAction::Quit
                        | TrayAction::TrayReady
                        | TrayAction::TrayUnavailable
                        | TrayAction::PowerError => None,
                    };
                    let existing = cx.update(|cx| cx.windows().into_iter().next());
                    if let Some(any) = existing {
                        cx.update(|cx| {
                            if let Some(handle) = any.downcast::<LccApp>() {
                                let _ = handle.update(cx, |app, window, cx| {
                                    if let Some(page) = page {
                                        app.navigate_to_page(page, window, cx);
                                    }
                                    if action == TrayAction::ToggleFanBoost {
                                        app.handle_tray_fan_boost(cx);
                                    }
                                    window.activate_window();
                                });
                            }
                            cx.activate(true);
                        });
                    } else {
                        // While the window is closed to the tray the existing
                        // app entity/central poller stays alive. Handle Fan Boost
                        // without a window when no consent dialog is needed.
                        if action == TrayAction::ToggleFanBoost {
                            let handled = cx.update(|cx| {
                                let entity = app_holder.borrow().clone();
                                entity
                                    .map(|entity| {
                                        entity.update(cx, |app, cx| {
                                            app.try_handle_tray_fan_boost_hidden(cx)
                                        })
                                    })
                                    .unwrap_or(false)
                            });
                            if handled {
                                continue;
                            }
                        }
                        // Reuse the hidden background entity/windowless LCC app so
                        // its active Music row stream and state survive reopening
                        // from tray/activation; never drop/recreate it here.
                        let existing_entity = app_holder.borrow().clone();
                        let cfg = config::sanitize_config(config::load_config());
                        let bounds =
                            cx.update(|cx| Bounds::centered(None, size(px(win_w), px(win_h)), cx));
                        let mut options = window_options(win_w, win_h);
                        options.window_bounds = Some(WindowBounds::Windowed(bounds));
                        options.focus = true;
                        let tray_for_window: TrayHandle = tray_controller.clone();
                        let force_titlebar_copy = force_titlebar;
                        let holder_for_window = app_holder.clone();
                        let task = cx.open_window(options, move |window, cx| {
                            let entity = if let Some(entity) = existing_entity {
                                entity.update(cx, |app, cx| {
                                    app.attach_window_close_handler(window, cx);
                                });
                                entity
                            } else {
                                let cfg = cfg.clone();
                                cx.new(|cx| {
                                    LccApp::new(
                                        window,
                                        cx,
                                        cfg,
                                        page.unwrap_or(Page::Overview),
                                        false,
                                        force_titlebar_copy,
                                        Some(tray_for_window),
                                    )
                                })
                            };
                            *holder_for_window.borrow_mut() = Some(entity.clone());
                            entity
                        });
                        match task.await {
                            Ok(handle) => {
                                let _ = handle.update(cx, |app, window, cx| {
                                    if let Some(page) = page {
                                        app.navigate_to_page(page, window, cx);
                                    }
                                    if action == TrayAction::ToggleFanBoost {
                                        app.handle_tray_fan_boost(cx);
                                    }
                                    window.activate_window();
                                });
                                cx.update(|cx| cx.activate(true));
                            }
                            Err(e) => {
                                eprintln!("lcc: could not reopen main window: {e}");
                            }
                        }
                    }
                }
            })
            .detach();
        });
}

fn parse_size(v: &str) -> Option<(f32, f32)> {
    let (w, h) = v.split_once('x').or_else(|| v.split_once('X'))?;
    let w: f32 = w.parse().ok()?;
    let h: f32 = h.parse().ok()?;
    if (800.0..=5000.0).contains(&w) && (600.0..=4000.0).contains(&h) {
        Some((w, h))
    } else {
        None
    }
}
