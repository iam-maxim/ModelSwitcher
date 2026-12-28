//! xAI OAuth 2.0 (Authorization Code + PKCE S256) protocol helpers.
//!
//! All URLs and form bodies are constructed via `reqwest::Url` / `serde` /
//! reqwest `.form(...)`, never string concatenation. Uses a regular
//! `modelswitcher/1.0` User-Agent (never spoofs official CLI fingerprints).

use crate::model::OAuthCredentialBundle;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::RngCore;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::Duration;

pub const XAI_ISSUER: &str = "https://auth.x.ai";
pub const XAI_DISCOVERY_URL: &str = "https://auth.x.ai/.well-known/openid-configuration";
pub const XAI_AUTH_ENDPOINT: &str = "https://auth.x.ai/oauth2/authorize";
pub const XAI_TOKEN_ENDPOINT: &str = "https://auth.x.ai/oauth2/token";
pub const XAI_USERINFO_ENDPOINT: &str = "https://auth.x.ai/oauth2/userinfo";
pub const XAI_DEFAULT_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
pub const XAI_DEFAULT_REDIRECT_PORT: u16 = 56121;
pub const XAI_DEFAULT_SCOPE: &str =
    "openid profile email offline_access grok-cli:access api:access";
pub const LOGIN_TIMEOUT_SECS: u64 = 300;
pub const XAI_OAUTH_OVERRIDES_KEY: &str = "xaiOAuthOverrides";
const USER_AGENT: &str = "modelswitcher/1.0";

/// Local-only override settings (never cloud-synced).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XaiOAuthOverrides {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub redirect_port: Option<u16>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub extra_auth_params: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XaiEndpoints {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: Option<String>,
}

impl Default for XaiEndpoints {
    fn default() -> Self {
        Self {
            issuer: XAI_ISSUER.to_string(),
            authorization_endpoint: XAI_AUTH_ENDPOINT.to_string(),
            token_endpoint: XAI_TOKEN_ENDPOINT.to_string(),
            userinfo_endpoint: Some(XAI_USERINFO_ENDPOINT.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedXaiConfig {
    pub endpoints: XaiEndpoints,
    pub client_id: String,
    pub redirect_port: u16,
    pub scope: String,
    pub extra_auth_params: BTreeMap<String, String>,
}

impl ResolvedXaiConfig {
    pub fn from_overrides(
        overrides: Option<&XaiOAuthOverrides>,
        endpoints: XaiEndpoints,
    ) -> Self {
        let client_id = overrides
            .and_then(|o| o.client_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(XAI_DEFAULT_CLIENT_ID)
            .to_string();
        let redirect_port = overrides
            .and_then(|o| o.redirect_port)
            .filter(|p| *p >= 1024)
            .unwrap_or(XAI_DEFAULT_REDIRECT_PORT);
        let scope = overrides
            .and_then(|o| o.scope.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(XAI_DEFAULT_SCOPE)
            .to_string();
        let extra_auth_params = overrides
            .map(|o| o.extra_auth_params.clone())
            .unwrap_or_default();
        Self {
            endpoints,
            client_id,
            redirect_port,
            scope,
            extra_auth_params,
        }
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.redirect_port)
    }
}

pub fn load_overrides_from_db(raw: &str) -> XaiOAuthOverrides {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return XaiOAuthOverrides::default();
    }
    serde_json::from_str(trimmed).unwrap_or_default()
}

pub fn generate_random_b64url(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn pkce_code_challenge_s256(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

fn is_allowed_xai_endpoint(raw: &str, allow_http_loopback: bool) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_low = host.trim_end_matches('.').to_ascii_lowercase();
    if allow_http_loopback && url.scheme() == "http" && host_low == "127.0.0.1" {
        return true;
    }
    if url.scheme() != "https" {
        return false;
    }
    host_low == "auth.x.ai" || host_low.ends_with(".x.ai")
}

/// Validate an OIDC discovery document before trusting any endpoint URL.
/// Rejects issuer mismatch, non-HTTPS URLs, credential-bearing URLs, and
/// hosts outside `auth.x.ai` / `*.x.ai`.
pub fn validate_discovery_doc(
    doc: &Value,
    expected_issuer: &str,
    allow_http_loopback: bool,
) -> Result<XaiEndpoints, String> {
    let issuer = doc
        .get("issuer")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if issuer.trim_end_matches('/') != expected_issuer.trim_end_matches('/') {
        return Err("Discovery issuer 不匹配".to_string());
    }
    let auth_ep = doc
        .get("authorization_endpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !is_allowed_xai_endpoint(auth_ep, allow_http_loopback) {
        return Err("Discovery authorization_endpoint 校验失败".to_string());
    }
    let token_ep = doc
        .get("token_endpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !is_allowed_xai_endpoint(token_ep, allow_http_loopback) {
        return Err("Discovery token_endpoint 校验失败".to_string());
    }
    let userinfo_ep = match doc.get("userinfo_endpoint").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => {
            if !is_allowed_xai_endpoint(raw, allow_http_loopback) {
                return Err("Discovery userinfo_endpoint 校验失败".to_string());
            }
            Some(raw.trim().to_string())
        }
        _ => None,
    };

    if doc
        .get("require_pushed_authorization_requests")
        .and_then(Value::as_bool)
        == Some(true)
    {
        crate::logger::warn(
            "modelswitcher.oauth",
            "检测到 xAI Discovery 启用 require_pushed_authorization_requests（协议漂移预警）",
        );
    }

    Ok(XaiEndpoints {
        issuer: expected_issuer.to_string(),
        authorization_endpoint: auth_ep.to_string(),
        token_endpoint: token_ep.to_string(),
        userinfo_endpoint: userinfo_ep,
    })
}

pub async fn fetch_discovery_or_fallback(client: &reqwest::Client) -> XaiEndpoints {
    let req = client
        .get(XAI_DISCOVERY_URL)
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(6));
    let Ok(resp) = req.send().await else {
        crate::logger::warn(
            "modelswitcher.oauth",
            "获取 xAI Discovery 失败，回退内置常量",
        );
        return XaiEndpoints::default();
    };
    if !resp.status().is_success() {
        crate::logger::warn(
            "modelswitcher.oauth",
            &format!(
                "获取 xAI Discovery 返回 HTTP {}，回退内置常量",
                resp.status().as_u16()
            ),
        );
        return XaiEndpoints::default();
    }
    let Ok(doc) = resp.json::<Value>().await else {
        crate::logger::warn(
            "modelswitcher.oauth",
            "解析 xAI Discovery JSON 失败，回退内置常量",
        );
        return XaiEndpoints::default();
    };
    match validate_discovery_doc(&doc, XAI_ISSUER, false) {
        Ok(eps) => eps,
        Err(reason) => {
            crate::logger::warn(
                "modelswitcher.oauth",
                &format!("xAI Discovery 安全校验未通过（{}），回退内置常量", reason),
            );
            XaiEndpoints::default()
        }
    }
}

pub fn build_authorize_url(
    cfg: &ResolvedXaiConfig,
    state: &str,
    nonce: &str,
    code_challenge: &str,
) -> Result<String, String> {
    let mut params: Vec<(String, String)> = vec![
        ("response_type".into(), "code".into()),
        ("client_id".into(), cfg.client_id.clone()),
        ("redirect_uri".into(), cfg.redirect_uri()),
        ("scope".into(), cfg.scope.clone()),
        ("state".into(), state.to_string()),
        ("nonce".into(), nonce.to_string()),
        ("code_challenge".into(), code_challenge.to_string()),
        ("code_challenge_method".into(), "S256".into()),
    ];
    for (k, v) in &cfg.extra_auth_params {
        let key = k.trim();
        if !key.is_empty() && !params.iter().any(|(ek, _)| ek == key) {
            params.push((key.to_string(), v.clone()));
        }
    }
    let url = Url::parse_with_params(&cfg.endpoints.authorization_endpoint, &params)
        .map_err(|e| format!("构造授权 URL 失败: {}", e))?;
    Ok(url.to_string())
}

/// Decode only the middle payload segment of a JWT for display claims and nonce check.
pub fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64.trim()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Proactive refresh skew window: clamp(ttl * 20%, 300s, 3600s).
pub fn refresh_skew_ms(obtained_at_ms: i64, expires_at_ms: i64) -> i64 {
    let ttl_ms = expires_at_ms.saturating_sub(obtained_at_ms);
    if ttl_ms <= 0 {
        return 300_000;
    }
    let twenty_pct = (ttl_ms as f64 * 0.20) as i64;
    twenty_pct.clamp(300_000, 3_600_000)
}

#[derive(Debug, Clone)]
pub struct TokenEndpointError {
    pub terminal: bool,
    pub message: String,
    pub oauth_error_code: String,
}

fn parse_token_error(status: u16, body: &str) -> TokenEndpointError {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|v| v.get("error").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    let desc = parsed
        .as_ref()
        .and_then(|v| {
            v.get("error_description")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .trim()
        .to_string();
    let terminal = matches!(
        code.as_str(),
        "invalid_grant" | "unauthorized_client" | "invalid_client" | "access_denied"
    );
    let message = if status == 403 {
        "当前 xAI 账号可能未开放该 OAuth 权限，请确认订阅档位或通过自定义 Provider 使用 API Key".to_string()
    } else if !code.is_empty() && !desc.is_empty() {
        format!("OAuth 令牌接口错误（{}）：{}", code, desc)
    } else if !code.is_empty() {
        format!("OAuth 令牌接口错误（{}，HTTP {}）", code, status)
    } else {
        format!("OAuth 令牌接口返回 HTTP {}", status)
    };
    TokenEndpointError {
        terminal,
        message,
        oauth_error_code: code,
    }
}

#[derive(Deserialize)]
struct TokenResponseBody {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    id_token: String,
    #[serde(default)]
    token_type: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    expires_in: Option<i64>,
}

async fn fetch_userinfo_display(
    client: &reqwest::Client,
    userinfo_endpoint: Option<&str>,
    access_token: &str,
) -> (String, String, String) {
    let Some(ep) = userinfo_endpoint.filter(|s| !s.trim().is_empty()) else {
        return (String::new(), String::new(), String::new());
    };
    let Ok(resp) = client
        .get(ep)
        .bearer_auth(access_token)
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    else {
        return (String::new(), String::new(), String::new());
    };
    if !resp.status().is_success() {
        return (String::new(), String::new(), String::new());
    }
    let Ok(doc) = resp.json::<Value>().await else {
        return (String::new(), String::new(), String::new());
    };
    let sub = doc
        .get("sub")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let email = doc
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let name = doc
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    (sub, email, name)
}

pub async fn exchange_code(
    client: &reqwest::Client,
    endpoints: &XaiEndpoints,
    client_id: &str,
    redirect_uri: &str,
    code: &str,
    code_verifier: &str,
    expected_nonce: &str,
) -> Result<OAuthCredentialBundle, String> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("code_verifier", code_verifier),
    ];
    let resp = client
        .post(&endpoints.token_endpoint)
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .form(&form)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("兑换 OAuth 令牌网络失败: {}", e.without_url()))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("读取 OAuth 令牌响应失败: {}", e.without_url()))?;
    if !status.is_success() {
        return Err(parse_token_error(status.as_u16(), &body).message);
    }
    let parsed: TokenResponseBody =
        serde_json::from_str(&body).map_err(|_| "解析 OAuth 令牌响应 JSON 失败".to_string())?;
    if parsed.access_token.trim().is_empty() {
        return Err("OAuth 令牌响应缺少 access_token".to_string());
    }

    let mut account_sub = String::new();
    let mut account_email = String::new();
    let mut account_name = String::new();
    if !parsed.id_token.trim().is_empty() {
        if let Some(claims) = decode_jwt_payload(&parsed.id_token) {
            if let Some(id_nonce) = claims.get("nonce").and_then(Value::as_str) {
                if !expected_nonce.is_empty()
                    && !crate::gateway_auth::constant_time_eq(
                        id_nonce.as_bytes(),
                        expected_nonce.as_bytes(),
                    )
                {
                    return Err("id_token nonce 校验失败，已拒绝本次登录".to_string());
                }
            }
            account_sub = claims
                .get("sub")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            account_email = claims
                .get("email")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            account_name = claims
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
        }
    }

    if account_email.is_empty() || account_name.is_empty() {
        let (ui_sub, ui_email, ui_name) = fetch_userinfo_display(
            client,
            endpoints.userinfo_endpoint.as_deref(),
            &parsed.access_token,
        )
        .await;
        if account_sub.is_empty() {
            account_sub = ui_sub;
        }
        if account_email.is_empty() {
            account_email = ui_email;
        }
        if account_name.is_empty() {
            account_name = ui_name;
        }
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_in_secs = parsed.expires_in.unwrap_or(3600).max(60);
    let expires_at_ms = now_ms.saturating_add(expires_in_secs.saturating_mul(1000));

    Ok(OAuthCredentialBundle {
        issuer: endpoints.issuer.clone(),
        access_token: parsed.access_token.trim().to_string(),
        refresh_token: parsed.refresh_token.trim().to_string(),
        id_token: parsed.id_token.trim().to_string(),
        token_type: if parsed.token_type.trim().is_empty() {
            "Bearer".to_string()
        } else {
            parsed.token_type.trim().to_string()
        },
        scope: parsed.scope.trim().to_string(),
        expires_at_ms,
        obtained_at_ms: now_ms,
        last_refresh_at_ms: now_ms,
        account_sub,
        account_email,
        account_name,
        subscription_tier: String::new(),
        quarantined: false,
        last_error: String::new(),
        consecutive_invalid_grant: 0,
        last_rate_limited_at_ms: 0,
    })
}

pub async fn refresh_access_token(
    client: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    current: &OAuthCredentialBundle,
) -> Result<OAuthCredentialBundle, TokenEndpointError> {
    if current.refresh_token.trim().is_empty() {
        return Err(TokenEndpointError {
            terminal: true,
            message: "缺少 refresh_token，请重新登录".to_string(),
            oauth_error_code: "missing_refresh_token".to_string(),
        });
    }
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", current.refresh_token.as_str()),
        ("client_id", client_id),
    ];
    let resp = client
        .post(token_endpoint)
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .form(&form)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| TokenEndpointError {
            terminal: false,
            message: format!("刷新 OAuth 令牌网络失败: {}", e.without_url()),
            oauth_error_code: String::new(),
        })?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| TokenEndpointError {
        terminal: false,
        message: format!("读取 OAuth 刷新响应失败: {}", e.without_url()),
        oauth_error_code: String::new(),
    })?;
    if !status.is_success() {
        return Err(parse_token_error(status.as_u16(), &body));
    }
    let parsed: TokenResponseBody =
        serde_json::from_str(&body).map_err(|_| TokenEndpointError {
            terminal: false,
            message: "解析 OAuth 刷新响应 JSON 失败".to_string(),
            oauth_error_code: String::new(),
        })?;
    if parsed.access_token.trim().is_empty() {
        return Err(TokenEndpointError {
            terminal: false,
            message: "OAuth 刷新响应缺少 access_token".to_string(),
            oauth_error_code: String::new(),
        });
    }

    let now_ms = chrono::Utc::now().timestamp_millis();
    let expires_in_secs = parsed.expires_in.unwrap_or(3600).max(60);
    let mut updated = current.clone();
    updated.access_token = parsed.access_token.trim().to_string();
    if !parsed.refresh_token.trim().is_empty() {
        updated.refresh_token = parsed.refresh_token.trim().to_string();
    }
    if !parsed.id_token.trim().is_empty() {
        updated.id_token = parsed.id_token.trim().to_string();
    }
    if !parsed.token_type.trim().is_empty() {
        updated.token_type = parsed.token_type.trim().to_string();
    }
    if !parsed.scope.trim().is_empty() {
        updated.scope = parsed.scope.trim().to_string();
    }
    updated.obtained_at_ms = now_ms;
    updated.last_refresh_at_ms = now_ms;
    updated.expires_at_ms = now_ms.saturating_add(expires_in_secs.saturating_mul(1000));
    updated.quarantined = false;
    updated.last_error.clear();
    updated.consecutive_invalid_grant = 0;
    Ok(updated)
}

pub fn parse_manual_code_or_url(
    input: &str,
    expected_state: &str,
) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("请输入授权码或完整回调 URL".to_string());
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).map_err(|_| "回调 URL 格式无效".to_string())?;
        let mut code = None;
        let mut state = None;
        let mut err = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => err = Some(v.into_owned()),
                _ => {}
            }
        }
        if let Some(e) = err {
            return Err(format!("授权未通过：{}", e));
        }
        let provided_state = state.ok_or_else(|| "回调 URL 缺少 state 参数".to_string())?;
        if !crate::gateway_auth::constant_time_eq(
            provided_state.as_bytes(),
            expected_state.as_bytes(),
        ) {
            return Err("回调 URL 的 state 校验失败".to_string());
        }
        let code_val = code
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "回调 URL 缺少 code 参数".to_string())?;
        return Ok(code_val);
    }
    Ok(trimmed.to_string())
}
