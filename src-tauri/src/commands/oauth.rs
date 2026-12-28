//! Tauri commands for xAI OAuth browser login, manual fallback, token refresh,
//! and local logout. Opening URLs stays strictly on the backend via
//! `tauri_plugin_opener::OpenerExt` without widening frontend capabilities.

use super::App;
use crate::oauth::{OAuthPollResult, OAuthStartResult};
use serde_json::{json, Value};
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
pub(crate) async fn start_xai_oauth_login(
    app_handle: tauri::AppHandle,
    app: tauri::State<'_, App>,
    sub_id: Option<String>,
) -> Result<OAuthStartResult, String> {
    let state = app.inner().clone();
    let handle = app_handle.clone();
    Ok(state
        .oauth
        .start_xai_login(state.clone(), sub_id, move |url| {
            handle
                .opener()
                .open_url(url, None::<&str>)
                .map_err(|e| e.to_string())
        })
        .await)
}

#[tauri::command]
pub(crate) fn reopen_xai_oauth_login(
    app_handle: tauri::AppHandle,
    app: tauri::State<'_, App>,
    session_id: String,
) -> Result<(), String> {
    let handle = app_handle.clone();
    app.inner().oauth.reopen_xai_login(&session_id, move |url| {
        handle
            .opener()
            .open_url(url, None::<&str>)
            .map_err(|e| e.to_string())
    })
}

#[tauri::command]
pub(crate) fn poll_xai_oauth_login(
    app: tauri::State<'_, App>,
    session_id: String,
) -> OAuthPollResult {
    app.inner().oauth.poll_xai_login(&session_id)
}

#[tauri::command]
pub(crate) async fn submit_xai_oauth_manual_code(
    app: tauri::State<'_, App>,
    session_id: String,
    code_or_url: String,
) -> Result<OAuthPollResult, String> {
    let state = app.inner().clone();
    Ok(state
        .oauth
        .submit_manual_code(&state, &session_id, &code_or_url)
        .await)
}

#[tauri::command]
pub(crate) fn cancel_xai_oauth_login(app: tauri::State<'_, App>, session_id: String) {
    app.inner().oauth.cancel_xai_login(&session_id);
}

#[tauri::command]
pub(crate) async fn refresh_xai_oauth_token(
    app: tauri::State<'_, App>,
    sub_id: String,
) -> Result<Value, String> {
    let state = app.inner().clone();
    let Some(sub) = state.find_sub(&sub_id) else {
        return Ok(json!({"ok": false, "toast": "未找到该订阅"}));
    };
    if !sub.is_oauth() {
        return Ok(json!({"ok": false, "toast": "该订阅不是 xAI OAuth 模式"}));
    }
    match state
        .oauth
        .ensure_valid_token_for_inner(&state, &sub_id, true)
        .await
    {
        Ok(_) => {
            let oauth_info = crate::snapshot::subscriptions_model(&state)
                .into_iter()
                .find(|v| v.get("id").and_then(Value::as_str) == Some(sub_id.as_str()))
                .and_then(|v| v.get("oauthInfo").cloned());
            Ok(json!({
                "ok": true,
                "toast": format!("✓ 已刷新「{}」OAuth 令牌", sub.name),
                "oauthInfo": oauth_info,
            }))
        }
        Err(err) => Ok(json!({
            "ok": false,
            "toast": format!("⚠ 「{}」刷新 OAuth 令牌失败: {}", sub.name, err),
        })),
    }
}

#[tauri::command]
pub(crate) fn logout_xai_oauth(app: tauri::State<'_, App>, sub_id: String) -> Result<String, String> {
    let state = app.inner().clone();
    let Some(sub) = state.find_sub(&sub_id) else {
        return Err("未找到该订阅".to_string());
    };
    if !sub.is_oauth() {
        return Err("该订阅不是 xAI OAuth 模式".to_string());
    }
    state.persist_oauth_bundle_local(&sub_id, None)?;
    Ok(format!("已退出「{}」的本地 OAuth 登录态", sub.name))
}
