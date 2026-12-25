//! Main window, silent start, and the menu-bar tray.

#[cfg(target_os = "macos")]
use super::misc::set_dock_icon_visible;
use crate::settings::get_setting;
use crate::state::AppState;
use tauri::Manager;

pub fn show_main_window(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    set_dock_icon_visible(app, true);
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

/// Silent start: keep the app in the menu bar only, no main window.
pub fn apply_silent_start(app: &tauri::AppHandle, state: &AppState) {
    if get_setting(state, "silentStart").is_some_and(|v| v == "true") {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.hide();
        }
        #[cfg(target_os = "macos")]
        set_dock_icon_visible(app, false);
    }
}

pub fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::image::Image;
    use tauri::tray::TrayIconBuilder;

    let menu = build_menu(app)?;

    #[cfg(target_os = "macos")]
    let builder = {
        let icon = Image::new(include_bytes!("../../icons/tray-macos.rgba"), 44, 44);
        TrayIconBuilder::with_id("modelswitcher-tray").icon_templated(icon)
    };
    #[cfg(not(target_os = "macos"))]
    let builder = {
        let icon = Image::new(include_bytes!("../../icons/tray.rgba"), 64, 64);
        TrayIconBuilder::with_id("modelswitcher-tray").icon(icon)
    };

    let builder = builder
        .menu(&menu)
        // On Windows the menu lives on the right click; the left click opens the main window.
        .show_menu_on_left_click(!cfg!(windows))
        .tooltip("ModelSwitcher")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray_open" => show_main_window(app),
            "tray_quit" => {
                if let Some(state) = app.try_state::<AppState>() {
                    state.gateway.stop();
                }
                app.exit(0);
            }
            _ => {}
        });

    #[cfg(windows)]
    let builder = builder.on_tray_icon_event(|tray, event| {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => show_main_window(tray.app_handle()),
            _ => {}
        }
    });

    builder.build(app)?;
    Ok(())
}

fn build_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{MenuBuilder, MenuItemBuilder, SubmenuBuilder};

    let open = MenuItemBuilder::with_id("tray_open", "打开窗口").build(app)?;
    let quit = MenuItemBuilder::with_id("tray_quit", "退出").build(app)?;
    let mut builder = MenuBuilder::new(app).item(&open);

    #[cfg(target_os = "macos")]
    {
        let items = crate::widget_sync::widget_menu_items();
        let remaining = crate::widget_sync::widget_quota_display_mode() == "remaining";
        let mut submenu = SubmenuBuilder::new(app, "额度");
        if items.is_empty() {
            submenu = submenu.item(
                &MenuItemBuilder::with_id("tray_widget_empty", "暂无小组件内容").build(app)?,
            );
        } else {
            for (index, item) in items.iter().enumerate() {
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("未命名");
                submenu = submenu.item(
                    &MenuItemBuilder::with_id(format!("tray_widget_name_{index}"), name)
                        .build(app)?,
                );
                for (line_index, line) in crate::widget_sync::widget_menu_lines(item, remaining)
                    .iter()
                    .enumerate()
                {
                    submenu = submenu.item(
                        &MenuItemBuilder::with_id(
                            format!("tray_widget_line_{index}_{line_index}"),
                            line,
                        )
                        .build(app)?,
                    );
                }
                if index + 1 < items.len() {
                    submenu = submenu.separator();
                }
            }
        }
        builder = builder.item(&submenu.build()?);
    }

    builder.separator().item(&quit).build()
}

#[cfg(target_os = "macos")]
pub fn refresh_widget_menu(app: &tauri::AppHandle) {
    if let Some(tray) = app.tray_by_id("modelswitcher-tray") {
        if let Ok(menu) = build_menu(app) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}
