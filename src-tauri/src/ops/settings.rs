//! Settings and gateway lifecycle operations: the settings surface exposed to
//! the frontend, plus start/stop/port control of the local routing gateway.

use super::common::{gateway_port, with_refreshed_agents};
use crate::settings::{get_setting_or, set_setting};
use crate::state::AppState;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

// ---------- Settings and gateway lifecycle operations ----------

const SUPPORTED_LANGUAGES: &[&str] = &["zh-CN", "zh-TW", "en", "ja", "ko", "fr", "de"];

const ALLOWED_SETTING_KEYS: &[&str] = &[
    "language",
    "quotaDisplayMode",
    "widgetBarWidthStyle",
    "widgetSubOrder",
    "widgetSubSelected",
    "launchAtLogin",
    "silentStart",
    "gatewayAutoStart",
    "settingsCategory",
    "themeMode",
    "lightPreset",
    "darkPreset",
    "highContrast",
    "uiAnimations",
    "customAccent",
];

fn parse_string_vec_setting(app: &AppState, key: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(&get_setting_or(app, key, "[]")).unwrap_or_default()
}

fn sanitize_hex_color(color_hex: &str) -> &str {
    let trimmed = color_hex.trim();
    let Some(hex) = trimmed.strip_prefix('#') else {
        return "#888888";
    };
    if matches!(hex.len(), 3 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        trimmed
    } else {
        "#888888"
    }
}

pub fn get_settings(app: &AppState) -> Value {
    json!({
        "language": get_setting_or(app, "language", "zh-CN"),
        "quotaDisplayMode": get_setting_or(app, "quotaDisplayMode", "used"),
        "widgetBarWidthStyle": get_setting_or(app, "widgetBarWidthStyle", "fullWidth"),
        "widgetSubOrder": parse_string_vec_setting(app, "widgetSubOrder"),
        "widgetSubSelected": parse_string_vec_setting(app, "widgetSubSelected"),
        "launchAtLogin": get_setting_or(app, "launchAtLogin", "false") == "true",
        "silentStart": get_setting_or(app, "silentStart", "false") == "true",
        "gatewayAutoStart": get_setting_or(app, "gatewayAutoStart", "false") == "true",
        "gatewayPort": get_setting_or(app, "gatewayPort", "18080").parse::<u16>().unwrap_or(18080),
        "settingsCategory": get_setting_or(app, "settingsCategory", "1").parse::<i32>().unwrap_or(1),
        "themeMode": get_setting_or(app, "themeMode", "dark"),
        "lightPreset": get_setting_or(app, "lightPreset", "default"),
        "darkPreset": get_setting_or(app, "darkPreset", "default"),
        "highContrast": get_setting_or(app, "highContrast", "false") == "true",
        "uiAnimations": get_setting_or(app, "uiAnimations", "true") == "true",
        "customAccent": get_setting_or(app, "customAccent", ""),
        "logDir": crate::paths::display_path(&crate::paths::logs_dir()),
        "logFile": crate::paths::display_path(&crate::paths::log_file_path()),
        "backupDir": crate::paths::display_path(&crate::paths::backups_dir()),
        "centralSkillsDir": crate::paths::display_path(&crate::paths::central_skills_dir()),
        "gatewayRunning": app.gateway.is_running(),
        "gatewayActivePort": gateway_port(app),
    })
}

pub fn set_setting_value(app: &AppState, key: &str, value: &str) -> String {
    if !ALLOWED_SETTING_KEYS.contains(&key) {
        return format!("⚠ 不允许修改内部设置项: {}", key);
    }
    if key == "language" && !SUPPORTED_LANGUAGES.contains(&value) {
        return format!("⚠ 不支持的语言选项: {}", value);
    }
    let previous_value = get_setting_or(app, key, "");
    if key == "launchAtLogin" {
        if let Err(e) = crate::autostart::set_launch_at_login(value == "true") {
            return format!("⚠ 无法设置开机启动: {}", e);
        }
    }
    let mut started_for_autostart = false;
    let mut stopped_for_autostart = false;
    if key == "gatewayAutoStart" {
        if value == "true" {
            if !app.gateway.is_running() {
                let port = gateway_port(app);
                if !app.gateway.start(port, app.clone(), app.models_dev.clone()) {
                    return format!("⚠ 无法启动本地路由网关（端口 {} 可能被占用）", port);
                }
                started_for_autostart = true;
            }
        } else if app.gateway.is_running() {
            app.gateway.stop();
            stopped_for_autostart = true;
        }
    }
    if let Err(e) = set_setting(app, key, value) {
        if started_for_autostart {
            app.gateway.stop();
        }
        if stopped_for_autostart {
            let port = gateway_port(app);
            if !app.gateway.start(port, app.clone(), app.models_dev.clone()) {
                crate::logger::warn(
                    "modelswitcher.gateway",
                    &format!("回滚启动本地路由网关失败（端口 {}）", port),
                );
            }
        }
        if key == "launchAtLogin" {
            let _ = crate::autostart::set_launch_at_login(previous_value == "true");
        }
        return format!("⚠ 保存设置失败: {}", e);
    }
    // Widget-layout keys notify the desktop companion listeners immediately.
    if key == "quotaDisplayMode"
        || key == "widgetBarWidthStyle"
        || key == "widgetSubOrder"
        || key == "widgetSubSelected"
    {
        app.emit_subscriptions_updated();
    }
    if crate::cloud_sync::is_synced_setting_key(key) {
        app.notify_sync_dirty();
    }
    // Theme-affecting and language settings refresh the main window.
    if key == "language" {
        app.emit_theme_changed();
        if let Some(handle) = app.app_handle.get() {
            crate::window::refresh_tray_menu(handle);
        }
    } else if key.starts_with("theme")
        || key.contains("Preset")
        || key == "highContrast"
        || key == "customAccent"
        || key == "uiAnimations"
    {
        app.emit_theme_changed();
    }
    String::new()
}

pub fn set_gateway_port(app: &AppState, port: u16) -> String {
    if app.gateway.is_running() {
        return "⚠ 本地路由网关运行中，请先停止网关后再修改或保存端口".into();
    }
    let port = if port < 1024 { 18080 } else { port };
    let previous_port = gateway_port(app);
    app.gateway.port.store(port, Ordering::SeqCst);
    if let Err(e) = set_setting(app, "gatewayPort", &port.to_string()) {
        app.gateway.port.store(previous_port, Ordering::SeqCst);
        return format!("⚠ 保存路由端口失败: {}", e);
    }
    app.notify_sync_dirty();
    with_refreshed_agents(app, format!("✓ 路由端口已设为 {}", port))
}

pub fn gateway_toggle(app: &AppState) -> String {
    if app.gateway.is_running() {
        app.gateway.stop();
        "路由已停止".into()
    } else {
        let port = gateway_port(app);
        if app.gateway.start(port, app.clone(), app.models_dev.clone()) {
            format!("✓ 路由已开启（127.0.0.1:{}）", port)
        } else {
            format!("⚠ 路由开启失败（端口 {} 可能被占用）", port)
        }
    }
}

pub fn gateway_start(app: &AppState) -> String {
    if app.gateway.is_running() {
        return String::new();
    }
    let port = gateway_port(app);
    if app.gateway.start(port, app.clone(), app.models_dev.clone()) {
        format!("✓ 路由已开启（127.0.0.1:{}）", port)
    } else {
        format!("⚠ 路由开启失败（端口 {} 可能被占用）", port)
    }
}

pub fn gateway_stop(app: &AppState) -> String {
    if !app.gateway.is_running() {
        return String::new();
    }
    app.gateway.stop();
    "路由已停止".into()
}

pub fn icon_data_uri(app: &AppState, name: &str, color_hex: &str) -> String {
    let svg = match app.icon_svg(name) {
        Some(s) => s,
        None => return String::new(),
    };
    let safe_color = sanitize_hex_color(color_hex);
    let svg = svg.replace("currentColor", safe_color);
    format!("data:image/svg+xml;utf8,{}", percent_encode(&svg))
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppInner;

    #[test]
    fn set_gateway_port_rejected_while_running_and_allowed_when_stopped() {
        let app = AppInner::new_in_memory(vec![], vec![]);
        app.gateway.port.store(18080, Ordering::SeqCst);
        app.gateway.running.store(true, Ordering::SeqCst);

        let blocked = set_gateway_port(&app, 19090);
        assert!(blocked.contains("运行中"), "unexpected msg: {blocked}");
        assert_eq!(app.gateway.port.load(Ordering::SeqCst), 18080);
        assert_eq!(gateway_port(&app), 18080);

        app.gateway.running.store(false, Ordering::SeqCst);
        let ok = set_gateway_port(&app, 19090);
        assert!(ok.contains("19090"), "unexpected msg: {ok}");
        assert_eq!(app.gateway.port.load(Ordering::SeqCst), 19090);
        assert_eq!(gateway_port(&app), 19090);
    }
}
