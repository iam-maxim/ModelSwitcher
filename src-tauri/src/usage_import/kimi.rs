//! Kimi Code (`${KIMI_CODE_HOME:-~/.kimi-code}/sessions/*/*/agents/*/wire.jsonl` 与旧 `~/.kimi/sessions/*/*/wire.jsonl`)
//! 本地用量只读增量解析器。
//!
//! 严格防双倍计费：
//! - 新版 `usage.record` 仅计入 `scope == "turn"` 的逐轮记录，跳过 `session` / `total` 汇总；
//! - 旧版 `StatusUpdate` 仅计入非零 `token_usage`（`input_other` / `output` / `input_cache_read` / `input_cache_creation`）。

use crate::paths::expand_home;
use crate::protocol::ir::Usage;
use crate::storage::ImportCursorRow;
use crate::usage_import::jsonl::{discover_files, parse_timestamp_ms, read_new_lines};
use crate::usage_import::{CursorStore, DedupMode, LocalUsageRecord, ScanBatch, UsageSource};
use chrono::Utc;
use serde_json::{json, Value};
use std::path::PathBuf;

const AGENT_ID: &str = "kimi";

#[derive(Clone, Debug, Default)]
pub struct KimiUsageSource {
    custom_roots: Option<Vec<PathBuf>>,
}

impl KimiUsageSource {
    #[allow(dead_code)]
    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            custom_roots: Some(roots),
        }
    }

    fn resolve_roots(&self) -> Vec<PathBuf> {
        if let Some(roots) = &self.custom_roots {
            return roots.clone();
        }
        let mut roots = Vec::new();
        if let Ok(raw) = std::env::var("KIMI_CODE_HOME") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                roots.push(expand_home(trimmed).join("sessions"));
            }
        }
        roots.push(expand_home("~/.kimi-code/sessions"));
        roots.push(expand_home("~/.kimi/sessions"));
        roots
    }
}

fn json_i64(obj: &Value, keys: &[&str]) -> i64 {
    for key in keys {
        if let Some(v) = obj.get(*key) {
            if let Some(n) = v.as_i64() {
                return n.max(0);
            }
            if let Some(u) = v.as_u64() {
                return u.min(i64::MAX as u64) as i64;
            }
        }
    }
    0
}

fn extract_session_agent(path: &std::path::Path) -> (String, String) {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // 尝试匹配 .../sessions/<ws>/<sid>/agents/<aid>/wire.jsonl
    if let Some(pos) = parts.iter().rposition(|p| p == "agents") {
        let aid = parts.get(pos + 1).cloned().unwrap_or_default();
        let sid = if pos >= 1 {
            parts[pos - 1].clone()
        } else {
            String::new()
        };
        if !sid.is_empty() {
            return (sid, aid);
        }
    }
    let sid = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("session")
        .to_string();
    (sid, "main".to_string())
}

fn parse_kimi_line(
    line: &str,
    session_id: &str,
    agent_sub_id: &str,
    line_no: u64,
    since_ts_ms: i64,
    settle_before_ts_ms: i64,
) -> Option<LocalUsageRecord> {
    let obj: Value = serde_json::from_str(line).ok()?;
    let ev_type = obj
        .get("type")
        .or_else(|| obj.get("message").and_then(|m| m.get("type")))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let payload = obj
        .get("payload")
        .or_else(|| obj.get("message").and_then(|m| m.get("payload")))
        .unwrap_or(&obj);

    let (input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens) = match ev_type {
        "usage.record" => {
            let scope = payload
                .get("scope")
                .or_else(|| obj.get("scope"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            // 仅统计 turn-scoped，严格跳过 session/total 汇总行
            if scope != "turn" {
                return None;
            }
            let u = payload.get("usage").or_else(|| payload.get("token_usage")).unwrap_or(payload);
            (
                json_i64(u, &["input_other", "input_tokens", "input"]),
                json_i64(u, &["output", "output_tokens"]),
                json_i64(u, &["input_cache_read", "cache_read_input_tokens", "cached_tokens"]),
                json_i64(u, &["input_cache_creation", "cache_creation_input_tokens"]),
            )
        }
        "StatusUpdate" => {
            let u = payload.get("token_usage")?;
            (
                json_i64(u, &["input_other", "input_tokens"]),
                json_i64(u, &["output", "output_tokens"]),
                json_i64(u, &["input_cache_read", "cache_read_input_tokens"]),
                json_i64(u, &["input_cache_creation", "cache_creation_input_tokens"]),
            )
        }
        _ => return None,
    };

    if input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens <= 0 {
        return None;
    }

    let ts_ms = obj
        .get("timestamp")
        .or_else(|| payload.get("timestamp"))
        .and_then(parse_timestamp_ms)?;
    if ts_ms < since_ts_ms || ts_ms > settle_before_ts_ms {
        return None;
    }

    let model = payload
        .get("model")
        .or_else(|| obj.get("model"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    Some(LocalUsageRecord {
        ext_id: format!("kimi:{}:{}:{}", session_id, agent_sub_id, line_no),
        agent_id: AGENT_ID.to_string(),
        ts_ms,
        started_ts_ms: None,
        response_id: None,
        session_id: Some(session_id.to_string()),
        effort: None,
        model,
        provider_hint: Some("moonshot".to_string()),
        sub_name: None,
        usage: Usage {
            input_tokens,
            output_tokens,
            reasoning_tokens: 0,
            cache_read_tokens,
            cache_creation_tokens,
            input_includes_cache: false,
            upstream_cost: 0.0,
        },
        duration_ms: None,
        ttft_ms: None,
        status: 0,
        error_body: String::new(),
    })
}

impl UsageSource for KimiUsageSource {
    fn agent_id(&self) -> &'static str {
        AGENT_ID
    }

    fn dedup_mode(&self) -> DedupMode {
        DedupMode::IntervalWindow {
            before_ms: 15_000,
            after_ms: 20_000,
        }
    }

    fn scan(
        &self,
        cursors: &dyn CursorStore,
        since_ts_ms: i64,
        settle_before_ts_ms: i64,
    ) -> ScanBatch {
        let mut batch = ScanBatch::default();
        for root in self.resolve_roots() {
            if !root.is_dir() {
                continue;
            }
            for file in discover_files(&root, &["jsonl"], Some(since_ts_ms)) {
                if file.path.file_name().and_then(|n| n.to_str()) != Some("wire.jsonl") {
                    continue;
                }
                let source_key = file.path.to_string_lossy().into_owned();
                let prev = cursors.load(AGENT_ID, &source_key);
                let prev_offset = prev.as_ref().map(|c| c.byte_offset).unwrap_or(0);
                let mut line_count: u64 = prev
                    .as_ref()
                    .and_then(|c| serde_json::from_str::<Value>(&c.state_json).ok())
                    .and_then(|v| v.get("line_count").and_then(|n| n.as_u64()))
                    .unwrap_or(0);

                let read_res = match read_new_lines(&file.path, prev_offset) {
                    Ok(r) => r,
                    Err(e) => {
                        batch
                            .warnings
                            .push(format!("读取 Kimi 日志失败 ({}): {}", file.path.display(), e));
                        continue;
                    }
                };
                if read_res.lines.is_empty() && !read_res.truncated {
                    continue;
                }
                if read_res.truncated {
                    line_count = 0;
                }
                let (sid, aid) = extract_session_agent(&file.path);
                for line in &read_res.lines {
                    line_count += 1;
                    if let Some(rec) =
                        parse_kimi_line(line, &sid, &aid, line_count, since_ts_ms, settle_before_ts_ms)
                    {
                        batch.records.push(rec);
                    }
                }
                cursors.save(&ImportCursorRow {
                    agent_id: AGENT_ID.to_string(),
                    source_key,
                    file_size: read_res.file_size,
                    mtime_ms: read_res.mtime_ms,
                    byte_offset: read_res.new_offset,
                    state_json: json!({ "line_count": line_count }).to_string(),
                    updated_at: Utc::now().timestamp_millis(),
                });
            }
        }
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ir::total_input_tokens;
    use crate::usage_import::MemoryCursorStore;

    #[test]
    fn counts_turn_scope_and_legacy_status_update_only() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-kimi-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let wire_dir = dir.join("ws/s1/agents/main");
        std::fs::create_dir_all(&wire_dir).unwrap();
        let ts = Utc::now().timestamp_millis() - 20_000;
        let path = wire_dir.join("wire.jsonl");
        let lines = format!(
            "{}\n{}\n{}\n",
            json!({"type":"usage.record","timestamp":ts,"payload":{"scope":"session","usage":{"input_other":9000,"output":900}}}),
            json!({"type":"usage.record","timestamp":ts,"payload":{"scope":"turn","model":"kimi-k2","usage":{"input_other":100,"input_cache_read":300,"input_cache_creation":20,"output":40}}}),
            json!({"type":"StatusUpdate","timestamp":ts + 1000,"payload":{"model":"kimi-k2","token_usage":{"input_other":50,"input_cache_read":150,"output":25}}}),
        );
        std::fs::write(&path, lines).unwrap();

        let source = KimiUsageSource::with_roots(vec![dir.clone()]);
        let cursors = MemoryCursorStore::default();
        let batch = source.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() - 3_000);
        assert_eq!(batch.records.len(), 2);
        assert_eq!(total_input_tokens(&batch.records[0].usage), 420);
        assert_eq!(total_input_tokens(&batch.records[1].usage), 200);
        assert_eq!(batch.records[0].session_id.as_deref(), Some("s1"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
