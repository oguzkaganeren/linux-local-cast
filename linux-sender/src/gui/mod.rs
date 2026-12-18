mod state;
mod theme;
mod view;

pub use state::GuiLaunchOptions;

use crate::single_instance::{termination_requested, InstanceCommand};
use crate::tray::{TrayCommand, TrayController};
use gpui_kit::{
    px, size, App, AppContext, Bounds, Entity, QuitMode, TitlebarOptions, WindowBounds,
    WindowOptions,
};
use state::AppState;
use std::time::{Duration, Instant};
use theme::{apply_locale, configure_theme};
use view::LocalCastView;

fn open_main_window(state: Entity<AppState>, cx: &mut App) {
    if state.read(cx).window_opening {
        return;
    }
    state.update(cx, |s, _| s.window_opening = true);
    let bounds = Bounds::centered(None, size(px(1060.0), px(640.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(520.0), px(500.0))),
        titlebar: Some(TitlebarOptions {
            title: Some("LocalCast".into()),
            ..Default::default()
        }),
        app_id: Some("localcast".into()),
        ..Default::default()
    };
    let opening = gpui_kit::open_window(options, cx, {
        let state = state.clone();
        move |window, cx| {
            cx.new(|cx| {
                let view = LocalCastView::new(state.clone(), window, cx);
                view.focus_handle.focus(window, cx);
                view
            })
        }
    });

    cx.spawn(async move |cx| {
        let res = opening.await;
        cx.update(|cx| {
            state.update(cx, |s, _| s.window_opening = false);
            match res {
                Err(err) => log::error!("Failed to open LocalCast GPUI window: {}", err),
                Ok(_) => {
                    cx.activate(true);
                    state.update(cx, |s, _| s.sync_tray(true));
                }
            }
        });
    })
    .detach();
}

fn close_all_windows(cx: &mut App) {
    for handle in cx.windows() {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
}

pub fn run_gui(opts: GuiLaunchOptions) {
    let start_minimized = opts.start_minimized;
    let initial_cast_target = opts.initial_cast_target;
    let instance_guard = opts.instance_guard;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            configure_theme(cx);

            let state = cx.new(|_cx| AppState::new(initial_cast_target));
            apply_locale(state.read(cx).lang);

            let initial_window_open = !start_minimized;
            let initial_snapshot = state.read(cx).tray_snapshot(initial_window_open);
            let tray_rx = if let Some((controller, rx)) = TrayController::spawn(initial_snapshot) {
                state.update(cx, |s, _| s.tray = Some(controller));
                Some(rx)
            } else {
                None
            };

            cx.on_window_closed({
                let state = state.clone();
                move |cx, _window_id| {
                    if cx.windows().is_empty() {
                        let has_tray = state.read(cx).tray.is_some();
                        if has_tray {
                            state.update(cx, |s, _| s.sync_tray(false));
                        } else {
                            state.update(cx, |s, _| s.shutdown_and_cleanup());
                            cx.quit();
                        }
                    }
                }
            })
            .detach();

            if !start_minimized || tray_rx.is_none() {
                open_main_window(state.clone(), cx);
            }

            cx.spawn({
                let state = state.clone();
                async move |cx| {
                    let _instance_guard = instance_guard;
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(80))
                            .await;

                        if termination_requested() {
                            cx.update(|cx| {
                                state.update(cx, |s, _| {
                                    s.shutdown_and_cleanup();
                                });
                                cx.quit();
                            });
                            break;
                        }

                        let mut should_quit = false;

                        if let Some(ref guard) = _instance_guard {
                            while let Ok(icmd) = guard.rx.try_recv() {
                                cx.update(|cx| match icmd {
                                    InstanceCommand::ShowWindow => {
                                        if cx.windows().is_empty() {
                                            open_main_window(state.clone(), cx);
                                        } else {
                                            cx.activate(true);
                                            if let Some(w) = cx.windows().into_iter().next() {
                                                let _ = w.update(cx, |_, window, _| {
                                                    window.activate_window();
                                                });
                                            }
                                        }
                                    }
                                    InstanceCommand::CastTo(target) => {
                                        state.update(cx, |s, cx| {
                                            if !s.try_cast_by_query(&target) {
                                                s.trigger_tv_scan();
                                                s.pending_cli_cast = Some((target, Instant::now()));
                                            }
                                            cx.notify();
                                        });
                                    }
                                    InstanceCommand::StopCast => {
                                        state.update(cx, |s, cx| {
                                            s.stop_cast();
                                            cx.notify();
                                        });
                                    }
                                    InstanceCommand::Quit => {
                                        state.update(cx, |s, _| {
                                            s.shutdown_and_cleanup();
                                        });
                                        cx.quit();
                                        should_quit = true;
                                    }
                                });
                                if should_quit {
                                    break;
                                }
                            }
                        }

                        if should_quit {
                            break;
                        }

                        if let Some(ref rx) = tray_rx {
                            while let Ok(cmd) = rx.try_recv() {
                                cx.update(|cx| match cmd {
                                    TrayCommand::ToggleWindow => {
                                        if cx.windows().is_empty() {
                                            open_main_window(state.clone(), cx);
                                        } else {
                                            close_all_windows(cx);
                                        }
                                    }
                                    TrayCommand::ShowWindow => {
                                        if cx.windows().is_empty() {
                                            open_main_window(state.clone(), cx);
                                        } else {
                                            cx.activate(true);
                                            if let Some(w) = cx.windows().into_iter().next() {
                                                let _ = w.update(cx, |_, window, _| {
                                                    window.activate_window();
                                                });
                                            }
                                        }
                                    }
                                    TrayCommand::HideWindow => close_all_windows(cx),
                                    TrayCommand::StartCast(target) => {
                                        state.update(cx, |s, cx| {
                                            s.start_cast_to(
                                                target.ip,
                                                target.port,
                                                target.name,
                                                target.supports_av1,
                                                target.supports_hdr10,
                                                target.supports_h265,
                                                target.supports_h265_10bit,
                                                target.supports_opus,
                                            );
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::StopCast => {
                                        state.update(cx, |s, cx| {
                                            s.stop_cast();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ScanTvs => {
                                        state.update(cx, |s, cx| {
                                            s.trigger_tv_scan();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetResolution(p) => {
                                        state.update(cx, |s, cx| {
                                            s.set_resolution(p);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetFps(f) => {
                                        state.update(cx, |s, cx| {
                                            s.set_fps(f);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetBitrateMbps(m) => {
                                        state.update(cx, |s, cx| {
                                            s.set_bitrate_mbps(m);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetEncoder(e) => {
                                        state.update(cx, |s, cx| {
                                            s.set_encoder(e);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetCodec(c) => {
                                        state.update(cx, |s, cx| {
                                            s.set_codec(c);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetMode(m) => {
                                        state.update(cx, |s, cx| {
                                            s.set_mode(m);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetTransport(tr) => {
                                        state.update(cx, |s, cx| {
                                            s.set_transport(tr);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::SetAudioCodec(ac) => {
                                        state.update(cx, |s, cx| {
                                            s.set_audio_codec(ac);
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleColor10Bit => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_color_10bit();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleHdr10 => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_hdr10();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleEncrypt => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_encrypt();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleVirtualDisplay => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_virtual_display();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleRememberScreen => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_remember_screen();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleMutePcSpeakers => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_mute_pc_speakers();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleAutoReconnect => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_auto_reconnect();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleGamepad => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_gamepad();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleRemoteInput => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_remote_input();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleDiagLog => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_diag_log();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleAdaptiveBitrate => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_adaptive_bitrate();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::ToggleAudio => {
                                        state.update(cx, |s, cx| {
                                            s.toggle_audio();
                                            cx.notify();
                                        });
                                    }
                                    TrayCommand::Quit => {
                                        state.update(cx, |s, _| {
                                            s.shutdown_and_cleanup();
                                        });
                                        cx.quit();
                                        should_quit = true;
                                    }
                                });
                                if should_quit {
                                    break;
                                }
                            }
                        }

                        if should_quit {
                            break;
                        }

                        cx.update(|cx| {
                            let window_open = !cx.windows().is_empty();
                            state.update(cx, |s, cx| {
                                if let Some((target, started_at)) = s.pending_cli_cast.clone() {
                                    if s.try_cast_by_query(&target) {
                                        s.pending_cli_cast = None;
                                        cx.notify();
                                    } else if started_at.elapsed() >= Duration::from_secs(4) {
                                        log::warn!(
                                            "CLI --cast target '{}' not found within 4s",
                                            target
                                        );
                                        s.pending_cli_cast = None;
                                    }
                                }
                                if let Some(until) = s.tv_scan_until {
                                    if Instant::now() >= until {
                                        s.tv_scan_until = None;
                                    }
                                }
                                if let Some(until) = s.adb_scan_until {
                                    if Instant::now() >= until {
                                        s.adb_scan_until = None;
                                    }
                                }
                                if let Some(ref active) = s.active_stream {
                                    if let Some(new_tok) = active.take_new_restore_token() {
                                        if s.remember_screen
                                            && s.portal_restore_token.as_deref()
                                                != Some(new_tok.as_str())
                                        {
                                            s.portal_restore_token = Some(new_tok);
                                            s.save_settings();
                                        }
                                    }
                                }
                                s.flush_dirty_settings(false);
                                if let Ok(mut pending) = s.pending_audio_apps.lock() {
                                    if let Some(apps) = pending.take() {
                                        drop(pending);
                                        s.available_audio_apps = apps;
                                        cx.notify();
                                    }
                                }
                                if !s.is_streaming()
                                    && s.last_probe.elapsed() >= Duration::from_secs(2)
                                {
                                    s.discovery.send_light_probe();
                                    s.last_probe = Instant::now();
                                }
                                s.sync_tray(window_open);
                            });
                        });
                    }
                }
            })
            .detach();
        });
}
