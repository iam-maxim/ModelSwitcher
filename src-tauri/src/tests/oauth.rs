//! Offline tests for xAI OAuth 2.0 (PKCE, Discovery validation, loopback
//! callback, port-in-use guard, manual paste, encryption & cloud sync
//! isolation, single-flight refresh, quarantine, gateway retry/403/429,
//! direct-mode blocking, and snapshot redaction).

use crate::agents;
use crate::cloud_sync::payload::export_local_payload_with_dirs;
use crate::gateway::http::ParsedHttpRequest;
use crate::gateway::pipeline::handle_request;
use crate::model::{
    AgentBinding, AgentConfigPlan, AuthMode, ModelSpec, OAuthCredentialBundle, QuotaMode,
    SubscriptionAccount,
};
use crate::oauth::xai::{
    build_authorize_url, pkce_code_challenge_s256, validate_discovery_doc, ResolvedXaiConfig,
    XaiEndpoints, XaiOAuthOverrides,
};
use crate::snapshot::{provider_catalog_model, subscriptions_model};
use crate::state::AppInner;
use crate::storage::Db;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn sample_bundle(access: &str, refresh: &str, expires_in_ms: i64) -> OAuthCredentialBundle {
    let now = chrono::Utc::now().timestamp_millis();
    OAuthCredentialBundle {
        issuer: "https://auth.x.ai".into(),
        access_token: access.into(),
        refresh_token: refresh.into(),
        id_token: String::new(),
        token_type: "Bearer".into(),
        scope: "openid profile email offline_access".into(),
        expires_at_ms: now + expires_in_ms,
        obtained_at_ms: now,
        last_refresh_at_ms: now,
        account_sub: "user_1234567890".into(),
        account_email: "dev@example.com".into(),
        account_name: "Dev User".into(),
        subscription_tier: String::new(),
        quarantined: false,
        last_error: String::new(),
        consecutive_invalid_grant: 0,
        last_rate_limited_at_ms: 0,
    }
}

fn make_jwt_with_nonce(nonce: &str, email: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256","typ":"JWT"}"#);
    let payload_json = serde_json::to_vec(&json!({
        "sub": "sub_abc123456789",
        "email": email,
        "name": "Test User",
        "nonce": nonce,
    }))
    .unwrap();
    let payload = URL_SAFE_NO_PAD.encode(payload_json);
    format!("{header}.{payload}.sig")
}

async fn read_http_req(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let mut expected_len = None;
    loop {
        let n = match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            stream.read(&mut tmp),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => n,
            _ => break,
        };
        buf.extend_from_slice(&tmp[..n]);
        if expected_len.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]);
                let cl = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                expected_len = Some(pos + 4 + cl);
            }
        }
        if let Some(need) = expected_len {
            if buf.len() >= need {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

async fn send_raw_http(addr: std::net::SocketAddr, req: &str) -> String {
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(req.as_bytes()).await.unwrap();
    let _ = client.flush().await;
    let mut out = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), client.read_to_end(&mut out))
        .await;
    String::from_utf8_lossy(&out).to_string()
}

fn free_ephemeral_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn pkce_and_discovery_validation_enforce_security() {
    let challenge = pkce_code_challenge_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
    assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");

    let valid = json!({
        "issuer": "https://auth.x.ai",
        "authorization_endpoint": "https://auth.x.ai/oauth2/authorize",
        "token_endpoint": "https://auth.x.ai/oauth2/token",
        "userinfo_endpoint": "https://auth.x.ai/oauth2/userinfo"
    });
    assert!(validate_discovery_doc(&valid, "https://auth.x.ai", false).is_ok());

    let bad_issuer = json!({
        "issuer": "https://evil.example",
        "authorization_endpoint": "https://auth.x.ai/oauth2/authorize",
        "token_endpoint": "https://auth.x.ai/oauth2/token"
    });
    assert!(validate_discovery_doc(&bad_issuer, "https://auth.x.ai", false).is_err());

    let bad_http = json!({
        "issuer": "https://auth.x.ai",
        "authorization_endpoint": "http://auth.x.ai/oauth2/authorize",
        "token_endpoint": "https://auth.x.ai/oauth2/token"
    });
    assert!(validate_discovery_doc(&bad_http, "https://auth.x.ai", false).is_err());

    let bad_host = json!({
        "issuer": "https://auth.x.ai",
        "authorization_endpoint": "https://auth.x.ai.evil.com/oauth2/authorize",
        "token_endpoint": "https://auth.x.ai/oauth2/token"
    });
    assert!(validate_discovery_doc(&bad_host, "https://auth.x.ai", false).is_err());

    let cfg = ResolvedXaiConfig::from_overrides(None, XaiEndpoints::default());
    let url = build_authorize_url(&cfg, "st1", "nc1", "ch1").unwrap();
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=st1"));
    assert!(url.contains("nonce=nc1"));
}

#[tokio::test]
async fn port_in_use_never_opens_browser() {
    let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = busy.local_addr().unwrap().port();
    let app = AppInner::new_in_memory(vec![], vec![]);
    app.oauth.set_test_override(
        XaiEndpoints::default(),
        XaiOAuthOverrides {
            redirect_port: Some(port),
            ..Default::default()
        },
    );
    let opened = Arc::new(AtomicBool::new(false));
    let opened_flag = opened.clone();
    let res = app
        .oauth
        .start_xai_login(app.clone(), None, move |_| {
            opened_flag.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
    assert!(!res.loopback_listening);
    assert!(res.session_id.is_empty());
    assert!(res.error.unwrap_or_default().contains("已被占用"));
    assert!(!opened.load(Ordering::SeqCst));
    drop(busy);
}

#[tokio::test]
async fn loopback_validates_host_favicon_state_and_exchanges_token_without_leaking_html() {
    let mock_token_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_token_listener.local_addr().unwrap();
    let expected_nonce_slot = Arc::new(std::sync::Mutex::new(String::new()));
    let nonce_for_srv = expected_nonce_slot.clone();
    let token_srv = tokio::spawn(async move {
        let (mut sock, _) = mock_token_listener.accept().await.unwrap();
        let req = read_http_req(&mut sock).await;
        assert!(req.contains("grant_type=authorization_code"));
        let nonce = nonce_for_srv.lock().unwrap().clone();
        let body = serde_json::to_string(&json!({
            "access_token": "tok-super-secret-access",
            "refresh_token": "tok-super-secret-refresh",
            "id_token": make_jwt_with_nonce(&nonce, "alice@x.ai"),
            "expires_in": 3600
        }))
        .unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let cb_port = free_ephemeral_port();
    let cb_addr: std::net::SocketAddr = format!("127.0.0.1:{cb_port}").parse().unwrap();
    let app = AppInner::new_in_memory(vec![], vec![]);
    app.oauth.set_test_override(
        XaiEndpoints {
            issuer: "http://127.0.0.1".into(),
            authorization_endpoint: format!("http://{mock_addr}/authorize"),
            token_endpoint: format!("http://{mock_addr}/token"),
            userinfo_endpoint: None,
        },
        XaiOAuthOverrides {
            redirect_port: Some(cb_port),
            ..Default::default()
        },
    );

    let start = app
        .oauth
        .start_xai_login(app.clone(), None, |_| Ok(()))
        .await;
    assert!(start.loopback_listening);
    let parsed_auth = reqwest::Url::parse(&start.auth_url).unwrap();
    let state = parsed_auth
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let nonce = parsed_auth
        .query_pairs()
        .find(|(k, _)| k == "nonce")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    *expected_nonce_slot.lock().unwrap() = nonce;

    // Bad Host rejected (403)
    let bad_host = send_raw_http(
        cb_addr,
        "GET /callback?code=abc&state=bad HTTP/1.1\r\nHost: evil.example\r\n\r\n",
    )
    .await;
    assert!(bad_host.starts_with("HTTP/1.1 403"));

    // /favicon.ico returns 404 and does not abort listener
    let fav = send_raw_http(
        cb_addr,
        &format!("GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1:{cb_port}\r\n\r\n"),
    )
    .await;
    assert!(fav.starts_with("HTTP/1.1 404"));

    // Bad state rejected (400)
    let bad_state = send_raw_http(
        cb_addr,
        &format!(
            "GET /callback?code=abc&state=wrong HTTP/1.1\r\nHost: 127.0.0.1:{cb_port}\r\n\r\n"
        ),
    )
    .await;
    assert!(bad_state.starts_with("HTTP/1.1 400"));

    // Valid callback succeeds and HTML leaks no token or auth code
    let ok = send_raw_http(
        cb_addr,
        &format!(
            "GET /callback?code=secret-auth-code&state={state} HTTP/1.1\r\nHost: 127.0.0.1:{cb_port}\r\n\r\n"
        ),
    )
    .await;
    assert!(ok.starts_with("HTTP/1.1 200"));
    assert!(!ok.contains("tok-super-secret-access"));
    assert!(!ok.contains("tok-super-secret-refresh"));
    assert!(!ok.contains("secret-auth-code"));
    token_srv.await.unwrap();

    let poll = app.oauth.poll_xai_login(&start.session_id);
    assert_eq!(poll.status, "completed");
    assert_eq!(
        poll.account_summary.unwrap().account_email,
        "alice@x.ai"
    );

    let bundle = app.oauth.take_completed_bundle(&start.session_id).unwrap();
    assert_eq!(bundle.access_token, "tok-super-secret-access");
}

#[tokio::test]
async fn id_token_nonce_mismatch_rejects_login() {
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let (mut sock, _) = mock_listener.accept().await.unwrap();
        let _ = read_http_req(&mut sock).await;
        let body = serde_json::to_string(&json!({
            "access_token": "tok-x",
            "id_token": make_jwt_with_nonce("wrong-nonce", "bob@x.ai"),
            "expires_in": 3600
        }))
        .unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let cb_port = free_ephemeral_port();
    let app = AppInner::new_in_memory(vec![], vec![]);
    app.oauth.set_test_override(
        XaiEndpoints {
            issuer: "http://127.0.0.1".into(),
            authorization_endpoint: format!("http://{mock_addr}/authorize"),
            token_endpoint: format!("http://{mock_addr}/token"),
            userinfo_endpoint: None,
        },
        XaiOAuthOverrides {
            redirect_port: Some(cb_port),
            ..Default::default()
        },
    );
    let start = app
        .oauth
        .start_xai_login(app.clone(), None, |_| Ok(()))
        .await;
    let poll = app
        .oauth
        .submit_manual_code(&app, &start.session_id, "code-123")
        .await;
    srv.await.unwrap();
    assert_eq!(poll.status, "failed");
    assert!(poll.error.unwrap_or_default().contains("nonce"));
}

#[tokio::test]
async fn manual_url_requires_matching_state() {
    let cb_port = free_ephemeral_port();
    let app = AppInner::new_in_memory(vec![], vec![]);
    app.oauth.set_test_override(
        XaiEndpoints::default(),
        XaiOAuthOverrides {
            redirect_port: Some(cb_port),
            ..Default::default()
        },
    );
    let start = app
        .oauth
        .start_xai_login(app.clone(), None, |_| Ok(()))
        .await;
    let res = app
        .oauth
        .submit_manual_code(
            &app,
            &start.session_id,
            &format!("http://127.0.0.1:{cb_port}/callback?code=abc&state=badstate"),
        )
        .await;
    assert_eq!(res.status, "pending");
    assert!(res.error.unwrap_or_default().contains("state"));
    app.oauth.cancel_xai_login(&start.session_id);
}

#[test]
fn storage_encrypts_oauth_and_keeps_api_key_empty_and_cloud_isolated() {
    let base = std::env::temp_dir().join(format!("ms_oauth_store_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&base).unwrap();
    let skills = base.join("skills");
    let plugins = base.join("plugins");
    let db_path = base.join("data.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let db = Db::init_from_connection(conn).unwrap();

    let sub = SubscriptionAccount {
        id: "xai_oauth_1".into(),
        provider_id: "xai-oauth".into(),
        name: "My xAI".into(),
        auth_type: AuthMode::OAuth,
        endpoint: "https://api.x.ai/v1".into(),
        api_key: "should-never-be-saved".into(),
        oauth_credential: Some(sample_bundle("secret-acc-1", "secret-ref-1", 3_600_000)),
        quota_mode: QuotaMode::None,
        models: vec![ModelSpec::new("grok-3", 131, 16, &["text"], &[])],
        ..Default::default()
    };
    db.save_subscription(&sub).unwrap();

    // Raw DB check: api_key_enc is empty, oauth_state_enc is enc:v2:
    let (raw_api, raw_oauth) = db.raw_secret_columns("xai_oauth_1").unwrap();
    assert!(raw_api.is_empty());
    assert!(raw_oauth.starts_with("enc:v2:"));
    assert!(!raw_oauth.contains("secret-acc-1"));

    // Cloud sync export must never contain OAuth tokens.
    let app = AppInner::new_at_path(&db_path);
    let (payload, _) = export_local_payload_with_dirs(&app, "dev-1", &skills, &plugins).unwrap();
    let exported_json = serde_json::to_string(&payload).unwrap();
    assert!(!exported_json.contains("secret-acc-1"));
    assert!(!exported_json.contains("secret-ref-1"));

    // Cloud sync download preserves local oauth_state_enc by (id, provider_id).
    {
        let db_lock = app.db.lock().unwrap();
        db_lock
            .apply_cloud_sync_snapshot(
                &payload.subscriptions,
                &[],
                &[],
                &[],
                &Default::default(),
                &[],
            )
            .unwrap();
        let reloaded = db_lock.load_subscriptions().unwrap();
        assert_eq!(reloaded[0].bearer_token(), "secret-acc-1");
        assert!(reloaded[0].api_key.is_empty());
    }

    // Corrupt ciphertext sets oauth_unavailable, preserves raw value, and aborts cloud export.
    {
        let db_lock = app.db.lock().unwrap();
        db_lock
            .set_raw_oauth_state_enc("xai_oauth_1", "enc:v2:000000000000000000000000:AAAA")
            .unwrap();
        let loaded = db_lock.load_subscriptions().unwrap();
        assert!(loaded[0].oauth_unavailable);
        assert!(!loaded[0].has_usable_credential());
        // Saving with oauth_unavailable=true and None must preserve ciphertext.
        db_lock.save_subscription(&loaded[0]).unwrap();
        let (_, kept_enc) = db_lock.raw_secret_columns("xai_oauth_1").unwrap();
        assert_eq!(kept_enc, "enc:v2:000000000000000000000000:AAAA");
    }
    assert!(export_local_payload_with_dirs(&app, "dev-1", &skills, &plugins).is_err());

    // Logout clears local ciphertext.
    app.persist_oauth_bundle_local("xai_oauth_1", None).unwrap();
    let (_, after_logout) = app.db.lock().unwrap().raw_secret_columns("xai_oauth_1").unwrap();
    assert!(after_logout.is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn single_flight_refresh_rotation_and_invalid_grant_quarantine() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let srv = tokio::spawn(async move {
        // First request rotates token; second and third fail with invalid_grant.
        for i in 0..3 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let _ = read_http_req(&mut sock).await;
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let (status, body) = if i == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                (
                    200,
                    json!({
                        "access_token": "new-acc",
                        "refresh_token": "new-ref",
                        "expires_in": 3600
                    })
                    .to_string(),
                )
            } else {
                (
                    400,
                    json!({"error": "invalid_grant", "error_description": "revoked"}).to_string(),
                )
            };
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    // Expiring soon (within skew window)
    let sub = SubscriptionAccount {
        id: "xai_sf".into(),
        provider_id: "xai-oauth".into(),
        name: "SF".into(),
        auth_type: AuthMode::OAuth,
        endpoint: "https://api.x.ai/v1".into(),
        oauth_credential: Some(sample_bundle("old-acc", "old-ref", 60_000)),
        quota_mode: QuotaMode::None,
        ..Default::default()
    };
    let app = AppInner::new_in_memory(vec![sub.clone()], vec![]);
    app.db.lock().unwrap().save_subscription(&sub).unwrap();
    app.oauth.set_test_override(
        XaiEndpoints {
            issuer: "http://127.0.0.1".into(),
            authorization_endpoint: format!("http://{addr}/authorize"),
            token_endpoint: format!("http://{addr}/token"),
            userinfo_endpoint: None,
        },
        XaiOAuthOverrides::default(),
    );

    let (r1, r2, r3) = tokio::join!(
        app.oauth.ensure_valid_token_for_inner(&app, "xai_sf", false),
        app.oauth.ensure_valid_token_for_inner(&app, "xai_sf", false),
        app.oauth.ensure_valid_token_for_inner(&app, "xai_sf", false),
    );
    assert_eq!(r1.unwrap(), "new-acc");
    assert_eq!(r2.unwrap(), "new-acc");
    assert_eq!(r3.unwrap(), "new-acc");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "single-flight must hit token endpoint once");
    assert_eq!(
        app.find_sub("xai_sf").unwrap().oauth_credential.unwrap().refresh_token,
        "new-ref"
    );

    // First invalid_grant quarantines the subscription.
    let err1 = app
        .oauth
        .ensure_valid_token_for_inner(&app, "xai_sf", true)
        .await;
    assert!(err1.is_err());
    let after1 = app.find_sub("xai_sf").unwrap().oauth_credential.unwrap();
    assert!(after1.quarantined);
    assert_eq!(after1.consecutive_invalid_grant, 1);

    // Simulate re-trigger with previous invalid_grant count -> multi-client hint.
    let mut again = after1;
    again.quarantined = false;
    app.persist_oauth_bundle_local("xai_sf", Some(again)).unwrap();
    let err2 = app
        .oauth
        .ensure_valid_token_for_inner(&app, "xai_sf", true)
        .await
        .unwrap_err();
    assert!(err2.contains("其他客户端"), "got: {err2}");
    srv.await.unwrap();
}

#[tokio::test]
async fn gateway_retries_once_on_401_handles_403_and_passes_retry_after_on_429() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = upstream.local_addr().unwrap();
    let up_hits = Arc::new(AtomicUsize::new(0));
    let up_hits_srv = up_hits.clone();
    let up_srv = tokio::spawn(async move {
        // Call 1: 401; Call 2 (retry): 200; Call 3: 403; Call 4: 429 with Retry-After
        let cases = [
            (401, None, r#"{"error":{"message":"expired"}}"#),
            (200, None, r#"{"id":"c1","object":"chat.completion","choices":[]}"#),
            (403, None, r#"{"error":{"message":"forbidden"}}"#),
            (429, Some("42"), r#"{"error":{"message":"rate limited"}}"#),
        ];
        for (code, retry_after, body) in cases {
            let (mut sock, _) = upstream.accept().await.unwrap();
            let req = read_http_req(&mut sock).await;
            let idx = up_hits_srv.fetch_add(1, Ordering::SeqCst);
            if idx == 1 {
                assert!(req.to_ascii_lowercase().contains("authorization: bearer refreshed-tok"));
            }
            let ra = retry_after
                .map(|v| format!("Retry-After: {v}\r\n"))
                .unwrap_or_default();
            let resp = format!(
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\n{ra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let tok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tok_addr = tok_listener.local_addr().unwrap();
    let tok_srv = tokio::spawn(async move {
        let (mut sock, _) = tok_listener.accept().await.unwrap();
        let _ = read_http_req(&mut sock).await;
        let body = json!({
            "access_token": "refreshed-tok",
            "expires_in": 3600
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let sub = SubscriptionAccount {
        id: "xai_gw".into(),
        provider_id: "xai-oauth".into(),
        name: "GW OAuth".into(),
        auth_type: AuthMode::OAuth,
        endpoint: format!("http://{up_addr}/v1"),
        oauth_credential: Some(sample_bundle("stale-tok", "rt-1", 3_600_000)),
        quota_mode: QuotaMode::None,
        models: vec![ModelSpec::new("grok-3", 131, 16, &["text"], &[])],
        ..Default::default()
    };
    let plan = AgentConfigPlan {
        agent_id: "opencode".into(),
        enabled: true,
        route_mode: "proxy".into(),
        gateway_port: 18080,
        bindings: vec![AgentBinding {
            sub_id: "xai_gw".into(),
            model_id: "grok-3".into(),
        }],
        default_binding: AgentBinding {
            sub_id: "xai_gw".into(),
            model_id: "grok-3".into(),
        },
        lock_auxiliary_model: false,
        env: Default::default(),
        thinking_auto_map: true,
        thinking_level_mappings: Default::default(),
    };
    let app = AppInner::new_in_memory(vec![sub.clone()], vec![plan]);
    app.db.lock().unwrap().save_subscription(&sub).unwrap();
    app.oauth.set_test_override(
        XaiEndpoints {
            issuer: "http://127.0.0.1".into(),
            authorization_endpoint: format!("http://{tok_addr}/authorize"),
            token_endpoint: format!("http://{tok_addr}/token"),
            userinfo_endpoint: None,
        },
        XaiOAuthOverrides::default(),
    );

    async fn call_gw(app: &Arc<AppInner>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client_fut = async {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut out = Vec::new();
            let _ = c.read_to_end(&mut out).await;
            String::from_utf8_lossy(&out).to_string()
        };
        let server_fut = async {
            let (sock, _) = listener.accept().await.unwrap();
            let req = ParsedHttpRequest {
                method: "POST".into(),
                path: "/route/opencode/v1/chat/completions".into(),
                headers: vec![],
                body: serde_json::to_vec(&json!({"model": "grok-3", "messages": []})).unwrap(),
                host: Some("127.0.0.1:18080".into()),
                origin: None,
                content_type: Some("application/json".into()),
                auth_token: None,
            };
            handle_request(
                sock,
                req,
                app.clone(),
                app.models_dev.clone(),
                app.gateway.http_client.clone(),
            )
            .await;
        };
        let (out, _) = tokio::join!(client_fut, server_fut);
        out
    }

    let r1 = call_gw(&app).await;
    assert!(r1.starts_with("HTTP/1.1 200"), "expected 200 after 401 retry, got: {r1}");

    let r2 = call_gw(&app).await;
    assert!(r2.starts_with("HTTP/1.1 403"));
    assert!(r2.contains("订阅档位"), "expected friendly 403 message, got: {r2}");

    let r3 = call_gw(&app).await;
    assert!(r3.starts_with("HTTP/1.1 429"));
    assert!(r3.contains("Retry-After: 42"), "expected Retry-After passthrough, got: {r3}");
    assert!(
        app.find_sub("xai_gw")
            .unwrap()
            .oauth_credential
            .unwrap()
            .last_rate_limited_at_ms
            > 0
    );

    tok_srv.await.unwrap();
    up_srv.await.unwrap();
}

#[test]
fn direct_mode_rejects_oauth_and_snapshot_redacts_tokens() {
    let sub = SubscriptionAccount {
        id: "xai_dir".into(),
        provider_id: "xai-oauth".into(),
        name: "My xAI OAuth".into(),
        auth_type: AuthMode::OAuth,
        endpoint: "https://api.x.ai/v1".into(),
        oauth_credential: Some(sample_bundle("super-secret-bearer", "super-secret-rt", 3_600_000)),
        quota_mode: QuotaMode::None,
        models: vec![ModelSpec::new("grok-3", 131, 16, &["text"], &[])],
        ..Default::default()
    };
    let direct_plan = AgentConfigPlan {
        agent_id: "opencode".into(),
        enabled: true,
        route_mode: "direct".into(),
        gateway_port: 18080,
        bindings: vec![AgentBinding {
            sub_id: "xai_dir".into(),
            model_id: "grok-3".into(),
        }],
        default_binding: AgentBinding {
            sub_id: "xai_dir".into(),
            model_id: "grok-3".into(),
        },
        lock_auxiliary_model: false,
        env: Default::default(),
        thinking_auto_map: true,
        thinking_level_mappings: Default::default(),
    };
    let ctx = agents::PlanCtx {
        plan: &direct_plan,
        subscriptions: std::slice::from_ref(&sub),
    };
    let err = agents::setup("opencode", &ctx).unwrap_err();
    assert!(err.contains("不支持「直写配置」"));

    // Snapshot & provider catalog assertions
    let providers = provider_catalog_model();
    assert!(
        !providers
            .iter()
            .any(|p| p.get("id").and_then(Value::as_str) == Some("grok")),
        "grok API key provider must be removed from catalog"
    );
    let xai_prov = providers
        .iter()
        .find(|p| p.get("id").and_then(Value::as_str) == Some("xai-oauth"))
        .expect("xai-oauth provider must be registered");
    assert_eq!(xai_prov.get("authMode").and_then(Value::as_str), Some("oauth"));

    let app = AppInner::new_in_memory(vec![sub], vec![direct_plan]);
    let snap = subscriptions_model(&app);
    let snap_str = serde_json::to_string(&snap).unwrap();
    assert!(!snap_str.contains("super-secret-bearer"));
    assert!(!snap_str.contains("super-secret-rt"));
    assert_eq!(snap[0].get("hasApiKey").and_then(Value::as_bool), Some(false));
    assert_eq!(snap[0].get("authType").and_then(Value::as_str), Some("oauth"));
    assert_eq!(
        snap[0]
            .get("oauthInfo")
            .and_then(|o| o.get("accountEmail"))
            .and_then(Value::as_str),
        Some("dev@example.com")
    );
}
