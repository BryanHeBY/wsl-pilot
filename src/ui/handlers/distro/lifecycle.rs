// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::info;
use crate::{AppWindow, AppState, i18n};
use wsl_pilot::pilot::{client, protocol::Operation};

pub fn setup(app: &AppWindow, app_handle: slint::Weak<AppWindow>, app_state: Arc<Mutex<AppState>>) {
    let window = app_handle.clone();
    let state = app_state.clone();
    app.on_set_keepalive(move |name, enabled| {
        set_preference(window.clone(), state.clone(), name.to_string(), Operation::Keepalive(enabled));
    });
    let window = app_handle.clone();
    let state = app_state.clone();
    app.on_set_login_startup(move |name, enabled| {
        set_preference(window.clone(), state.clone(), name.to_string(), Operation::LoginStartup(enabled));
    });

    // Start
    {
        let ah_outer = app_handle.clone();
        let as_outer = app_state.clone();
        app.on_start_distro(move |name| {
            info!("Operation: Start distribution - {}", name);
            let ah = ah_outer.clone();
            let as_ptr = as_outer.clone();
            tokio::spawn(async move {
                let manager = {
                    let app_state = as_ptr.lock().await;
                    app_state.distro_manager.clone()
                };

                // Sentinel Check: Distro busy?
                if let Some(op) = manager.get_active_op(&name).await {
                    let msg = i18n::tr("toast.distro_busy", &[name.to_string(), op.to_string()]);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = ah.upgrade() {
                            app.set_current_message(msg.into());
                            app.set_show_message_dialog(true);
                        }
                    });
                    return;
                }



                let ah_status = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_status.upgrade() {
                        app.set_task_status_text(i18n::t("operation.starting").into());
                        app.set_task_status_visible(true);
                    }
                });

                let result = manager.start_distro(&name).await;
                let ok = result.success;
                let err_detail = result.error.clone().unwrap_or_default();
                let distro_name = name.to_string();
                let ah_res = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_res.upgrade() {
                        app.set_task_status_visible(false);
                        if !ok {
                            let msg = if err_detail.is_empty() {
                                i18n::tr("toast.distro_start_failed", &[distro_name, "unknown".into()])
                            } else {
                                i18n::tr("toast.distro_start_failed", &[distro_name, err_detail])
                            };
                            app.set_current_message(msg.into());
                            app.set_show_message_dialog(true);
                        }
                    }
                });
            });
        });
    }

    // Stop
    {
        let ah_outer = app_handle.clone();
        let as_outer = app_state.clone();
        app.on_stop_distro(move |name| {
            info!("Operation: Stop distribution - {}", name);
            let ah = ah_outer.clone();
            let as_ptr = as_outer.clone();
            tokio::spawn(async move {
                let manager = {
                    let app_state = as_ptr.lock().await;
                    app_state.distro_manager.clone()
                };

                // Sentinel Check: Distro busy?
                if let Some(op) = manager.get_active_op(&name).await {
                    let msg = i18n::tr("toast.distro_busy", &[name.to_string(), op.to_string()]);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = ah.upgrade() {
                            app.set_current_message(msg.into());
                            app.set_show_message_dialog(true);
                        }
                    });
                    return;
                }



                let ah_status = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_status.upgrade() {
                        app.set_task_status_text(i18n::t("operation.stopping").into());
                        app.set_task_status_visible(true);
                    }
                });

                let result = manager.stop_distro(&name).await;
                let detail = result.error;
                let ah_res = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_res.upgrade() {
                        app.set_task_status_visible(false);
                        if let Some(detail) = detail {
                            app.set_current_message(detail.into());
                            app.set_show_message_dialog(true);
                        }
                    }
                });
            });
        });
    }

    // Restart
    {
        let ah_outer = app_handle.clone();
        let as_outer = app_state.clone();
        app.on_restart_distro(move |name| {
            info!("Operation: Restart distribution - {}", name);
            let ah = ah_outer.clone();
            let as_ptr = as_outer.clone();
            tokio::spawn(async move {
                let manager = {
                    let app_state = as_ptr.lock().await;
                    app_state.distro_manager.clone()
                };

                // Sentinel Check: Distro busy?
                if let Some(op) = manager.get_active_op(&name).await {
                    let msg = i18n::tr("toast.distro_busy", &[name.to_string(), op.to_string()]);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = ah.upgrade() {
                            app.set_current_message(msg.into());
                            app.set_show_message_dialog(true);
                        }
                    });
                    return;
                }



                let ah_status = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_status.upgrade() {
                        app.set_task_status_text(i18n::t("operation.restarting").into());
                        app.set_task_status_visible(true);
                    }
                });

                let detail = manager.restart_distro(&name).await.error;
                let ah_res = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_res.upgrade() {
                        app.set_task_status_visible(false);
                        if let Some(detail) = detail {
                            app.set_current_message(detail.into());
                            app.set_show_message_dialog(true);
                        }
                    }
                });
            });
        });
    }

    // Delete
    {
        let ah_outer = app_handle.clone();
        let as_outer = app_state.clone();
        app.on_delete_distro(move |name| {
            info!("Operation: Delete distribution - {}", name);
            let ah = ah_outer.clone();
            let as_ptr = as_outer.clone();
            
            tokio::spawn(async move {
                let _guard = crate::ui::data::BusyGuard::new();
                let (dashboard, config_manager) = {
                    let app_state = as_ptr.lock().await;
                    (app_state.distro_manager.clone(), app_state.config_manager.clone())
                };

                // Sentinel Check: Distro busy?
                if let Some(op) = dashboard.get_active_op(&name).await {
                    let msg = i18n::tr("toast.distro_busy", &[name.to_string(), op.to_string()]);
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = ah.upgrade() {
                            app.set_current_message(msg.into());
                            app.set_show_message_dialog(true);
                        }
                    });
                    return;
                }

                // Sentinel Check: System heavy op?
                if dashboard.heavy_op_lock().try_lock().is_err() {
                    let msg = i18n::t("toast.system_busy");
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = ah.upgrade() {
                            app.set_current_message(msg.into());
                            app.set_show_message_dialog(true);
                        }
                    });
                    return;
                }
                
                let ah_init = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_init.upgrade() {
                        app.set_task_status_text(i18n::t("operation.deleting").into());
                        app.set_task_status_visible(true);
                    }
                });

                dashboard.delete_distro(&config_manager, &name).await;

                // after a distro is uninstalled, unregister the OS-level shortcut first, then clean up the binding in shortcuts.toml
                crate::ui::handlers::shortcut::remove_distro_binding(&name);

                let ah_final = ah.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = ah_final.upgrade() {
                        app.set_task_status_visible(false);
                    }
                });
            });
        });
    }

    // Delete confirmation log
    app.on_delete_clicked(move |name| {
        info!("Operation: Open delete confirmation - {}", name);
    });
}

fn set_preference(
    window: slint::Weak<AppWindow>,
    state: Arc<Mutex<AppState>>,
    distro: String,
    operation: Operation,
) {
    tokio::spawn(async move {
        let result = client::request(&distro, operation).await.and_then(client::status);
        let ui = window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = ui.upgrade() {
                let message = match result {
                    Ok((_, true)) => i18n::t("distro.login_enabled_keepalive"),
                    Ok((_, false)) => return,
                    Err(error) => error.to_string(),
                };
                app.set_current_message(message.into());
                app.set_show_message_dialog(true);
            }
        });
        crate::ui::data::refresh_distros_ui(window, state).await;
    });
}
