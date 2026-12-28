//! 四级路由优先去重引擎、清空水位线与 1-to-1 配对回归测试。

use super::*;
use crate::model::{AgentConfigPlan, ModelSpec, SubscriptionAccount};
use crate::protocol::ir::Usage;
use crate::state::AppInner;
use crate::storage::{DedupMatchKind, DedupProbe};
use chrono::Utc;
use serde_json::json;
use std::collections::HashSet;
use std::time::Instant;

#[allow(clippy::too_many_arguments)]
fn make_gw_row(
    agent: &str,
    model: &str,
    started_ts_ms: i64,
    ts_ms: i64,
    input: i64,
    output: i64,
    response_id: &str,
    session_id: &str,
    session_id_kind: &str,
) -> serde_json::Value {
    json!({
        "date": "2026-12-27",
        "time": "12:00:00",
        "tsMs": ts_ms,
        "startedTsMs": started_ts_ms,
        "responseId": response_id,
        "sessionId": session_id,
        "sessionIdKind": session_id_kind,
        "source": "gateway",
        "agent": agent,
        "sub": "AnthropicSub",
        "model": model,
        "cost": "$0.0100",
        "input": input.to_string(),
        "output": output.to_string(),
        "cache": "0",
        "cachePct": "0.0%",
        "speed": "≈42 tok/s",
        "ttft": "≈0.8s",
        "status": 200,
    })
}

#[allow(clippy::too_many_arguments)]
fn make_local_row(
    ext_id: &str,
    agent: &str,
    model: &str,
    ts_ms: i64,
    input: i64,
    output: i64,
    response_id: &str,
    session_id: &str,
) -> serde_json::Value {
    json!({
        "date": "2026-12-27",
        "time": "12:00:00",
        "tsMs": ts_ms,
        "startedTsMs": 0,
        "responseId": response_id,
        "sessionId": session_id,
        "source": "local",
        "extId": ext_id,
        "agent": agent,
        "sub": "本地直接调用",
        "model": model,
        "cost": "$0.0000",
        "input": input.to_string(),
        "output": output.to_string(),
        "cache": "0",
        "cachePct": "0.0%",
        "speed": "—",
        "ttft": "—",
        "status": 0,
    })
}

#[test]
fn l1_response_id_wins_across_shared_claude_dirs() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let now = Utc::now().timestamp_millis();
    let db = app.db.lock().unwrap();
    db.insert_usage_log(&make_gw_row(
        "claude-desktop",
        "claude-sonnet-4",
        now - 20_000,
        now,
        1000,
        200,
        "msg_shared_001",
        "ses_cd",
        "explicit",
    ))
    .unwrap();

    let probe = DedupProbe {
        agent_id: "claude",
        ts_ms: now + 2_000,
        started_ts_ms: 0,
        before_ms: 10_000,
        after_ms: 20_000,
        total_input_tokens: 9999,
        output_tokens: 9999,
        model: "claude-sonnet-4",
        response_id: Some("msg_shared_001"),
        session_id: Some("ses_cc"),
    };
    let hit = db
        .find_matching_gateway_usage_id(&probe, &HashSet::new())
        .unwrap();
    assert_eq!(hit.map(|(_, k)| k), Some(DedupMatchKind::ResponseId));
}

#[test]
fn l1_ignores_claude_request_id_and_l2_skips_derived_sessions() {
    let dir = std::env::temp_dir().join(format!(
        "modelswitcher-cc-l1-test-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let ts = Utc::now().timestamp_millis() - 20_000;
    std::fs::write(
        proj.join("s.jsonl"),
        format!(
            "{}\n",
            json!({
                "type": "assistant",
                "requestId": "req_http_only_123",
                "sessionId": "ses_derived_hash",
                "timestamp": ts,
                "message": {
                    "id": "msg_real_999",
                    "model": "claude-sonnet-4",
                    "usage": { "input_tokens": 100, "cache_read_input_tokens": 50, "output_tokens": 30 }
                }
            })
        ),
    )
    .unwrap();
    let cc = claude_code::ClaudeCodeUsageSource::with_roots(vec![proj]);
    let cursors = MemoryCursorStore::default();
    let batch = cc.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() + 10_000);
    assert_eq!(batch.records.len(), 1);
    assert_eq!(batch.records[0].response_id.as_deref(), Some("msg_real_999"));
    assert_ne!(batch.records[0].response_id.as_deref(), Some("req_http_only_123"));
    let _ = std::fs::remove_dir_all(&dir);

    // 网关 session_id_kind='derived' 时不得命中 L2（此处用不同 Token 确保不落入 L3）
    let app = AppInner::new_in_memory(vec![], vec![]);
    let db = app.db.lock().unwrap();
    db.insert_usage_log(&make_gw_row(
        "claude",
        "claude-sonnet-4",
        ts - 5_000,
        ts,
        500,
        50,
        "msg_gw_other",
        "ses_derived_hash",
        "derived",
    ))
    .unwrap();
    let probe = DedupProbe {
        agent_id: "claude",
        ts_ms: ts,
        started_ts_ms: 0,
        before_ms: 10_000,
        after_ms: 20_000,
        total_input_tokens: 900,
        output_tokens: 150,
        model: "claude-sonnet-4",
        response_id: Some("req_http_only_123"),
        session_id: Some("ses_derived_hash"),
    };
    let miss = db
        .find_matching_gateway_usage_id(&probe, &HashSet::new())
        .unwrap();
    assert!(miss.is_none());
}

#[test]
fn l2_l3_interval_window_handles_long_streaming_request() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let t0 = Utc::now().timestamp_millis() - 120_000;
    let db = app.db.lock().unwrap();
    // 网关请求持续 90 秒：started_ts_ms = t0, ts_ms = t0 + 90_000
    db.insert_usage_log(&make_gw_row(
        "opencode",
        "claude-sonnet-4@sub-a",
        t0,
        t0 + 90_000,
        2000,
        400,
        "msg_gw_long",
        "oc-ses-1",
        "explicit",
    ))
    .unwrap();

    // OpenCode 本地记录创建时间 t0 + 1_000，命中 L2 区间窗
    let l2_probe = DedupProbe {
        agent_id: "opencode",
        ts_ms: t0 + 1_000,
        started_ts_ms: t0 + 1_000,
        before_ms: 15_000,
        after_ms: 20_000,
        total_input_tokens: 2020,
        output_tokens: 402,
        model: "claude-sonnet-4",
        response_id: None,
        session_id: Some("oc-ses-1"),
    };
    assert_eq!(
        db.find_matching_gateway_usage_id(&l2_probe, &HashSet::new())
            .unwrap()
            .map(|(_, k)| k),
        Some(DedupMatchKind::SessionWindow)
    );

    // 无 session_id 时命中 L3 区间窗
    let l3_probe = DedupProbe {
        session_id: None,
        ..l2_probe
    };
    assert_eq!(
        db.find_matching_gateway_usage_id(&l3_probe, &HashSet::new())
            .unwrap()
            .map(|(_, k)| k),
        Some(DedupMatchKind::IntervalWindow)
    );
}

#[test]
fn l4_gateway_overwrites_earlier_local_row() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let t0 = Utc::now().timestamp_millis() - 30_000;
    let db = app.db.lock().unwrap();
    db.upsert_local_usage_batch(&[make_local_row(
        "dsh:s1:1",
        "dsh",
        "step-5",
        t0,
        1500,
        300,
        "resp_race_001",
        "s1",
    )])
    .unwrap();
    assert_eq!(db.load_usage_logs(10).unwrap().len(), 1);

    // 网关随后落库，应删除先到的 local 行并仅保留 gateway 行
    db.insert_usage_log(&make_gw_row(
        "dsh",
        "step-5",
        t0 - 2_000,
        t0 + 2_000,
        1500,
        300,
        "resp_race_001",
        "s1",
        "explicit",
    ))
    .unwrap();

    let logs = db.load_usage_logs(10).unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["source"], "gateway");
    assert_eq!(logs[0]["speed"], "≈42 tok/s");
}

#[test]
fn l4_performance_on_50k_rows() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let base_ts = Utc::now().timestamp_millis() - 86_400_000;
    let db = app.db.lock().unwrap();
    db.seed_usage_rows_for_perf(50_000, base_ts).unwrap();
    let now = Utc::now().timestamp_millis();
    let start = Instant::now();
    let _ = db
        .insert_usage_log(&make_gw_row(
            "omp",
            "m",
            now - 5_000,
            now,
            100,
            10,
            "resp_perf_check",
            "ses_perf",
            "explicit",
        ))
        .unwrap();
    let elapsed = start.elapsed();
    assert!(elapsed.as_millis() < 20, "L4 took {:?}", elapsed);
}

#[test]
fn one_to_one_does_not_swallow_concurrent_requests() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let t0 = Utc::now().timestamp_millis() - 10_000;
    let db = app.db.lock().unwrap();
    db.insert_usage_log(&make_gw_row(
        "omp",
        "claude-sonnet-4",
        t0 - 1_000,
        t0,
        1000,
        100,
        "",
        "s1",
        "derived",
    ))
    .unwrap();

    let probe = DedupProbe {
        agent_id: "omp",
        ts_ms: t0,
        started_ts_ms: 0,
        before_ms: 10_000,
        after_ms: 20_000,
        total_input_tokens: 1000,
        output_tokens: 100,
        model: "claude-sonnet-4",
        response_id: None,
        session_id: None,
    };
    let mut consumed = HashSet::new();
    let first = db.find_matching_gateway_usage_id(&probe, &consumed).unwrap();
    assert!(first.is_some());
    consumed.insert(first.unwrap().0);

    let second = db.find_matching_gateway_usage_id(&probe, &consumed).unwrap();
    assert!(second.is_none());
}

#[test]
fn clear_usage_logs_sets_watermark_and_prevents_reimport() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let db = app.db.lock().unwrap();
    let before = Utc::now().timestamp_millis() - 5_000;
    db.upsert_local_usage_batch(&[make_local_row(
        "local:1",
        "omp",
        "m",
        before,
        100,
        20,
        "",
        "s1",
    )])
    .unwrap();
    assert_eq!(db.load_usage_logs(10).unwrap().len(), 1);
    db.clear_usage_logs().unwrap();
    assert_eq!(db.load_usage_logs(10).unwrap().len(), 0);
    let watermark = db.load_usage_cleared_at_ms();
    assert!(watermark >= before);
    db.reset_usage_cleared_at_ms().unwrap();
    assert_eq!(db.load_usage_cleared_at_ms(), 0);
}

#[test]
fn pricing_resolves_bound_sub_and_defaults_missing_price_to_zero() {
    let mut sub = SubscriptionAccount {
        id: "sub_1".into(),
        provider_id: "custom".into(),
        name: "MyClaude".into(),
        models: vec![ModelSpec::new("unpriced-custom-model-xyz", 200, 16, &["text"], &[])],
        ..Default::default()
    };
    sub.models[0].has_pricing = false;
    let plan = AgentConfigPlan {
        agent_id: "claude".into(),
        enabled: true,
        route_mode: "direct".into(),
        gateway_port: 18080,
        bindings: vec![crate::model::AgentBinding {
            sub_id: "sub_1".into(),
            model_id: "unpriced-custom-model-xyz".into(),
        }],
        default_binding: crate::model::AgentBinding::default(),
        lock_auxiliary_model: false,
        env: Default::default(),
        thinking_auto_map: true,
        thinking_level_mappings: Default::default(),
    };
    let rec = LocalUsageRecord {
        ext_id: "claude:1".into(),
        agent_id: "claude".into(),
        ts_ms: Utc::now().timestamp_millis(),
        model: "unpriced-custom-model-xyz".into(),
        usage: Usage {
            input_tokens: 1000,
            output_tokens: 100,
            cache_read_tokens: 2000,
            input_includes_cache: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let row = pricing::format_local_usage_row(
        &rec,
        &[sub],
        &[plan],
        &crate::modelsdev::ModelsDev::new(),
    );
    assert_eq!(row["sub"], "MyClaude");
    assert_eq!(row["cost"], "$0.0000");
    assert_eq!(row["input"], "3000");
    assert_eq!(row["source"], "local");
}

#[test]
fn dedup_preserves_bypassed_local_traffic_during_proxy_mode() {
    let app = AppInner::new_in_memory(vec![], vec![]);
    let now = Utc::now().timestamp_millis() - 10_000;
    let db = app.db.lock().unwrap();
    // 代理模式下已存在一条网关流量
    db.insert_usage_log(&make_gw_row(
        "claude",
        "claude-sonnet-4",
        now - 5_000,
        now,
        1200,
        150,
        "msg_gw_100",
        "ses_a",
        "explicit",
    ))
    .unwrap();

    // 另一笔绕过网关的本地请求（不同响应 ID、不同 Token）不应被吞掉
    let bypassed_probe = DedupProbe {
        agent_id: "claude",
        ts_ms: now + 1_000,
        started_ts_ms: 0,
        before_ms: 10_000,
        after_ms: 20_000,
        total_input_tokens: 4800,
        output_tokens: 900,
        model: "claude-sonnet-4",
        response_id: Some("msg_local_bypass_200"),
        session_id: Some("ses_a"),
    };
    assert!(db
        .find_matching_gateway_usage_id(&bypassed_probe, &HashSet::new())
        .unwrap()
        .is_none());

    db.upsert_local_usage_batch(&[make_local_row(
        "claude:msg_local_bypass_200",
        "claude",
        "claude-sonnet-4",
        now + 1_000,
        4800,
        900,
        "msg_local_bypass_200",
        "ses_a",
    )])
    .unwrap();
    let logs = db.load_usage_logs(10).unwrap();
    assert_eq!(logs.len(), 2);
}
