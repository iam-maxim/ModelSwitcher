//! OAuth runtime manager: single-flight browser login sessions, loopback
//! callback server, manual code fallback, and per-subscription token refresh
//! locking.

pub mod xai;

use crate::model::OAuthCredentialBundle;
use crate::state::AppInner;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex as AsyncMutex};

const MAX_CALLBACK_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthAccountSummary {
    pub account_email: String,
    pub account_name: String,
    pub account_sub: String,
    pub display_account: String,
    pub expires_at_ms: i64,
    pub has_refresh_token: bool,
}

impl OAuthAccountSummary {
    fn from_bundle(b: &OAuthCredentialBundle) -> Self {
        Self {
            account_email: b.account_email.clone(),
            account_name: b.account_name.clone(),
            account_sub: b.account_sub.clone(),
            display_account: b.display_account(),
            expires_at_ms: b.expires_at_ms,
            has_refresh_token: !b.refresh_token.trim().is_empty(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartResult {
    pub session_id: String,
    pub auth_url: String,
    pub redirect_uri: String,
    pub expires_at_ms: i64,
    pub loopback_listening: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthPollResult {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_summary: Option<OAuthAccountSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone)]
enum SessionStatus {
    Pending,
    Completed(Box<OAuthCredentialBundle>),
    Failed(String),
    Cancelled,
    Expired,
}

struct LoginSession {
    auth_url: String,
    code_verifier: String,
    state: String,
    nonce: String,
    redirect_uri: String,
    client_id: String,
    endpoints: xai::XaiEndpoints,
    expires_at_ms: i64,
    status: SessionStatus,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct OAuthSessionsState {
    active_session_id: Option<String>,
    sessions: HashMap<String, LoginSession>,
}

pub struct OAuthManager {
    http_client: reqwest::Client,
    sessions: Arc<Mutex<OAuthSessionsState>>,
    refresh_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    #[cfg(test)]
    test_override: Mutex<Option<(xai::XaiEndpoints, xai::XaiOAuthOverrides)>>,
}

impl OAuthManager {
    pub fn new() -> Arc<Self> {
        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Arc::new(Self {
            http_client,
            sessions: Arc::new(Mutex::new(OAuthSessionsState::default())),
            refresh_locks: Mutex::new(HashMap::new()),
            #[cfg(test)]
            test_override: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_test_override(
        &self,
        endpoints: xai::XaiEndpoints,
        overrides: xai::XaiOAuthOverrides,
    ) {
        if let Ok(mut g) = self.test_override.lock() {
            *g = Some((endpoints, overrides));
        }
    }

    fn refresh_lock_for(&self, sub_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self
            .refresh_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.entry(sub_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    async fn resolve_xai_config(&self, app: &AppInner) -> xai::ResolvedXaiConfig {
        #[cfg(test)]
        if let Some((eps, ov)) = self.test_override.lock().ok().and_then(|g| g.clone()) {
            return xai::ResolvedXaiConfig::from_overrides(Some(&ov), eps);
        }
        let raw_ov = crate::settings::get_setting(app, xai::XAI_OAUTH_OVERRIDES_KEY)
            .unwrap_or_default();
        let overrides = xai::load_overrides_from_db(&raw_ov);
        let endpoints = xai::fetch_discovery_or_fallback(&self.http_client).await;
        xai::ResolvedXaiConfig::from_overrides(Some(&overrides), endpoints)
    }

    fn resolve_token_endpoint_and_client(&self, app: &AppInner, bundle: &OAuthCredentialBundle) -> (String, String) {
        #[cfg(test)]
        if let Some((eps, ov)) = self.test_override.lock().ok().and_then(|g| g.clone()) {
            let client_id = ov
                .client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(xai::XAI_DEFAULT_CLIENT_ID)
                .to_string();
            return (eps.token_endpoint, client_id);
        }
        let raw_ov = crate::settings::get_setting(app, xai::XAI_OAUTH_OVERRIDES_KEY)
            .unwrap_or_default();
        let ov = xai::load_overrides_from_db(&raw_ov);
        let client_id = ov
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(xai::XAI_DEFAULT_CLIENT_ID)
            .to_string();
        let _ = bundle;
        (xai::XAI_TOKEN_ENDPOINT.to_string(), client_id)
    }

    fn cancel_active_session_inner(&self) {
        let mut st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old_id) = st.active_session_id.take() {
            if let Some(mut sess) = st.sessions.remove(&old_id) {
                if let Some(tx) = sess.shutdown_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
    }

    pub async fn start_xai_login<F>(
        &self,
        app: Arc<AppInner>,
        _sub_id: Option<String>,
        open_browser: F,
    ) -> OAuthStartResult
    where
        F: FnOnce(&str) -> Result<(), String>,
    {
        // Cancel any previous session and release the callback port first.
        self.cancel_active_session_inner();
        // Give the runtime a brief yield so a dropped TcpListener releases the socket.
        tokio::task::yield_now().await;

        let cfg = self.resolve_xai_config(&app).await;
        let redirect_uri = cfg.redirect_uri();
        let port = cfg.redirect_port;
        let bind_addr = format!("127.0.0.1:{port}");
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(e) => {
                crate::logger::warn(
                    "modelswitcher.oauth",
                    &format!("绑定 OAuth 回调端口 {} 失败: {}", port, e),
                );
                return OAuthStartResult {
                    session_id: String::new(),
                    auth_url: String::new(),
                    redirect_uri,
                    expires_at_ms: 0,
                    loopback_listening: false,
                    warning: None,
                    error: Some(format!(
                        "本地回调端口 {} 已被占用（常见于本机 Grok CLI / 登录助手），未打开浏览器。请释放该端口后重试。",
                        port
                    )),
                };
            }
        };

        let code_verifier = xai::generate_random_b64url(32);
        let code_challenge = xai::pkce_code_challenge_s256(&code_verifier);
        let state = xai::generate_random_b64url(32);
        let nonce = xai::generate_random_b64url(32);
        let auth_url = match xai::build_authorize_url(&cfg, &state, &nonce, &code_challenge) {
            Ok(u) => u,
            Err(e) => {
                return OAuthStartResult {
                    session_id: String::new(),
                    auth_url: String::new(),
                    redirect_uri,
                    expires_at_ms: 0,
                    loopback_listening: false,
                    warning: None,
                    error: Some(e),
                };
            }
        };

        let session_id = format!("xai_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let expires_at_ms =
            chrono::Utc::now().timestamp_millis() + (xai::LOGIN_TIMEOUT_SECS as i64) * 1000;
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        {
            let mut st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            st.active_session_id = Some(session_id.clone());
            st.sessions.insert(
                session_id.clone(),
                LoginSession {
                    auth_url: auth_url.clone(),
                    code_verifier,
                    state: state.clone(),
                    nonce: nonce.clone(),
                    redirect_uri: redirect_uri.clone(),
                    client_id: cfg.client_id.clone(),
                    endpoints: cfg.endpoints.clone(),
                    expires_at_ms,
                    status: SessionStatus::Pending,
                    shutdown_tx: Some(shutdown_tx),
                },
            );
        }

        let sessions_arc = self.sessions.clone();
        let http_client = self.http_client.clone();
        let app_clone = app.clone();
        let sid_clone = session_id.clone();
        let expected_host = format!("127.0.0.1:{port}");
        tokio::spawn(async move {
            run_loopback_listener(
                listener,
                expected_host,
                state,
                sid_clone,
                sessions_arc,
                http_client,
                app_clone,
                shutdown_rx,
            )
            .await;
        });

        let warning = match open_browser(&auth_url) {
            Ok(()) => None,
            Err(err) => {
                crate::logger::warn(
                    "modelswitcher.oauth",
                    &format!("打开系统浏览器失败: {}", err),
                );
                Some("未能自动打开系统浏览器，请复制下方授权链接在浏览器中完成登录。".to_string())
            }
        };

        OAuthStartResult {
            session_id,
            auth_url,
            redirect_uri,
            expires_at_ms,
            loopback_listening: true,
            warning,
            error: None,
        }
    }

    pub fn reopen_xai_login<F>(&self, session_id: &str, open_browser: F) -> Result<(), String>
    where
        F: FnOnce(&str) -> Result<(), String>,
    {
        let auth_url = {
            let st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let sess = st
                .sessions
                .get(session_id)
                .ok_or_else(|| "登录会话已失效，请重新发起登录".to_string())?;
            if !matches!(sess.status, SessionStatus::Pending) {
                return Err("当前登录会话已结束，请重新发起登录".to_string());
            }
            sess.auth_url.clone()
        };
        open_browser(&auth_url)
    }

    pub fn poll_xai_login(&self, session_id: &str) -> OAuthPollResult {
        let mut st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sess) = st.sessions.get_mut(session_id) else {
            return OAuthPollResult {
                status: "expired".to_string(),
                account_summary: None,
                error: Some("登录会话不存在或已过期".to_string()),
            };
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        if matches!(sess.status, SessionStatus::Pending) && now_ms >= sess.expires_at_ms {
            sess.status = SessionStatus::Expired;
            if let Some(tx) = sess.shutdown_tx.take() {
                let _ = tx.send(());
            }
        }
        status_to_poll_result(&sess.status)
    }

    pub async fn submit_manual_code(
        &self,
        app: &Arc<AppInner>,
        session_id: &str,
        code_or_url: &str,
    ) -> OAuthPollResult {
        let (code, code_verifier, nonce, redirect_uri, client_id, endpoints) = {
            let mut st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = st.sessions.get_mut(session_id) else {
                return OAuthPollResult {
                    status: "expired".to_string(),
                    account_summary: None,
                    error: Some("登录会话不存在或已过期，请先点击「使用浏览器登录 xAI」".to_string()),
                };
            };
            if !matches!(sess.status, SessionStatus::Pending) {
                return status_to_poll_result(&sess.status);
            }
            if chrono::Utc::now().timestamp_millis() >= sess.expires_at_ms {
                sess.status = SessionStatus::Expired;
                if let Some(tx) = sess.shutdown_tx.take() {
                    let _ = tx.send(());
                }
                return status_to_poll_result(&sess.status);
            }
            let parsed_code = match xai::parse_manual_code_or_url(code_or_url, &sess.state) {
                Ok(c) => c,
                Err(e) => {
                    return OAuthPollResult {
                        status: "pending".to_string(),
                        account_summary: None,
                        error: Some(e),
                    };
                }
            };
            if let Some(tx) = sess.shutdown_tx.take() {
                let _ = tx.send(());
            }
            (
                parsed_code,
                sess.code_verifier.clone(),
                sess.nonce.clone(),
                sess.redirect_uri.clone(),
                sess.client_id.clone(),
                sess.endpoints.clone(),
            )
        };

        let result = xai::exchange_code(
            &self.http_client,
            &endpoints,
            &client_id,
            &redirect_uri,
            &code,
            &code_verifier,
            &nonce,
        )
        .await;

        let poll = {
            let mut st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = st.sessions.get_mut(session_id) {
                match result {
                    Ok(bundle) => {
                        sess.status = SessionStatus::Completed(Box::new(bundle));
                    }
                    Err(e) => {
                        sess.status = SessionStatus::Failed(e);
                    }
                }
                status_to_poll_result(&sess.status)
            } else {
                OAuthPollResult {
                    status: "expired".to_string(),
                    account_summary: None,
                    error: Some("登录会话已过期".to_string()),
                }
            }
        };
        emit_status_event(app, session_id, &poll);
        poll
    }

    pub fn cancel_xai_login(&self, session_id: &str) {
        let mut st = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if st.active_session_id.as_deref() == Some(session_id) {
            st.active_session_id = None;
        }
        if let Some(mut sess) = st.sessions.remove(session_id) {
            sess.status = SessionStatus::Cancelled;
            if let Some(tx) = sess.shutdown_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    pub fn peek_completed_bundle(&self, session_id: &str) -> Option<OAuthCredentialBundle> {
        let st = self.sessions.lock().ok()?;
        match st.sessions.get(session_id)?.status {
            SessionStatus::Completed(ref b) => Some((**b).clone()),
            _ => None,
        }
    }

    pub fn take_completed_bundle(&self, session_id: &str) -> Option<OAuthCredentialBundle> {
        let mut st = self.sessions.lock().ok()?;
        let is_done = st
            .sessions
            .get(session_id)
            .is_some_and(|s| matches!(s.status, SessionStatus::Completed(_)));
        if !is_done {
            return None;
        }
        if st.active_session_id.as_deref() == Some(session_id) {
            st.active_session_id = None;
        }
        let mut sess = st.sessions.remove(session_id)?;
        if let Some(tx) = sess.shutdown_tx.take() {
            let _ = tx.send(());
        }
        match sess.status {
            SessionStatus::Completed(b) => Some(*b),
            _ => None,
        }
    }

    /// Ensure an OAuth subscription has a valid (non-expiring) access token.
    /// Uses a per-subscription single-flight mutex and double-checks memory
    /// under the lock to prevent refresh-token rotation races.
    pub async fn ensure_valid_token_for_inner(
        &self,
        app: &AppInner,
        sub_id: &str,
        force: bool,
    ) -> Result<String, String> {
        let sub = app
            .find_sub(sub_id)
            .ok_or_else(|| "未找到该订阅".to_string())?;
        if !sub.is_oauth() {
            return Err("该订阅不是 OAuth 认证模式".to_string());
        }
        if sub.oauth_unavailable {
            return Err("本地 OAuth 凭据无法解密，请检查主密钥或重新登录".to_string());
        }
        let bundle = sub
            .oauth_credential
            .clone()
            .ok_or_else(|| "尚未授权 xAI OAuth，请先登录".to_string())?;
        if bundle.quarantined {
            return Err(if bundle.last_error.is_empty() {
                "OAuth 授权已失效，请重新登录".to_string()
            } else {
                bundle.last_error
            });
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let skew_ms = xai::refresh_skew_ms(bundle.obtained_at_ms, bundle.expires_at_ms);
        if !force
            && !bundle.access_token.trim().is_empty()
            && now_ms.saturating_add(skew_ms) < bundle.expires_at_ms
        {
            return Ok(bundle.access_token);
        }

        let lock = self.refresh_lock_for(sub_id);
        let _guard = lock.lock().await;

        // Re-read after acquiring the per-subscription lock.
        let latest_sub = app
            .find_sub(sub_id)
            .ok_or_else(|| "未找到该订阅".to_string())?;
        if latest_sub.oauth_unavailable {
            return Err("本地 OAuth 凭据无法解密，请检查主密钥或重新登录".to_string());
        }
        let latest = latest_sub
            .oauth_credential
            .clone()
            .ok_or_else(|| "尚未授权 xAI OAuth，请先登录".to_string())?;
        if latest.quarantined {
            return Err(if latest.last_error.is_empty() {
                "OAuth 授权已失效，请重新登录".to_string()
            } else {
                latest.last_error
            });
        }
        let now_after = chrono::Utc::now().timestamp_millis();
        let skew_after = xai::refresh_skew_ms(latest.obtained_at_ms, latest.expires_at_ms);
        let refreshed_by_peer = latest.last_refresh_at_ms > bundle.last_refresh_at_ms
            && latest.access_token != bundle.access_token;
        if (refreshed_by_peer || !force)
            && !latest.access_token.trim().is_empty()
            && now_after.saturating_add(skew_after) < latest.expires_at_ms
        {
            return Ok(latest.access_token);
        }

        let (token_ep, client_id) = self.resolve_token_endpoint_and_client(app, &latest);
        match xai::refresh_access_token(&self.http_client, &token_ep, &client_id, &latest).await {
            Ok(updated) => {
                let token = updated.access_token.clone();
                let _ = app.persist_oauth_bundle_local(sub_id, Some(updated));
                Ok(token)
            }
            Err(err) => {
                let mut failed_bundle = latest;
                if err.terminal {
                    failed_bundle.quarantined = true;
                    if err.oauth_error_code == "invalid_grant"
                        || err.oauth_error_code == "missing_refresh_token"
                    {
                        failed_bundle.consecutive_invalid_grant =
                            failed_bundle.consecutive_invalid_grant.saturating_add(1);
                    }
                    failed_bundle.last_error = if failed_bundle.consecutive_invalid_grant >= 2 {
                        "该账号可能同时在其他客户端登录并触发了令牌轮换吊销，请避免多处共用同一授权并重新登录".to_string()
                    } else {
                        err.message.clone()
                    };
                } else {
                    failed_bundle.last_error = err.message.clone();
                }
                let final_msg = failed_bundle.last_error.clone();
                let _ = app.persist_oauth_bundle_local(sub_id, Some(failed_bundle));
                Err(final_msg)
            }
        }
    }
}

fn status_to_poll_result(status: &SessionStatus) -> OAuthPollResult {
    match status {
        SessionStatus::Pending => OAuthPollResult {
            status: "pending".to_string(),
            account_summary: None,
            error: None,
        },
        SessionStatus::Completed(bundle) => OAuthPollResult {
            status: "completed".to_string(),
            account_summary: Some(OAuthAccountSummary::from_bundle(bundle)),
            error: None,
        },
        SessionStatus::Failed(err) => OAuthPollResult {
            status: "failed".to_string(),
            account_summary: None,
            error: Some(err.clone()),
        },
        SessionStatus::Cancelled => OAuthPollResult {
            status: "cancelled".to_string(),
            account_summary: None,
            error: Some("已取消登录".to_string()),
        },
        SessionStatus::Expired => OAuthPollResult {
            status: "expired".to_string(),
            account_summary: None,
            error: Some("登录已超时，请重试".to_string()),
        },
    }
}

fn emit_status_event(app: &AppInner, session_id: &str, poll: &OAuthPollResult) {
    app.emit_xai_oauth_status(json!({
        "sessionId": session_id,
        "status": poll.status,
        "accountSummary": poll.account_summary,
        "error": poll.error,
    }));
}

fn callback_html(ok: bool, title: &str, detail: &str) -> Vec<u8> {
    let accent = if ok { "#30D158" } else { "#FF453A" };
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title}</title></head>\
<body style=\"font-family:-apple-system,BlinkMacSystemFont,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#1C1C1E;color:#F5F5F7;\">\
<div style=\"max-width:420px;padding:28px 32px;border-radius:14px;background:#2C2C2E;text-align:center;\">\
<h2 style=\"margin:0 0 12px;color:{accent};\">{title}</h2>\
<p style=\"margin:0;font-size:14px;line-height:1.6;color:#AEAEB2;\">{detail}</p>\
</div></body></html>"
    );
    body.into_bytes()
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    phrase: &str,
    content_type: &str,
    body: &[u8],
) {
    let header = format!(
        "HTTP/1.1 {status} {phrase}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

#[allow(clippy::too_many_arguments)]
async fn run_loopback_listener(
    listener: TcpListener,
    expected_host: String,
    expected_state: String,
    session_id: String,
    sessions: Arc<Mutex<OAuthSessionsState>>,
    http_client: reqwest::Client,
    app: Arc<AppInner>,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(xai::LOGIN_TIMEOUT_SECS);
    loop {
        let accept = tokio::select! {
            _ = &mut shutdown_rx => {
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                let poll = {
                    let mut st = sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(sess) = st.sessions.get_mut(&session_id) {
                        if matches!(sess.status, SessionStatus::Pending) {
                            sess.status = SessionStatus::Expired;
                        }
                        Some(status_to_poll_result(&sess.status))
                    } else {
                        None
                    }
                };
                if let Some(p) = poll {
                    emit_status_event(&app, &session_id, &p);
                }
                break;
            }
            res = listener.accept() => res,
        };
        let (mut stream, _) = match accept {
            Ok(v) => v,
            Err(_) => continue,
        };

        let mut buf = Vec::with_capacity(2048);
        let mut tmp = [0u8; 2048];
        let mut too_large = false;
        loop {
            let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut tmp)).await {
                Ok(Ok(n)) if n > 0 => n,
                _ => break,
            };
            if buf.len().saturating_add(n) > MAX_CALLBACK_BYTES {
                too_large = true;
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        if too_large {
            write_http_response(
                &mut stream,
                413,
                "Payload Too Large",
                "text/plain; charset=utf-8",
                b"Request too large",
            )
            .await;
            continue;
        }
        let head = String::from_utf8_lossy(&buf);
        let mut lines = head.split("\r\n");
        let first_line = lines.next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        if method != "GET" {
            write_http_response(
                &mut stream,
                405,
                "Method Not Allowed",
                "text/plain; charset=utf-8",
                b"Method Not Allowed",
            )
            .await;
            continue;
        }

        let host_ok = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("host"))
            .is_some_and(|(_, v)| v.trim().eq_ignore_ascii_case(&expected_host));
        if !host_ok {
            write_http_response(
                &mut stream,
                403,
                "Forbidden",
                "text/plain; charset=utf-8",
                b"Invalid Host header",
            )
            .await;
            continue;
        }

        let fake_url = format!("http://{expected_host}{target}");
        let Ok(parsed) = reqwest::Url::parse(&fake_url) else {
            write_http_response(
                &mut stream,
                400,
                "Bad Request",
                "text/plain; charset=utf-8",
                b"Bad Request",
            )
            .await;
            continue;
        };
        if parsed.path() != "/callback" {
            write_http_response(
                &mut stream,
                404,
                "Not Found",
                "text/plain; charset=utf-8",
                b"Not Found",
            )
            .await;
            continue;
        }

        let mut code = None;
        let mut state = None;
        let mut err = None;
        let mut err_desc = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => err = Some(v.into_owned()),
                "error_description" => err_desc = Some(v.into_owned()),
                _ => {}
            }
        }

        let provided_state = state.unwrap_or_default();
        if !crate::gateway_auth::constant_time_eq(
            provided_state.as_bytes(),
            expected_state.as_bytes(),
        ) {
            let html = callback_html(false, "授权校验失败", "state 参数不匹配，请返回 ModelSwitcher 重试。");
            write_http_response(
                &mut stream,
                400,
                "Bad Request",
                "text/html; charset=utf-8",
                &html,
            )
            .await;
            continue;
        }

        if let Some(e) = err {
            let detail = match err_desc {
                Some(d) if !d.trim().is_empty() => format!("{}：{}", e, d),
                _ => e,
            };
            let msg = format!("授权未完成（{}）", detail);
            let poll = {
                let mut st = sessions.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(sess) = st.sessions.get_mut(&session_id) {
                    sess.status = SessionStatus::Failed(msg.clone());
                    Some(status_to_poll_result(&sess.status))
                } else {
                    None
                }
            };
            if let Some(p) = poll {
                emit_status_event(&app, &session_id, &p);
            }
            let html = callback_html(false, "授权未完成", &escape_html(&msg));
            write_http_response(
                &mut stream,
                400,
                "Bad Request",
                "text/html; charset=utf-8",
                &html,
            )
            .await;
            break;
        }

        let Some(auth_code) = code.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            let html = callback_html(false, "授权失败", "回调中缺少授权码，请返回 ModelSwitcher 重试。");
            write_http_response(
                &mut stream,
                400,
                "Bad Request",
                "text/html; charset=utf-8",
                &html,
            )
            .await;
            continue;
        };

        let exchange_params = {
            let st = sessions.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = st.sessions.get(&session_id) else {
                break;
            };
            if !matches!(sess.status, SessionStatus::Pending) {
                break;
            }
            (
                sess.code_verifier.clone(),
                sess.nonce.clone(),
                sess.redirect_uri.clone(),
                sess.client_id.clone(),
                sess.endpoints.clone(),
            )
        };

        let (verifier, nonce, redirect_uri, client_id, endpoints) = exchange_params;
        let exchange_res = xai::exchange_code(
            &http_client,
            &endpoints,
            &client_id,
            &redirect_uri,
            &auth_code,
            &verifier,
            &nonce,
        )
        .await;

        let (ok, title, detail, poll_opt) = match exchange_res {
            Ok(bundle) => {
                let poll = {
                    let mut st = sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(sess) = st.sessions.get_mut(&session_id) {
                        sess.status = SessionStatus::Completed(Box::new(bundle));
                        Some(status_to_poll_result(&sess.status))
                    } else {
                        None
                    }
                };
                (
                    true,
                    "xAI 授权成功",
                    "已完成浏览器登录，请返回 ModelSwitcher 点击保存。".to_string(),
                    poll,
                )
            }
            Err(e) => {
                let poll = {
                    let mut st = sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(sess) = st.sessions.get_mut(&session_id) {
                        sess.status = SessionStatus::Failed(e.clone());
                        Some(status_to_poll_result(&sess.status))
                    } else {
                        None
                    }
                };
                (false, "xAI 授权失败", e, poll)
            }
        };

        if let Some(p) = poll_opt {
            emit_status_event(&app, &session_id, &p);
        }
        let html = callback_html(ok, title, &escape_html(&detail));
        let (status_code, phrase) = if ok { (200, "OK") } else { (400, "Bad Request") };
        write_http_response(
            &mut stream,
            status_code,
            phrase,
            "text/html; charset=utf-8",
            &html,
        )
        .await;
        break;
    }
}
