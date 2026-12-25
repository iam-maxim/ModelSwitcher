#[cfg(target_os = "macos")]
use crate::snapshot::subscriptions_model;
use crate::state::AppInner;
#[cfg(target_os = "macos")]
use serde_json::{json, Value};
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::{OnceLock, RwLock};

#[cfg(target_os = "macos")]
static WIDGET_PAYLOAD: OnceLock<RwLock<Option<Value>>> = OnceLock::new();

pub type WidgetRefreshFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

#[cfg(target_os = "macos")]
mod macos_bridge {
    use std::ffi::CString;
    use std::os::raw::c_char;

    unsafe extern "C" {
        fn modelswitcher_sync_widget_state(json_ptr: *const c_char);
        fn modelswitcher_start_widget_refresh_listener(cb: extern "C" fn());
    }

    pub fn sync_json(json_str: &str) {
        if let Ok(c_str) = CString::new(json_str) {
            unsafe {
                modelswitcher_sync_widget_state(c_str.as_ptr());
            }
        }
    }

    pub fn start_listener(cb: extern "C" fn()) {
        unsafe {
            modelswitcher_start_widget_refresh_listener(cb);
        }
    }
}

pub fn sync_widget_state(app: &AppInner) {
    #[cfg(target_os = "macos")]
    {
        let subs = subscriptions_model(app);
        let quota_display_mode = crate::settings::get_setting(app, "quotaDisplayMode")
            .unwrap_or_else(|| "used".to_string());
        let widget_bar_width_style = crate::settings::get_setting(app, "widgetBarWidthStyle")
            .unwrap_or_else(|| "fullWidth".to_string());
        let widget_sub_order: Vec<String> = crate::settings::get_setting(app, "widgetSubOrder")
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();
        let widget_sub_selected: Option<Vec<String>> =
            crate::settings::get_setting(app, "widgetSubSelected")
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok());
        let mut items: Vec<Value> = Vec::new();
        for s in subs {
            let show = s
                .get("showInFloating")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let qmode = s
                .get("quotaMode")
                .and_then(|v| v.as_str())
                .unwrap_or("balance");
            if !show || qmode == "none" {
                continue;
            }
            // widgetSubSelected 保存的是被取消勾选（排除）的订阅 id 列表；
            // 空数组表示全部选中，新增订阅默认勾选。
            if let Some(selected) = widget_sub_selected.as_ref() {
                let id = s.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                if selected.iter().any(|x| x == id) {
                    continue;
                }
            }
            let windows = if qmode == "balance" {
                json!([])
            } else {
                s.get("windows").cloned().unwrap_or_else(|| json!([]))
            };
            items.push(json!({
                "id": s.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                "providerId": s.get("providerId").and_then(|v| v.as_str()).unwrap_or_default(),
                "name": s.get("name").and_then(|v| v.as_str()).unwrap_or_default(),
                "quotaMode": qmode,
                "refreshIntervalMinutes": s.get("refreshIntervalMinutes").and_then(|v| v.as_i64()).unwrap_or(15),
                "balanceText": s.get("balanceText").and_then(|v| v.as_str()).unwrap_or_default(),
                "windows": windows,
                "cardMetrics": s.get("cardMetrics").cloned().unwrap_or_else(|| json!([])),
            }));
        }
        if !widget_sub_order.is_empty() {
            items.sort_by_key(|item| {
                let id = item.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                widget_sub_order
                    .iter()
                    .position(|x| x == id)
                    .unwrap_or(usize::MAX)
            });
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let payload = json!({
            "updatedAtEpochMs": now_ms,
            "quotaDisplayMode": quota_display_mode,
            "widgetBarWidthStyle": widget_bar_width_style,
            "items": items,
        });
        widget_menu_payload_store()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .replace(payload.clone());
        macos_bridge::sync_json(&payload.to_string());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn widget_menu_items() -> Vec<Value> {
    widget_menu_payload_store()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|payload| payload.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
pub(crate) fn widget_quota_display_mode() -> String {
    widget_menu_payload_store()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|payload| payload.get("quotaDisplayMode"))
        .and_then(Value::as_str)
        .unwrap_or("used")
        .to_string()
}

#[cfg(target_os = "macos")]
fn widget_menu_payload_store() -> &'static RwLock<Option<Value>> {
    WIDGET_PAYLOAD.get_or_init(|| RwLock::new(None))
}

#[cfg(target_os = "macos")]
type WidgetRefreshHandler = Arc<dyn Fn() -> WidgetRefreshFuture + Send + Sync>;

#[cfg(target_os = "macos")]
static REFRESH_HANDLER: std::sync::OnceLock<WidgetRefreshHandler> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
static REFRESH_IN_FLIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(target_os = "macos")]
static LAST_REFRESH_EPOCH_SECS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

#[cfg(target_os = "macos")]
extern "C" fn on_widget_refresh_requested() {
    use std::sync::atomic::Ordering;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let last = LAST_REFRESH_EPOCH_SECS.load(Ordering::Relaxed);
    if now_secs.saturating_sub(last) < 10 {
        return;
    }
    if REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    LAST_REFRESH_EPOCH_SECS.store(now_secs, Ordering::Relaxed);
    if let Some(handler) = REFRESH_HANDLER.get().cloned() {
        tauri::async_runtime::spawn(async move {
            struct Guard;
            impl Drop for Guard {
                fn drop(&mut self) {
                    REFRESH_IN_FLIGHT.store(false, std::sync::atomic::Ordering::SeqCst);
                }
            }
            let _guard = Guard;
            handler().await;
        });
    } else {
        REFRESH_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn widget_menu_lines(item: &Value, remaining: bool) -> Vec<String> {
    let display_percent = |percent: i64| {
        let value = percent.clamp(0, 100);
        if remaining { value } else { 100 - value }.to_string()
    };
    let mut lines = Vec::new();
    if let Some(windows) = item
        .get("windows")
        .and_then(Value::as_array)
        .filter(|windows| !windows.is_empty())
    {
        for window in windows {
            let label = window
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let percent = window
                .get("remainingPercent")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let percent_text = if percent >= 0 {
                format!("{}%", display_percent(percent))
            } else {
                "--".to_string()
            };
            let reset = window
                .get("resetText")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let detail = if reset.is_empty() {
                percent_text
            } else {
                format!("{percent_text} · {reset}")
            };
            lines.push(if label.is_empty() {
                detail
            } else {
                format!("{label} · {detail}")
            });
        }
    } else if let Some(metrics) = item
        .get("cardMetrics")
        .and_then(Value::as_array)
        .filter(|metrics| !metrics.is_empty())
    {
        for metric in metrics {
            let label = metric
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let percent = metric
                .get("remainingPercent")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let value =
                if metric.get("kind").and_then(Value::as_str) == Some("percent") && percent >= 0 {
                    format!("{}%", display_percent(percent))
                } else {
                    metric
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("--")
                        .to_string()
                };
            lines.push(if label.is_empty() {
                value
            } else {
                format!("{label} · {value}")
            });
        }
    } else {
        let balance = item
            .get("balanceText")
            .and_then(Value::as_str)
            .unwrap_or("待查询");
        lines.push(if balance.is_empty() {
            "待查询".to_string()
        } else {
            balance.to_string()
        });
    }
    lines
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn widget_menu_formats_window_and_card_values() {
        let item = json!({
            "name": "StepFun",
            "balanceText": "$12.34",
            "windows": [{
                "label": "5h",
                "remainingPercent": 80,
                "resetText": "3h 后重置"
            }],
            "cardMetrics": []
        });
        let lines = widget_menu_lines(&item, false);
        assert_eq!(lines, vec!["5h · 20% · 3h 后重置"]);
        assert_eq!(widget_menu_lines(&item, true), vec!["5h · 80% · 3h 后重置"]);

        let balance =
            json!({"name": "Balance", "balanceText": "$12.34", "windows": [], "cardMetrics": []});
        assert_eq!(widget_menu_lines(&balance, false), vec!["$12.34"]);

        let metric = json!({
            "name": "Metric",
            "balanceText": "",
            "windows": [],
            "cardMetrics": [{"label": "Requests", "value": "42", "kind": "number", "remainingPercent": -1}]
        });
        assert_eq!(widget_menu_lines(&metric, false), vec!["Requests · 42"]);
    }
}

pub fn init_widget_refresh_listener(
    on_refresh: impl Fn() -> WidgetRefreshFuture + Send + Sync + 'static,
) {
    #[cfg(target_os = "macos")]
    {
        let _ = REFRESH_HANDLER.set(Arc::new(on_refresh));
        macos_bridge::start_listener(on_widget_refresh_requested);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = on_refresh;
    }
}
