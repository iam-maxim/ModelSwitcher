//! WorkBuddy / 原 CodeBuddy (`~/.codebuddy/projects/**/*.jsonl`) 本地用量只读增量解析器。
//!
//! 兼容类 Claude Code 的流式末写覆盖逻辑（同 `(message.id, requestId)` 保留最后一条），
//! `response_id` 仅写入模型响应 ID（`message.id`），禁止写入 HTTP `requestId`。

use crate::paths::expand_home;
use crate::protocol::ir::Usage;
use crate::protocol::is_usable_response_id;
use crate::storage::ImportCursorRow;
use crate::usage_import::jsonl::{discover_files, parse_timestamp_ms, read_new_lines};
use crate::usage_import::{CursorStore, DedupMode, LocalUsageRecord, ScanBatch, UsageSource};
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;

const AGENT_ID: &str = "codebuddy";

#[derive(Clone, Debug, Default)]
pub struct CodeBuddyUsageSource {
    custom_roots: Option<Vec<PathBuf>>,
}

impl CodeBuddyUsageSource {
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
        vec![expand_home("~/.codebuddy/projects")]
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
            if let Some(f) = v.as_f64() {
                if f.is_finite() && f >= 0.0 {
                    return f.round() as i64;
                }
            }
        }
    }
    0
}

impl UsageSource for CodeBuddyUsageSource {
    fn agent_id(&self) -> &'static str {
        AGENT_ID
    }

    fn dedup_mode(&self) -> DedupMode {
        DedupMode::IntervalWindow {
            before_ms: 10_000,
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
        let mut ext_to_idx: HashMap<String, usize> = HashMap::new();

        for root in self.resolve_roots() {
            if !root.is_dir() {
                continue;
            }
            for file in discover_files(&root, &["jsonl"], Some(since_ts_ms)) {
                let source_key = file.path.to_string_lossy().into_owned();
                let prev = cursors.load(AGENT_ID, &source_key);
                let prev_offset = prev.as_ref().map(|c| c.byte_offset).unwrap_or(0);
                let mut line_idx: u64 = prev
                    .as_ref()
                    .and_then(|c| serde_json::from_str::<Value>(&c.state_json).ok())
                    .and_then(|v| v.get("line_count").and_then(|n| n.as_u64()))
                    .unwrap_or(0);

                let read_res = match read_new_lines(&file.path, prev_offset) {
                    Ok(r) => r,
                    Err(e) => {
                        batch
                            .warnings
                            .push(format!("读取 WorkBuddy 日志失败 ({}): {}", file.path.display(), e));
                        continue;
                    }
                };
                if read_res.lines.is_empty() && !read_res.truncated {
                    continue;
                }
                if read_res.truncated {
                    line_idx = 0;
                }

                for line in &read_res.lines {
                    line_idx += 1;
                    let Ok(val) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    if let Some(ty) = val.get("type").and_then(|v| v.as_str()) {
                        if ty != "assistant" && ty != "usage" && ty != "model_usage" {
                            continue;
                        }
                    }
                    let msg = val.get("message").unwrap_or(&val);
                    let Some(usage_obj) = msg.get("usage").or_else(|| val.get("usage")) else {
                        continue;
                    };
                    let prompt_tokens = json_i64(usage_obj, &["prompt_tokens", "promptTokens"]);
                    let input_tokens = json_i64(usage_obj, &["input_tokens", "inputTokens"]);
                    let output_tokens = json_i64(
                        usage_obj,
                        &["output_tokens", "completion_tokens", "outputTokens"],
                    );
                    let cache_read_tokens = json_i64(
                        usage_obj,
                        &["cache_read_input_tokens", "cached_tokens", "cacheReadTokens"],
                    );
                    let cache_creation_tokens = json_i64(
                        usage_obj,
                        &["cache_creation_input_tokens", "cacheCreationTokens"],
                    );
                    let (eff_in, input_includes_cache) = if prompt_tokens > 0 {
                        (prompt_tokens, true)
                    } else {
                        (input_tokens, false)
                    };
                    if eff_in + output_tokens + cache_read_tokens + cache_creation_tokens <= 0 {
                        continue;
                    }

                    let Some(ts_ms) = val
                        .get("timestamp")
                        .or_else(|| msg.get("timestamp"))
                        .and_then(parse_timestamp_ms)
                    else {
                        continue;
                    };
                    if ts_ms < since_ts_ms || ts_ms > settle_before_ts_ms {
                        continue;
                    }

                    let model = msg
                        .get("model")
                        .or_else(|| val.get("model"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let msg_id = msg
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let req_id = val
                        .get("requestId")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let ext_id = match (msg_id, req_id) {
                        (Some(mid), Some(rid)) => format!("{}:{}:{}", AGENT_ID, mid, rid),
                        (Some(mid), None) => format!("{}:{}", AGENT_ID, mid),
                        _ => format!("{}:{}:{}", AGENT_ID, source_key, line_idx),
                    };
                    let response_id = msg_id
                        .filter(|s| is_usable_response_id(s))
                        .map(str::to_string);
                    let session_id = val
                        .get("sessionId")
                        .or_else(|| val.get("session_id"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);

                    let rec = LocalUsageRecord {
                        ext_id: ext_id.clone(),
                        agent_id: AGENT_ID.to_string(),
                        ts_ms,
                        started_ts_ms: None,
                        response_id,
                        session_id,
                        effort: None,
                        model,
                        provider_hint: Some("codebuddy".to_string()),
                        sub_name: None,
                        usage: Usage {
                            input_tokens: eff_in,
                            output_tokens,
                            reasoning_tokens: 0,
                            cache_read_tokens,
                            cache_creation_tokens,
                            input_includes_cache,
                            upstream_cost: 0.0,
                        },
                        duration_ms: None,
                        ttft_ms: None,
                        status: 0,
                        error_body: String::new(),
                    };
                    if let Some(&idx) = ext_to_idx.get(&ext_id) {
                        batch.records[idx] = rec;
                    } else {
                        ext_to_idx.insert(ext_id, batch.records.len());
                        batch.records.push(rec);
                    }
                }

                cursors.save(&ImportCursorRow {
                    agent_id: AGENT_ID.to_string(),
                    source_key,
                    file_size: read_res.file_size,
                    mtime_ms: read_res.mtime_ms,
                    byte_offset: read_res.new_offset,
                    state_json: json!({ "line_count": line_idx }).to_string(),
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
    fn streaming_last_write_wins_and_response_id_excludes_request_id() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-codebuddy-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ts = Utc::now().timestamp_millis() - 20_000;
        let path = dir.join("sess.jsonl");
        let lines = format!(
            "{}\n{}\n",
            json!({"type":"assistant","requestId":"req_http_1","sessionId":"cb-1","timestamp":ts,"message":{"id":"msg_cb_1","model":"claude-sonnet-4","usage":{"input_tokens":100,"cache_read_input_tokens":50,"output_tokens":10}}}),
            json!({"type":"assistant","requestId":"req_http_1","sessionId":"cb-1","timestamp":ts + 1000,"message":{"id":"msg_cb_1","model":"claude-sonnet-4","usage":{"input_tokens":100,"cache_read_input_tokens":50,"output_tokens":80}}}),
        );
        std::fs::write(&path, lines).unwrap();

        let source = CodeBuddyUsageSource::with_roots(vec![dir.clone()]);
        let cursors = MemoryCursorStore::default();
        let batch = source.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() - 3_000);
        assert_eq!(batch.records.len(), 1);
        assert_eq!(batch.records[0].response_id.as_deref(), Some("msg_cb_1"));
        assert_eq!(batch.records[0].usage.output_tokens, 80);
        assert_eq!(total_input_tokens(&batch.records[0].usage), 150);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
