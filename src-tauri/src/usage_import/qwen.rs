//! Qwen Code (`${QWEN_RUNTIME_DIR:-~/.qwen}`) 本地用量只读增量解析器。
//!
//! 双源防重策略：优先扫描专用用量日志 `usage/token-usage-*.jsonl` 与 `usage_record.jsonl`；
//! 仅当上述专用文件全部不存在时，才回退扫描 `projects/*/chats/*.jsonl`。

use crate::paths::expand_home;
use crate::protocol::ir::Usage;
use crate::protocol::is_usable_response_id;
use crate::storage::ImportCursorRow;
use crate::usage_import::jsonl::{discover_files, parse_timestamp_ms, read_new_lines};
use crate::usage_import::pricing::is_gateway_provider_label;
use crate::usage_import::{CursorStore, DedupMode, LocalUsageRecord, ScanBatch, UsageSource};
use chrono::Utc;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const AGENT_ID: &str = "qwen";

#[derive(Clone, Debug, Default)]
pub struct QwenUsageSource {
    custom_roots: Option<Vec<PathBuf>>,
}

impl QwenUsageSource {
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
        if let Ok(raw) = std::env::var("QWEN_RUNTIME_DIR") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return vec![expand_home(trimmed)];
            }
        }
        vec![expand_home("~/.qwen")]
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

fn is_session_summary(obj: &Value) -> bool {
    let scope = obj
        .get("scope")
        .or_else(|| obj.get("level"))
        .or_else(|| obj.get("kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ty = obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(scope.as_str(), "session" | "total" | "summary")
        || ty.contains("session_summary")
        || ty.contains("session-summary")
}

fn parse_qwen_line(
    line: &str,
    file_stem: &str,
    line_no: u64,
    since_ts_ms: i64,
    settle_before_ts_ms: i64,
) -> Option<LocalUsageRecord> {
    let obj: Value = serde_json::from_str(line).ok()?;
    if is_session_summary(&obj) {
        return None;
    }
    let usage_obj = obj
        .get("usage")
        .or_else(|| obj.get("tokens"))
        .or_else(|| obj.get("tokenUsage"))
        .or_else(|| obj.get("message").and_then(|m| m.get("usage")))
        .unwrap_or(&obj);

    let prompt_tokens = json_i64(usage_obj, &["prompt_tokens", "promptTokens"]);
    let input_tokens = json_i64(usage_obj, &["input_tokens", "inputTokens", "input"]);
    let output_tokens = json_i64(
        usage_obj,
        &[
            "output_tokens",
            "outputTokens",
            "completion_tokens",
            "completionTokens",
            "output",
        ],
    );
    let cache_read_tokens = json_i64(
        usage_obj,
        &[
            "cache_read_input_tokens",
            "cached_tokens",
            "cachedTokens",
            "cacheReadTokens",
            "cache_read",
        ],
    );
    let cache_creation_tokens = json_i64(
        usage_obj,
        &[
            "cache_creation_input_tokens",
            "cacheCreationTokens",
            "cache_write",
        ],
    );

    let (eff_in, input_includes_cache) = if prompt_tokens > 0 {
        (prompt_tokens, true)
    } else {
        (input_tokens, false)
    };
    if eff_in + output_tokens + cache_read_tokens + cache_creation_tokens <= 0 {
        return None;
    }

    let ts_ms = obj
        .get("timestamp")
        .or_else(|| obj.get("ts"))
        .or_else(|| obj.get("time"))
        .or_else(|| obj.get("createdAt"))
        .and_then(parse_timestamp_ms)?;
    if ts_ms < since_ts_ms || ts_ms > settle_before_ts_ms {
        return None;
    }

    let model = obj
        .get("model")
        .or_else(|| obj.get("message").and_then(|m| m.get("model")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let provider_hint = obj
        .get("provider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !is_gateway_provider_label(s))
        .map(str::to_string)
        .or_else(|| Some("qwen".to_string()));
    let session_id = obj
        .get("sessionId")
        .or_else(|| obj.get("session_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let response_id = obj
        .get("responseId")
        .or_else(|| obj.get("response_id"))
        .or_else(|| obj.get("message").and_then(|m| m.get("id")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| is_usable_response_id(s))
        .map(str::to_string);
    let entry_id = obj
        .get("id")
        .or_else(|| obj.get("request_id"))
        .or_else(|| obj.get("requestId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}:{}", file_stem, line_no));

    Some(LocalUsageRecord {
        ext_id: format!("qwen:{}", entry_id),
        agent_id: AGENT_ID.to_string(),
        ts_ms,
        started_ts_ms: None,
        response_id,
        session_id,
        effort: None,
        model,
        provider_hint,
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
    })
}

fn scan_jsonl_file(
    path: &Path,
    cursors: &dyn CursorStore,
    since_ts_ms: i64,
    settle_before_ts_ms: i64,
    batch: &mut ScanBatch,
) {
    let source_key = path.to_string_lossy().into_owned();
    let prev = cursors.load(AGENT_ID, &source_key);
    let prev_offset = prev.as_ref().map(|c| c.byte_offset).unwrap_or(0);
    let mut line_count: u64 = prev
        .as_ref()
        .and_then(|c| serde_json::from_str::<Value>(&c.state_json).ok())
        .and_then(|v| v.get("line_count").and_then(|n| n.as_u64()))
        .unwrap_or(0);

    let read_res = match read_new_lines(path, prev_offset) {
        Ok(r) => r,
        Err(e) => {
            batch
                .warnings
                .push(format!("读取 Qwen 日志失败 ({}): {}", path.display(), e));
            return;
        }
    };
    if read_res.lines.is_empty() && !read_res.truncated {
        return;
    }
    if read_res.truncated {
        line_count = 0;
    }
    let file_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("usage");
    for line in &read_res.lines {
        line_count += 1;
        if let Some(rec) = parse_qwen_line(line, file_stem, line_count, since_ts_ms, settle_before_ts_ms)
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

impl UsageSource for QwenUsageSource {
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
            let mut primary_files = Vec::new();
            let usage_dir = root.join("usage");
            if usage_dir.is_dir() {
                for f in discover_files(&usage_dir, &["jsonl"], Some(since_ts_ms)) {
                    let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name.starts_with("token-usage-") && name.ends_with(".jsonl") {
                        primary_files.push(f.path);
                    }
                }
            }
            let single = root.join("usage_record.jsonl");
            if single.is_file() {
                primary_files.push(single);
            }

            // 存在专用用量日志时不再扫 chats/*.jsonl，避免双源重复统计
            if !primary_files.is_empty() {
                for p in primary_files {
                    scan_jsonl_file(&p, cursors, since_ts_ms, settle_before_ts_ms, &mut batch);
                }
                continue;
            }

            let projects_dir = root.join("projects");
            if projects_dir.is_dir() {
                for f in discover_files(&projects_dir, &["jsonl"], Some(since_ts_ms)) {
                    if f.path.components().any(|c| c.as_os_str() == "chats") {
                        scan_jsonl_file(&f.path, cursors, since_ts_ms, settle_before_ts_ms, &mut batch);
                    }
                }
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
    fn prefers_dedicated_usage_logs_and_skips_session_summaries() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-qwen-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let usage_dir = dir.join("usage");
        let chat_dir = dir.join("projects/p1/chats");
        std::fs::create_dir_all(&usage_dir).unwrap();
        std::fs::create_dir_all(&chat_dir).unwrap();

        let ts = Utc::now().timestamp_millis() - 30_000;
        let primary = usage_dir.join("token-usage-2026-12.jsonl");
        let content = format!(
            "{}\n{}\n",
            json!({"scope":"session","timestamp":ts,"model":"qwen3-coder","usage":{"input_tokens":5000,"output_tokens":500}}),
            json!({"id":"r1","sessionId":"s1","timestamp":ts,"model":"qwen3-coder","usage":{"input_tokens":100,"cache_read_input_tokens":400,"output_tokens":50}}),
        );
        std::fs::write(&primary, content).unwrap();
        std::fs::write(
            chat_dir.join("c1.jsonl"),
            format!("{}\n", json!({"id":"dup","timestamp":ts,"model":"qwen3-coder","usage":{"input_tokens":100,"output_tokens":50}})),
        )
        .unwrap();

        let source = QwenUsageSource::with_roots(vec![dir.clone()]);
        let cursors = MemoryCursorStore::default();
        let batch = source.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() - 3_000);
        assert_eq!(batch.records.len(), 1);
        assert_eq!(batch.records[0].ext_id, "qwen:r1");
        assert_eq!(total_input_tokens(&batch.records[0].usage), 500);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
