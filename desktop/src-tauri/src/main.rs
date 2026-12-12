#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod config;
mod credentials;
mod data_root;
mod error;
mod log_writer;
mod runtime;
mod secrets;
mod self_test;
mod tray;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, RunEvent, WindowEvent};

use crate::config::ConfigurationStore;
use crate::runtime::RuntimeManager;

fn main() {
    if std::env::args().skip(1).any(|arg| arg == "--self-test") {
        match self_test::run_self_test() {
            Ok(()) => {
                println!("SkyBackcraft self-test: PASS");
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("SkyBackcraft self-test: FAIL: {err}");
                std::process::exit(1);
            }
        }
    }

    let store = match ConfigurationStore::new(None) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("SkyBackcraft: failed to initialize configuration store: {err}");
            std::process::exit(1);
        }
    };

    let runtime = Arc::new(RuntimeManager::new(store));
    let shutdown_complete = Arc::new(AtomicBool::new(false));
    let shutdown_in_progress = Arc::new(AtomicBool::new(false));
    let exiting = Arc::new(AtomicBool::new(false));

    let runtime_for_setup = Arc::clone(&runtime);
    let shutdown_for_setup = Arc::clone(&shutdown_complete);
    let exiting_for_setup = Arc::clone(&exiting);

    let app = tauri::Builder::default()
        .manage(Arc::clone(&runtime))
        .invoke_handler(tauri::generate_handler![
            commands::get_desktop_bootstrap,
            commands::get_runtime_status,
            commands::manage_upbit_credentials,
            commands::manage_data_root,
            commands::update_runtime_config,
            commands::control_runtime,
            commands::copy_oauth_owner_code,
            commands::read_runtime_logs,
        ])
        .setup(move |app| {
            let tray_controller = tray::setup_tray(
                app.handle(),
                Arc::clone(&runtime_for_setup),
                Arc::clone(&shutdown_for_setup),
            )?;

            let app_handle = app.handle().clone();
            runtime_for_setup.set_status_listener(Arc::new(move |status| {
                if exiting_for_setup.load(Ordering::SeqCst) {
                    return;
                }
                let tray = tray_controller.clone();
                let status_for_tray = status.clone();
                let _ = app_handle.run_on_main_thread(move || {
                    tray.apply_status(&status_for_tray);
                });
                let _ = app_handle.emit("runtime-status-changed", &status);
            }));

            let skip_autostart =
                std::env::var("SKY_BACKCRAFT_NO_AUTOSTART").is_ok_and(|value| value.trim() == "1");
            if !skip_autostart {
                let rt = Arc::clone(&runtime_for_setup);
                std::thread::spawn(move || {
                    let _ = rt.start();
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|err| {
            eprintln!("SkyBackcraft: failed to build Tauri application: {err}");
            std::process::exit(1);
        });

    let runtime_for_exit = Arc::clone(&runtime);
    let shutdown_complete_for_exit = Arc::clone(&shutdown_complete);
    let shutdown_in_progress_for_exit = Arc::clone(&shutdown_in_progress);
    let exiting_for_exit = Arc::clone(&exiting);

    app.run(move |app_handle, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            if !shutdown_complete_for_exit.load(Ordering::SeqCst) {
                api.prevent_exit();
                if !shutdown_in_progress_for_exit.swap(true, Ordering::SeqCst) {
                    let rt = Arc::clone(&runtime_for_exit);
                    let flag = Arc::clone(&shutdown_complete_for_exit);
                    let handle = app_handle.clone();
                    std::thread::spawn(move || {
                        rt.shutdown();
                        flag.store(true, Ordering::SeqCst);
                        handle.exit(0);
                    });
                }
            }
        }
        RunEvent::Exit => {
            exiting_for_exit.store(true, Ordering::SeqCst);
            if !shutdown_complete_for_exit.load(Ordering::SeqCst) {
                runtime_for_exit.shutdown();
                shutdown_complete_for_exit.store(true, Ordering::SeqCst);
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => {
            tray::show_main_window(app_handle);
        }
        _ => {}
    });
}
