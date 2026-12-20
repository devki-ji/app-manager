#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod config;
mod system;
mod updater;

use api::{ApiError, LoginRequest, LoginResponse, RegisterRequest, UpdatePayload};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, SharedString, Weak};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::thread;

slint::include_modules!();

#[derive(Debug, Clone)]
struct PendingUpdate {
    history_id: String,
    version: String,
    payload: UpdatePayload,
}

#[derive(Default)]
struct AppSession {
    email: String,
    licence_key: String,
    device_name: String,
    pending_update: Option<PendingUpdate>,
}

fn lock_session(session: &Arc<Mutex<AppSession>>) -> std::sync::MutexGuard<'_, AppSession> {
    session.lock().unwrap_or_else(|e| e.into_inner())
}

fn main() -> ExitCode {
    let _ = slint::BackendSelector::new()
        .backend_name("winit".into())
        .select();

    let ui = match AppWindow::new() {
        Ok(window) => window,
        Err(err) => {
            eprintln!("Failed to initialize RustTube Manager window: {err}");
            return ExitCode::FAILURE;
        }
    };

    let state = config::load_state();
    let dot_cfg = config::load_dot_config();
    let dark_theme = state.dark_theme.unwrap_or(true);
    let installed_ver = config::read_installed_version();
    let device_name = system::get_device_name();

    // Prefer validated values from `.config`; fall back to state/keyring (pending registration).
    let saved_email = dot_cfg.email.clone().or(state.email).unwrap_or_default();
    let saved_key = dot_cfg
        .license_key
        .clone()
        .or_else(config::load_license_key)
        .unwrap_or_default();

    ui.set_dark_theme(dark_theme);
    ui.set_installed_version(SharedString::from(config::display_version(&installed_ver)));
    ui.set_email_input(SharedString::from(&saved_email));
    ui.set_license_key_input(SharedString::from(&saved_key));

    let session = Arc::new(Mutex::new(AppSession {
        email: saved_email.clone(),
        licence_key: saved_key.clone(),
        device_name,
        pending_update: None,
    }));

    wire_window_controls(&ui);
    wire_theme_toggle(&ui);
    wire_server_callbacks(&ui, &session);
    wire_auth_callbacks(&ui, &session);
    wire_dashboard_callbacks(&ui, &session);

    // Step (i): Check whether OS-standard `.config` exists with a valid MAIN_WORKER URL.
    match config::read_main_worker() {
        Ok(worker_url) => {
            ui.set_needs_server_setup(false);
            ui.set_server_url_input(SharedString::from(&worker_url));
            ui.set_server_host(SharedString::from(config::extract_server_host(&worker_url)));

            // Step (ii) pending registration OR Step (iii) validated `.config`:
            // Whenever email + license_key exist, validate online and auto-check latest release on success.
            if !saved_email.trim().is_empty() && !saved_key.trim().is_empty() {
                run_login_task(
                    ui.as_weak(),
                    Arc::clone(&session),
                    saved_email,
                    saved_key,
                    true,
                );
            }
        }
        Err(_) => {
            // Step (ii): `.config` missing or MAIN_WORKER unset — ask for Remote Server URL first.
            let prefill = dot_cfg.main_worker.unwrap_or_default();
            ui.set_server_url_input(SharedString::from(prefill));
            ui.set_server_host(SharedString::default());
            ui.set_needs_server_setup(true);
        }
    }

    if let Err(err) = ui.run() {
        eprintln!("Application error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn wire_window_controls(ui: &AppWindow) {
    // Lock window to fixed non-resizable size at the OS level
    ui.window().with_winit_window(|winit_window| {
        winit_window.set_resizable(false);
    });

    // Drag window from custom title bar
    {
        let weak = ui.as_weak();
        ui.on_start_drag(move || {
            if let Some(window) = weak.upgrade() {
                window.window().with_winit_window(|winit_window| {
                    let _ = winit_window.drag_window();
                });
            }
        });
    }

    // Minimize
    {
        let weak = ui.as_weak();
        ui.on_minimize_window(move || {
            if let Some(window) = weak.upgrade() {
                window.window().set_minimized(true);
            }
        });
    }

    // Close
    {
        let weak = ui.as_weak();
        ui.on_close_window(move || {
            if let Some(window) = weak.upgrade() {
                let _ = window.hide();
            }
        });
    }
}

fn wire_theme_toggle(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_toggle_theme(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let next_dark = !window.get_dark_theme();
        window.set_dark_theme(next_dark);

        let mut state = config::load_state();
        state.dark_theme = Some(next_dark);
        let _ = config::save_state(&state);
    });
}

fn wire_server_callbacks(ui: &AppWindow, session: &Arc<Mutex<AppSession>>) {
    // Save Remote Server URL into OS-standard `.config`
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_save_server_url(move |raw_url| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            match config::save_main_worker(raw_url.as_str()) {
                Ok(normalized) => {
                    window.set_server_error(SharedString::default());
                    window.set_server_url_input(SharedString::from(&normalized));
                    window.set_server_host(SharedString::from(config::extract_server_host(
                        &normalized,
                    )));
                    window.set_needs_server_setup(false);

                    // If user already had saved email + license key, check status immediately.
                    let (email, key) = {
                        let s = lock_session(&session);
                        (s.email.clone(), s.licence_key.clone())
                    };
                    if !email.trim().is_empty() && !key.trim().is_empty() {
                        run_login_task(weak.clone(), Arc::clone(&session), email, key, true);
                    }
                }
                Err(msg) => {
                    window.set_server_error(SharedString::from(msg));
                }
            }
        });
    }

    // Open Server Setup view from Auth top bar
    {
        let weak = ui.as_weak();
        ui.on_edit_server_url(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            if let Ok(current) = config::read_main_worker() {
                window.set_server_url_input(SharedString::from(current));
            }
            window.set_server_error(SharedString::default());
            window.set_needs_server_setup(true);
        });
    }

    // Cancel editing Server URL (only shown when a server URL is already saved)
    {
        let weak = ui.as_weak();
        ui.on_cancel_server_setup(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.set_server_error(SharedString::default());
            window.set_needs_server_setup(false);
        });
    }
}

fn wire_auth_callbacks(ui: &AppWindow, session: &Arc<Mutex<AppSession>>) {
    // Clear previous auth strip when switching tabs
    {
        let weak = ui.as_weak();
        ui.on_switch_auth_mode(move |_is_register| {
            if let Some(window) = weak.upgrade() {
                window.set_auth_notice_kind(SharedString::default());
                window.set_auth_notice_title(SharedString::default());
                window.set_auth_notice_message(SharedString::default());
            }
        });
    }

    // Live format license key input:
    // - When visible: uppercase 4-character groups separated by '-' (max 20 alphanumeric chars).
    // - When hidden: raw alphanumeric text capped at 20 chars.
    // Non-alphanumeric / whitespace characters are preserved so submit-time validation flags them clearly.
    {
        let weak = ui.as_weak();
        ui.on_license_key_edited(move |raw| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let raw_str = raw.as_str();
            let revealed = window.get_key_revealed();
            let formatted = format_license_key_if_clean(raw_str, revealed);
            if formatted != raw_str {
                window.set_license_key_input(SharedString::from(formatted));
            }
        });
    }

    // Re-format license key immediately when toggling visibility (eye button)
    {
        let weak = ui.as_weak();
        ui.on_license_key_reveal_toggled(move |revealed| {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let current = window.get_license_key_input();
            let formatted = format_license_key_if_clean(current.as_str(), revealed);
            if formatted != current.as_str() {
                window.set_license_key_input(SharedString::from(formatted));
            }
        });
    }

    // Sign In
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_sign_in(move |email, key| {
            let email = match validate_email(email.as_str()) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };
            let key = match validate_license_key(key.as_str()) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };
            run_login_task(weak.clone(), Arc::clone(&session), email, key, false);
        });
    }

    // Check Status (from pending strip)
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_check_status(move |email, key| {
            let (fallback_email, fallback_key) = {
                let s = lock_session(&session);
                (s.email.clone(), s.licence_key.clone())
            };
            let raw_email = if email.is_empty() {
                fallback_email
            } else {
                email.to_string()
            };
            let raw_key = if key.is_empty() {
                fallback_key
            } else {
                key.to_string()
            };

            let email = match validate_email(&raw_email) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };
            let key = match validate_license_key(&raw_key) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };
            run_login_task(weak.clone(), Arc::clone(&session), email, key, false);
        });
    }

    // Register (does NOT persist validated fields to `.config` until admin approves & login succeeds)
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_register(move |name, email, key| {
            let name = match validate_name(name.as_str()) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };
            let email = match validate_email(email.as_str()) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };
            let key = match validate_license_key(key.as_str()) {
                Ok(v) => v,
                Err(msg) => {
                    set_auth_notice(&weak, "error", "", msg);
                    return;
                }
            };

            if let Some(window) = weak.upgrade() {
                window.set_is_busy(true);
                window.set_auth_notice_kind(SharedString::default());
            }

            let device_name = lock_session(&session).device_name.clone();
            let weak_bg = weak.clone();
            let session_bg = Arc::clone(&session);

            thread::spawn(move || {
                // Always read device_id in realtime
                let device_id = system::get_device_id();
                let current_version = config::read_installed_version();
                let req = RegisterRequest {
                    name: &name,
                    email: &email,
                    licence_key: &key,
                    device_id: &device_id,
                    device_name: &device_name,
                    platform: system::PLATFORM,
                    current_version: &current_version,
                };

                let result = api::register(&req);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = weak_bg.upgrade() else {
                        return;
                    };
                    window.set_is_busy(false);

                    match result {
                        Ok(resp) => {
                            {
                                let mut s = lock_session(&session_bg);
                                s.email = email.clone();
                                s.licence_key = key.clone();
                            }
                            let _ = config::save_license_key(&key);
                            let mut state = config::load_state();
                            state.email = Some(email);
                            state.status =
                                Some(resp.status.unwrap_or_else(|| "pending".to_string()));
                            let _ = config::save_state(&state);

                            let msg = resp.message.unwrap_or_else(|| {
                                "Request submitted. Status will update once approved.".to_string()
                            });
                            window.set_auth_notice_kind(SharedString::from("pending"));
                            window.set_auth_notice_title(SharedString::from("Pending verification"));
                            window.set_auth_notice_message(SharedString::from(msg));
                        }
                        Err(ApiError::Pending(msg)) => {
                            {
                                let mut s = lock_session(&session_bg);
                                s.email = email.clone();
                                s.licence_key = key.clone();
                            }
                            let _ = config::save_license_key(&key);
                            let mut state = config::load_state();
                            state.email = Some(email);
                            state.status = Some("pending".to_string());
                            let _ = config::save_state(&state);

                            window.set_auth_notice_kind(SharedString::from("pending"));
                            window.set_auth_notice_title(SharedString::from("Pending verification"));
                            window.set_auth_notice_message(SharedString::from(msg));
                        }
                        Err(ApiError::AlreadyActive(msg)) => {
                            window.set_auth_notice_kind(SharedString::from("info"));
                            window.set_auth_notice_title(SharedString::default());
                            window.set_auth_notice_message(SharedString::from(msg));
                        }
                        Err(err) => {
                            window.set_auth_notice_kind(SharedString::from("error"));
                            window.set_auth_notice_title(SharedString::default());
                            window.set_auth_notice_message(SharedString::from(err.display_message()));
                        }
                    }
                });
            });
        });
    }
}

fn wire_dashboard_callbacks(ui: &AppWindow, session: &Arc<Mutex<AppSession>>) {
    // Sign Out (clears local session & validated `.config` fields; keeps MAIN_WORKER and version)
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_sign_out(move || {
            let _ = config::clear_validated_from_dot_config();
            let _ = config::delete_license_key();
            let mut state = config::load_state();
            state.email = None;
            state.status = None;
            let _ = config::save_state(&state);

            {
                let mut s = lock_session(&session);
                s.email.clear();
                s.licence_key.clear();
                s.pending_update = None;
            }

            if let Some(window) = weak.upgrade() {
                reset_to_auth_view(&window, "", false);
            }
        });
    }

    // Refresh Status
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_refresh_status(move || {
            let (email, key, device_name) = {
                let s = lock_session(&session);
                (s.email.clone(), s.licence_key.clone(), s.device_name.clone())
            };
            if email.is_empty() || key.is_empty() {
                return;
            }

            if let Some(window) = weak.upgrade() {
                window.set_is_busy(true);
                window.set_dashboard_notice(SharedString::default());
            }

            let weak_bg = weak.clone();

            thread::spawn(move || {
                let device_id = system::get_device_id();
                let current_version = config::read_installed_version();
                let req = LoginRequest {
                    email: &email,
                    device_id: &device_id,
                    device_name: &device_name,
                    platform: system::PLATFORM,
                    current_version: &current_version,
                };
                let result = api::login(&key, &req);
                if result.is_ok() {
                    retry_pending_completion(&key, &device_id, &current_version);
                }

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = weak_bg.upgrade() else {
                        return;
                    };
                    window.set_is_busy(false);
                    window.set_installed_version(SharedString::from(config::display_version(
                        &current_version,
                    )));

                    match result {
                        Ok(resp) => {
                            persist_validated_session(&email, &key, &current_version, &resp);
                            apply_login_response(&window, &email, &resp);
                            window.set_dashboard_notice(SharedString::default());
                            window.set_dashboard_notice_error(false);
                        }
                        Err(ApiError::Offline(msg)) => {
                            window.set_dashboard_notice(SharedString::from(msg));
                            window.set_dashboard_notice_error(true);
                        }
                        Err(ApiError::Pending(msg)) => {
                            let _ = config::clear_validated_from_dot_config();
                            window.set_is_authenticated(false);
                            window.set_auth_notice_kind(SharedString::from("pending"));
                            window.set_auth_notice_title(SharedString::from("Pending admin approval"));
                            window.set_auth_notice_message(SharedString::from(msg));
                        }
                        Err(err) => {
                            window.set_dashboard_notice(SharedString::from(err.display_message()));
                            window.set_dashboard_notice_error(true);
                        }
                    }
                });
            });
        });
    }

    // Deactivate PC
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_deactivate(move || {
            let key = lock_session(&session).licence_key.clone();
            if key.is_empty() {
                return;
            }

            if let Some(window) = weak.upgrade() {
                window.set_is_busy(true);
                window.set_dashboard_notice(SharedString::default());
            }

            let weak_bg = weak.clone();
            let session_bg = Arc::clone(&session);

            thread::spawn(move || {
                let device_id = system::get_device_id();
                let result = api::deactivate(&key, &device_id);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = weak_bg.upgrade() else {
                        return;
                    };
                    window.set_is_busy(false);

                    match result {
                        Ok(()) => {
                            let _ = config::clear_validated_from_dot_config();
                            let _ = config::delete_license_key();
                            let mut state = config::load_state();
                            state.email = None;
                            state.status = None;
                            state.pending_history_id = None;
                            let _ = config::save_state(&state);

                            {
                                let mut s = lock_session(&session_bg);
                                s.email.clear();
                                s.licence_key.clear();
                                s.pending_update = None;
                            }
                            reset_to_auth_view(&window, "This PC has been deactivated.", false);
                        }
                        Err(err) => {
                            window.set_dashboard_notice(SharedString::from(err.display_message()));
                            window.set_dashboard_notice_error(true);
                        }
                    }
                });
            });
        });
    }

    // Check for Updates
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_check_updates(move || {
            run_update_check_task(weak.clone(), Arc::clone(&session));
        });
    }

    // Install Update
    {
        let weak = ui.as_weak();
        let session = Arc::clone(session);
        ui.on_install_update(move || {
            let (pending, key) = {
                let s = lock_session(&session);
                (s.pending_update.clone(), s.licence_key.clone())
            };

            let Some(pending) = pending else {
                return;
            };

            if let Some(window) = weak.upgrade() {
                window.set_is_updating(true);
                window.set_update_progress(0.0);
                window.set_update_error(SharedString::default());
                window.set_update_state_text(SharedString::from("Preparing update..."));
            }

            let weak_bg = weak.clone();
            let session_bg = Arc::clone(&session);

            thread::spawn(move || {
                let device_id = system::get_device_id();
                let progress_weak = weak_bg.clone();
                let result = updater::download_and_install(
                    &pending.payload,
                    &pending.version,
                    &pending.history_id,
                    &key,
                    &device_id,
                    move |progress, stage| {
                        let stage_owned = stage.to_string();
                        let w = progress_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(window) = w.upgrade() {
                                window.set_update_progress(progress);
                                window.set_update_state_text(SharedString::from(stage_owned));
                            }
                        });
                    },
                );

                let installed_after = config::read_installed_version();

                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = weak_bg.upgrade() else {
                        return;
                    };
                    window.set_is_updating(false);
                    window.set_installed_version(SharedString::from(config::display_version(
                        &installed_after,
                    )));

                    match result {
                        Ok(reported) => {
                            lock_session(&session_bg).pending_update = None;
                            window.set_update_available(false);
                            window.set_update_up_to_date(true);
                            window.set_update_notes(SharedString::default());
                            window.set_update_progress(1.0);
                            window.set_update_state_text(SharedString::from("Up to date"));
                            window.set_update_error(SharedString::default());

                            if !reported {
                                window.set_dashboard_notice(SharedString::from(
                                    "Installed. Confirmation will sync when online.",
                                ));
                                window.set_dashboard_notice_error(false);
                            } else {
                                window.set_dashboard_notice(SharedString::default());
                            }
                        }
                        Err(msg) => {
                            window.set_update_progress(0.0);
                            window.set_update_error(SharedString::from(msg));
                            window.set_update_state_text(SharedString::from(format!(
                                "v{} available",
                                pending.version
                            )));
                        }
                    }
                });
            });
        });
    }
}

/// Validates email + license key in the background. On success, stores validated metadata in
/// `.config`, opens the Dashboard, and automatically checks the latest release for this OS/platform.
fn run_login_task(
    weak: Weak<AppWindow>,
    session: Arc<Mutex<AppSession>>,
    email: String,
    key: String,
    is_auto_launch: bool,
) {
    if let Some(window) = weak.upgrade() {
        window.set_is_busy(true);
        window.set_auth_notice_kind(SharedString::default());
        window.set_auth_notice_title(SharedString::default());
        window.set_auth_notice_message(SharedString::default());
    }

    let device_name = lock_session(&session).device_name.clone();

    thread::spawn(move || {
        // Always read device_id in realtime
        let device_id = system::get_device_id();
        let current_version = config::read_installed_version();
        let req = LoginRequest {
            email: &email,
            device_id: &device_id,
            device_name: &device_name,
            platform: system::PLATFORM,
            current_version: &current_version,
        };

        let result = api::login(&key, &req);
        if result.is_ok() {
            retry_pending_completion(&key, &device_id, &current_version);
        }

        let session_for_update = Arc::clone(&session);
        let weak_for_update = weak.clone();

        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.set_is_busy(false);
            window.set_installed_version(SharedString::from(config::display_version(
                &current_version,
            )));

            match result {
                Ok(resp) => {
                    {
                        let mut s = lock_session(&session);
                        s.email = email.clone();
                        s.licence_key = key.clone();
                    }
                    persist_validated_session(&email, &key, &current_version, &resp);

                    apply_login_response(&window, &email, &resp);
                    window.set_is_authenticated(true);
                    window.set_dashboard_notice(SharedString::default());

                    // Immediately fetch latest release for this OS/platform after validation succeeds
                    run_update_check_task(weak_for_update, session_for_update);
                }
                Err(ApiError::Pending(msg)) => {
                    {
                        let mut s = lock_session(&session);
                        s.email = email.clone();
                        s.licence_key = key.clone();
                    }
                    let _ = config::save_license_key(&key);
                    let mut state = config::load_state();
                    state.email = Some(email);
                    state.status = Some("pending".to_string());
                    let _ = config::save_state(&state);

                    window.set_is_authenticated(false);
                    window.set_auth_notice_kind(SharedString::from("pending"));
                    window.set_auth_notice_title(SharedString::from("Pending admin approval"));
                    window.set_auth_notice_message(SharedString::from(msg));
                }
                Err(ApiError::Offline(msg)) => {
                    window.set_is_authenticated(false);
                    window.set_auth_notice_kind(SharedString::from(if is_auto_launch {
                        "info"
                    } else {
                        "error"
                    }));
                    window.set_auth_notice_title(SharedString::default());
                    window.set_auth_notice_message(SharedString::from(msg));
                }
                Err(err) => {
                    window.set_is_authenticated(false);
                    window.set_auth_notice_kind(SharedString::from("error"));
                    window.set_auth_notice_title(SharedString::default());
                    window.set_auth_notice_message(SharedString::from(err.display_message()));
                }
            }
        });
    });
}

fn run_update_check_task(weak: Weak<AppWindow>, session: Arc<Mutex<AppSession>>) {
    let key = lock_session(&session).licence_key.clone();
    if key.is_empty() {
        return;
    }

    if let Some(window) = weak.upgrade() {
        window.set_is_busy(true);
        window.set_update_error(SharedString::default());
        window.set_update_state_text(SharedString::from("Checking..."));
        window.set_update_up_to_date(false);
    }

    thread::spawn(move || {
        // Always compute device_id and OS/platform in realtime
        let device_id = system::get_device_id();
        let current_version = config::read_installed_version();
        let os_info = system::get_os_info();
        let result = api::check_updates(
            &key,
            system::PLATFORM,
            &current_version,
            &device_id,
            &os_info,
        );

        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            window.set_is_busy(false);
            window.set_installed_version(SharedString::from(config::display_version(
                &current_version,
            )));

            match result {
                Ok(resp) => {
                    if !resp.update_available {
                        lock_session(&session).pending_update = None;
                        window.set_update_available(false);
                        window.set_update_up_to_date(true);
                        window.set_update_notes(SharedString::default());
                        window.set_update_state_text(SharedString::from("Up to date"));
                        return;
                    }

                    let Some(payload) = resp.data else {
                        window.set_update_available(false);
                        window.set_update_error(SharedString::from(
                            "Update metadata is incomplete.",
                        ));
                        window.set_update_state_text(SharedString::from("Check failed"));
                        return;
                    };

                    let version = resp
                        .version
                        .unwrap_or_default()
                        .trim()
                        .trim_start_matches('v')
                        .to_string();
                    if version.is_empty() {
                        window.set_update_available(false);
                        window.set_update_error(SharedString::from(
                            "Update version metadata is missing.",
                        ));
                        return;
                    }

                    let history_id = resp.history_id.unwrap_or_default();
                    let notes = resp.notes.unwrap_or_default().trim().to_string();

                    lock_session(&session).pending_update = Some(PendingUpdate {
                        history_id,
                        version: version.clone(),
                        payload,
                    });

                    window.set_update_available(true);
                    window.set_update_up_to_date(false);
                    window.set_update_notes(SharedString::from(notes));
                    window.set_update_state_text(SharedString::from(format!(
                        "v{version} available"
                    )));
                }
                Err(err) => {
                    window.set_update_available(false);
                    window.set_update_up_to_date(false);
                    window.set_update_state_text(SharedString::from("Check failed"));
                    window.set_update_error(SharedString::from(err.display_message()));
                }
            }
        });
    });
}

fn persist_validated_session(email: &str, key: &str, version: &str, resp: &LoginResponse) {
    let profile = config::ValidatedProfile {
        version,
        license_key: key,
        username: resp.name.as_deref(),
        email,
        status: resp.status.as_deref(),
        expires_at: resp.expires_at.as_deref(),
        uid: resp.uid.as_deref(),
        verified_at: resp.verified_at.as_deref(),
        active_devices: resp.active_devices,
        max_devices: resp.max_devices,
    };
    let _ = config::save_validated_to_dot_config(&profile);
    let _ = config::save_license_key(key);

    let mut state = config::load_state();
    state.email = Some(email.to_string());
    state.status = Some(resp.status.clone().unwrap_or_else(|| "active".to_string()));
    let _ = config::save_state(&state);
}

fn retry_pending_completion(licence_key: &str, device_id: &str, installed_version: &str) {
    let state = config::load_state();
    let Some(history_id) = state.pending_history_id.as_deref() else {
        return;
    };
    if history_id.trim().is_empty() {
        return;
    }
    if api::complete_update(
        licence_key,
        history_id,
        device_id,
        system::PLATFORM,
        installed_version,
    )
    .is_ok()
    {
        let mut updated = config::load_state();
        updated.pending_history_id = None;
        let _ = config::save_state(&updated);
    }
}

fn apply_login_response(window: &AppWindow, email: &str, resp: &LoginResponse) {
    let (label, tone) = format_status(resp.status.as_deref().unwrap_or("active"));
    window.set_status_label(SharedString::from(label));
    window.set_status_tone(SharedString::from(tone));
    window.set_user_email(SharedString::from(email));

    let active = resp.active_devices.unwrap_or(1);
    let max = resp.max_devices.unwrap_or(1);
    let device_word = if max == 1 { "device" } else { "devices" };
    window.set_device_usage(SharedString::from(format!("{active} / {max} {device_word}")));
    window.set_expiry_label(SharedString::from(format_expiry(resp.expires_at.as_deref())));
}

fn reset_to_auth_view(window: &AppWindow, info_message: &str, is_error: bool) {
    window.set_is_authenticated(false);
    window.set_is_register_mode(false);
    window.set_license_key_input(SharedString::default());
    window.set_email_input(SharedString::default());
    window.set_name_input(SharedString::default());
    window.set_key_revealed(false);
    window.set_update_available(false);
    window.set_update_up_to_date(false);
    window.set_update_notes(SharedString::default());
    window.set_update_progress(0.0);
    window.set_update_error(SharedString::default());
    window.set_update_state_text(SharedString::from("Check to verify latest version"));
    window.set_dashboard_notice(SharedString::default());

    if info_message.is_empty() {
        window.set_auth_notice_kind(SharedString::default());
        window.set_auth_notice_title(SharedString::default());
        window.set_auth_notice_message(SharedString::default());
    } else {
        window.set_auth_notice_kind(SharedString::from(if is_error { "error" } else { "info" }));
        window.set_auth_notice_title(SharedString::default());
        window.set_auth_notice_message(SharedString::from(info_message));
    }
}

fn set_auth_notice(weak: &Weak<AppWindow>, kind: &str, title: &str, message: &str) {
    if let Some(window) = weak.upgrade() {
        window.set_auth_notice_kind(SharedString::from(kind));
        window.set_auth_notice_title(SharedString::from(title));
        window.set_auth_notice_message(SharedString::from(message));
    }
}

fn format_status(raw: &str) -> (&'static str, &'static str) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => ("Active", "active"),
        "pending" => ("Pending", "pending"),
        "expired" => ("Expired", "expired"),
        _ => ("Inactive", "inactive"),
    }
}

fn format_expiry(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Lifetime".to_string();
    };
    if s.eq_ignore_ascii_case("lifetime") {
        return "Lifetime".to_string();
    }

    // Parse ISO-8601 date prefix YYYY-MM-DD into "Mon D, YYYY"
    if s.len() >= 10 {
        let date_part = &s[..10];
        let mut parts = date_part.split('-');
        if let (Some(y), Some(m), Some(d)) = (parts.next(), parts.next(), parts.next()) {
            if let (Ok(year), Ok(month), Ok(day)) =
                (y.parse::<u32>(), m.parse::<u32>(), d.parse::<u32>())
            {
                let month_name = match month {
                    1 => Some("Jan"),
                    2 => Some("Feb"),
                    3 => Some("Mar"),
                    4 => Some("Apr"),
                    5 => Some("May"),
                    6 => Some("Jun"),
                    7 => Some("Jul"),
                    8 => Some("Aug"),
                    9 => Some("Sep"),
                    10 => Some("Oct"),
                    11 => Some("Nov"),
                    12 => Some("Dec"),
                    _ => None,
                };
                if let Some(mn) = month_name {
                    return format!("{mn} {day}, {year}");
                }
            }
        }
    }

    s.to_string()
}

const LICENSE_KEY_LEN: usize = 20;

/// Formats alphanumeric license key input up to 20 characters:
/// - `revealed == true`: uppercase 4-character groups separated by `-` (`XXXX-XXXX-XXXX-XXXX-XXXX`).
/// - `revealed == false`: uppercase unhyphenated text (max 20 characters).
/// If the input contains spaces or disallowed special characters, returns it unchanged so
/// submit-time validation surfaces a clear error message to the user.
fn format_license_key_if_clean(raw: &str, revealed: bool) -> String {
    if raw.chars().any(|c| c != '-' && !c.is_ascii_alphanumeric()) {
        return raw.to_string();
    }

    let clean: String = raw
        .chars()
        .filter(|&c| c != '-')
        .map(|c| c.to_ascii_uppercase())
        .take(LICENSE_KEY_LEN)
        .collect();

    if !revealed {
        return clean;
    }

    let mut out = String::with_capacity(LICENSE_KEY_LEN + 4);
    for (idx, ch) in clean.chars().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            out.push('-');
        }
        out.push(ch);
    }
    out
}

fn validate_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter your name.");
    }
    let char_count = trimmed.chars().count();
    if !(2..=64).contains(&char_count) {
        return Err("Name must be between 2 and 64 characters.");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '.'))
    {
        return Err("Name contains invalid characters.");
    }
    Ok(trimmed.to_string())
}

fn validate_email(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("Enter your email address.");
    }
    if raw.chars().any(char::is_whitespace) {
        return Err("Email cannot contain spaces.");
    }
    if raw.len() > 254 || raw.chars().any(char::is_control) {
        return Err("Enter a valid email address.");
    }

    let mut parts = raw.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("Enter a valid email address.");
    };

    if local.is_empty() || local.len() > 64 || domain.is_empty() || domain.len() > 253 {
        return Err("Enter a valid email address.");
    }
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return Err("Enter a valid email address.");
    }
    if !local
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("Email contains invalid characters.");
    }

    if domain.starts_with('.')
        || domain.ends_with('.')
        || domain.starts_with('-')
        || domain.ends_with('-')
        || domain.contains("..")
    {
        return Err("Enter a valid email address.");
    }

    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return Err("Enter a valid email address.");
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err("Email contains invalid characters.");
        }
    }
    if let Some(tld) = labels.last() {
        if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err("Enter a valid email address.");
        }
    }

    Ok(raw.to_ascii_lowercase())
}

fn validate_license_key(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("Enter your license key.");
    }
    if raw.chars().any(char::is_whitespace) {
        return Err("License key cannot contain spaces.");
    }

    if raw.contains('-') {
        let groups: Vec<&str> = raw.split('-').collect();
        if groups.len() != 5 || groups.iter().any(|g| g.len() != 4) {
            if raw.chars().any(|c| c != '-' && !c.is_ascii_alphanumeric()) {
                return Err("License key must use letters and numbers only.");
            }
            return Err("License key must be exactly 20 characters.");
        }
    }

    let clean: String = raw.chars().filter(|&c| c != '-').collect();
    if !clean.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("License key must use letters and numbers only.");
    }
    if clean.len() != LICENSE_KEY_LEN {
        return Err("License key must be exactly 20 characters.");
    }

    Ok(clean.to_ascii_uppercase())
}

