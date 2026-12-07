use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::error::HostError;
use crate::runtime::{
    RuntimeManager, RuntimeStatusDto, copy_to_clipboard, open_directory_in_finder,
};

const TRAY_ID: &str = "sky-backcraft-tray";
const MENU_STATUS: &str = "tray_status";
const MENU_OPEN: &str = "tray_open";
const MENU_START: &str = "tray_start";
const MENU_RESTART: &str = "tray_restart";
const MENU_STOP: &str = "tray_stop";
const MENU_COPY_CODE: &str = "tray_copy_code";
const MENU_OPEN_LOGS: &str = "tray_open_logs";
const MENU_QUIT: &str = "tray_quit";

const TRAY_ICON_PNG: &[u8] = include_bytes!("../icons/tray-icon.png");

struct TrayItems {
    status: MenuItem<Wry>,
    start: MenuItem<Wry>,
    restart: MenuItem<Wry>,
    stop: MenuItem<Wry>,
    copy_code: MenuItem<Wry>,
}

#[derive(Clone)]
pub struct TrayController {
    items: Arc<Mutex<TrayItems>>,
}

impl TrayController {
    pub fn apply_status(&self, status: &RuntimeStatusDto) {
        let Ok(items) = self.items.lock() else {
            return;
        };
        let _ = items.status.set_text(status.menu_title());

        let (can_start, can_restart, can_stop, can_copy) = match status.state.as_str() {
            "stopped" | "failed" => (true, false, false, false),
            "starting" => (false, false, true, false),
            "stopping" => (false, false, false, false),
            "running" => (false, true, true, status.oauth_owner_code_available),
            _ => (true, false, false, false),
        };

        let _ = items.start.set_enabled(can_start);
        let _ = items.restart.set_enabled(can_restart);
        let _ = items.stop.set_enabled(can_stop);
        let _ = items.copy_code.set_enabled(can_copy);
    }
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn setup_tray(
    app: &AppHandle,
    runtime: Arc<RuntimeManager>,
    shutdown_complete: Arc<AtomicBool>,
) -> Result<TrayController, HostError> {
    let status_item = MenuItem::with_id(app, MENU_STATUS, "MCP: 중지됨", false, None::<&str>)
        .map_err(|err| HostError::Runtime(format!("tray status item error: {err}")))?;
    let open_item = MenuItem::with_id(app, MENU_OPEN, "Sky Backcraft 열기", true, None::<&str>)
        .map_err(|err| HostError::Runtime(format!("tray open item error: {err}")))?;
    let start_item = MenuItem::with_id(app, MENU_START, "MCP 시작", true, None::<&str>)
        .map_err(|err| HostError::Runtime(format!("tray start item error: {err}")))?;
    let restart_item = MenuItem::with_id(app, MENU_RESTART, "MCP 재시작", false, None::<&str>)
        .map_err(|err| HostError::Runtime(format!("tray restart item error: {err}")))?;
    let stop_item = MenuItem::with_id(app, MENU_STOP, "MCP 중지", false, None::<&str>)
        .map_err(|err| HostError::Runtime(format!("tray stop item error: {err}")))?;
    let copy_code_item = MenuItem::with_id(
        app,
        MENU_COPY_CODE,
        "OAuth 로그인 코드 복사",
        false,
        None::<&str>,
    )
    .map_err(|err| HostError::Runtime(format!("tray copy code item error: {err}")))?;
    let open_logs_item =
        MenuItem::with_id(app, MENU_OPEN_LOGS, "로그 폴더 열기", true, None::<&str>)
            .map_err(|err| HostError::Runtime(format!("tray open logs item error: {err}")))?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "종료", true, None::<&str>)
        .map_err(|err| HostError::Runtime(format!("tray quit item error: {err}")))?;

    let sep1 = PredefinedMenuItem::separator(app)
        .map_err(|err| HostError::Runtime(format!("tray separator error: {err}")))?;
    let sep2 = PredefinedMenuItem::separator(app)
        .map_err(|err| HostError::Runtime(format!("tray separator error: {err}")))?;
    let sep3 = PredefinedMenuItem::separator(app)
        .map_err(|err| HostError::Runtime(format!("tray separator error: {err}")))?;
    let sep4 = PredefinedMenuItem::separator(app)
        .map_err(|err| HostError::Runtime(format!("tray separator error: {err}")))?;

    let menu = Menu::with_items(
        app,
        &[
            &status_item,
            &sep1,
            &open_item,
            &sep2,
            &start_item,
            &restart_item,
            &stop_item,
            &sep3,
            &copy_code_item,
            &open_logs_item,
            &sep4,
            &quit_item,
        ],
    )
    .map_err(|err| HostError::Runtime(format!("tray menu build error: {err}")))?;

    let icon = Image::from_bytes(TRAY_ICON_PNG)
        .map_err(|err| HostError::Runtime(format!("tray icon decode error: {err}")))?;

    let runtime_for_menu = Arc::clone(&runtime);
    let shutdown_for_menu = Arc::clone(&shutdown_complete);

    let builder = TrayIconBuilder::with_id(TRAY_ID);
    #[cfg(target_os = "macos")]
    let builder = builder.icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.icon(icon);

    builder
        .tooltip("Sky Backcraft")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(move |app_handle, event| {
            let id = event.id().as_ref();
            match id {
                MENU_OPEN => show_main_window(app_handle),
                MENU_START => {
                    let rt = Arc::clone(&runtime_for_menu);
                    std::thread::spawn(move || {
                        let _ = rt.start();
                    });
                }
                MENU_RESTART => {
                    let rt = Arc::clone(&runtime_for_menu);
                    std::thread::spawn(move || {
                        let _ = rt.restart();
                    });
                }
                MENU_STOP => {
                    let rt = Arc::clone(&runtime_for_menu);
                    std::thread::spawn(move || {
                        let _ = rt.stop();
                    });
                }
                MENU_COPY_CODE => {
                    if let Some(code) = runtime_for_menu.oauth_owner_code() {
                        let _ = copy_to_clipboard(&code);
                    }
                }
                MENU_OPEN_LOGS => {
                    let _ = open_directory_in_finder(runtime_for_menu.store().logs_dir());
                }
                MENU_QUIT => {
                    let rt = Arc::clone(&runtime_for_menu);
                    let flag = Arc::clone(&shutdown_for_menu);
                    let handle = app_handle.clone();
                    std::thread::spawn(move || {
                        rt.shutdown();
                        flag.store(true, Ordering::SeqCst);
                        handle.exit(0);
                    });
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            } else if let TrayIconEvent::Click {
                button: MouseButton::Middle,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)
        .map_err(|err| HostError::Runtime(format!("tray build error: {err}")))?;

    let controller = TrayController {
        items: Arc::new(Mutex::new(TrayItems {
            status: status_item,
            start: start_item,
            restart: restart_item,
            stop: stop_item,
            copy_code: copy_code_item,
        })),
    };
    controller.apply_status(&runtime.status());
    Ok(controller)
}
