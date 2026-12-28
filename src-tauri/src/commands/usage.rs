use super::App;
use crate::ops;
use serde_json::Value;

#[tauri::command]
pub(crate) fn compute_analytics(
    app: tauri::State<'_, App>,
    agent_filter: String,
    metric_idx: i32,
    range: Option<String>,
    source_filter: Option<String>,
) -> Value {
    ops::usage::analytics(
        &app.inner().clone(),
        &agent_filter,
        source_filter.as_deref().unwrap_or("all"),
        metric_idx,
        range.as_deref().unwrap_or("30"),
    )
}

#[tauri::command]
pub(crate) fn get_usage_logs_page(
    app: tauri::State<'_, App>,
    agent_filter: String,
    range: String,
    page: i64,
    page_size: i64,
    source_filter: Option<String>,
) -> Value {
    ops::usage::logs_page(
        &app.inner().clone(),
        &agent_filter,
        source_filter.as_deref().unwrap_or("all"),
        &range,
        page,
        page_size,
    )
}

#[tauri::command]
pub(crate) fn get_usage_log_detail(
    app: tauri::State<'_, App>,
    id: i64,
) -> Result<Value, String> {
    ops::usage::log_detail(&app.inner().clone(), id)
}

#[tauri::command]
pub(crate) fn clear_usage_logs(app: tauri::State<'_, App>) -> String {
    ops::usage::clear_logs(&app.inner().clone())
}

#[tauri::command]
pub(crate) async fn sync_local_usage(
    app: tauri::State<'_, App>,
    reset_cursors: Option<bool>,
) -> Result<Value, String> {
    let state = app.inner().clone();
    let reset = reset_cursors.unwrap_or(false);
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::usage_import::run_all(&state, reset)
    })
    .await
    .map_err(|e| format!("本地用量同步任务异常: {}", e))?;
    serde_json::to_value(report).map_err(|e| format!("序列化同步报告失败: {}", e))
}
