//! DeepSeek Harness (`${DSH_HOME:-~/.dsh}/sessions/*/*/session.v4.jsonl.zstd`) 本地用量只读增量解析器。
//!
//! 实机取证（`session.v4.jsonl.zstd`）：
//! - 首行 `type = "session"`，含 `id` 与 `isSeeded`；
//! - 若 `isSeeded == true`，仅计入 `session/end-seed` 之后的 `assistant/message`（防 fork/resume 重复计费）；
//! - `data.usage` 中 `inputTokens` 不含缓存（`inputTokens + outputTokens + cacheReadTokens == totalTokens`）；
//! - `data.message.source.replayState.response.responseId` 为真实上游响应 ID，可直接参与 L1 精确去重。

use crate::paths::expand_home;
use crate::protocol::ir::Usage;
use crate::protocol::is_usable_response_id;
use crate::storage::ImportCursorRow;
use crate::usage_import::jsonl::{discover_files, parse_timestamp_ms};
use crate::usage_import::pricing::is_gateway_provider_label;
use crate::usage_import::{CursorStore, DedupMode, LocalUsageRecord, ScanBatch, UsageSource};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

const AGENT_ID: &str = "dsh";
/// 单个 zstd 压缩会话文件大小保护上限（64 MiB）。
const MAX_ZSTD_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct DshUsageSource {
    custom_roots: Option<Vec<PathBuf>>,
}

impl DshUsageSource {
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
        if let Ok(raw) = std::env::var("DSH_HOME") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return vec![expand_home(trimmed).join("sessions")];
            }
        }
        vec![expand_home("~/.dsh/sessions")]
    }
}

#[derive(Default, Serialize, Deserialize)]
struct DshCursorState {
    #[serde(default)]
    processed_max_seq: i64,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    is_seeded: bool,
    #[serde(default)]
    end_seed_seq: Option<i64>,
}

fn json_non_neg_i64(obj: &Value, key: &str) -> i64 {
    let Some(val) = obj.get(key) else {
        return 0;
    };
    if let Some(n) = val.as_i64() {
        return n.max(0);
    }
    if let Some(u) = val.as_u64() {
        return u.min(i64::MAX as u64) as i64;
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f >= 0.0 {
            return f.round() as i64;
        }
    }
    0
}

fn extract_stream_start_ms(data: &Value, event_ts_ms: i64) -> Option<i64> {
    let first = data.get("stream")?.as_array()?.first()?;
    let raw = first
        .get("time0")
        .or_else(|| first.get("time"))
        .and_then(parse_timestamp_ms)?;
    if raw > 0 && raw <= event_ts_ms {
        Some(raw)
    } else {
        None
    }
}

fn parse_assistant_event(
    obj: &Value,
    session_id: &str,
    since_ts_ms: i64,
    settle_before_ts_ms: i64,
) -> Option<(i64, Option<LocalUsageRecord>)> {
    let seq = obj.get("seq").and_then(|v| v.as_i64())?;
    let ts_ms = obj.get("time").and_then(parse_timestamp_ms)?;
    if ts_ms > settle_before_ts_ms {
        return None;
    }
    let data = obj.get("data")?;
    let usage_obj = data.get("usage")?;
    let input_tokens = json_non_neg_i64(usage_obj, "inputTokens");
    let output_tokens = json_non_neg_i64(usage_obj, "outputTokens");
    let cache_read_tokens = json_non_neg_i64(usage_obj, "cacheReadTokens");
    let cache_creation_tokens = json_non_neg_i64(usage_obj, "cacheWriteTokens");
    if input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens <= 0 {
        return Some((seq, None));
    }
    if ts_ms < since_ts_ms {
        return Some((seq, None));
    }

    let source = data
        .get("message")
        .and_then(|m| m.get("source"))
        .unwrap_or(&Value::Null);
    let model = source
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let provider_hint = source
        .get("provider")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !is_gateway_provider_label(s))
        .map(str::to_string);
    let response_id = source
        .get("replayState")
        .and_then(|rs| rs.get("response"))
        .and_then(|r| r.get("responseId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| is_usable_response_id(s))
        .map(str::to_string);

    let started_ts_ms = extract_stream_start_ms(data, ts_ms);
    let duration_ms = started_ts_ms
        .map(|st| ts_ms.saturating_sub(st))
        .filter(|&d| d > 0);

    let rec = LocalUsageRecord {
        ext_id: format!("dsh:{}:{}", session_id, seq),
        agent_id: AGENT_ID.to_string(),
        ts_ms,
        started_ts_ms,
        response_id,
        session_id: Some(session_id.to_string()),
        effort: None,
        model,
        provider_hint,
        sub_name: None,
        usage: Usage {
            input_tokens,
            output_tokens,
            reasoning_tokens: 0,
            cache_read_tokens,
            cache_creation_tokens,
            // 实机核验：dsh inputTokens 不含 cacheReadTokens/cacheWriteTokens
            input_includes_cache: false,
            upstream_cost: 0.0,
        },
        duration_ms,
        ttft_ms: None,
        status: 0,
        error_body: String::new(),
    };
    Some((seq, Some(rec)))
}

fn scan_zstd_session(
    path: &Path,
    file_size: i64,
    mtime_ms: i64,
    cursors: &dyn CursorStore,
    since_ts_ms: i64,
    settle_before_ts_ms: i64,
    batch: &mut ScanBatch,
) {
    if file_size as u64 > MAX_ZSTD_FILE_BYTES {
        batch.warnings.push(format!(
            "跳过过大的 dsh 会话文件 ({} bytes): {}",
            file_size,
            path.display()
        ));
        return;
    }

    let source_key = path.to_string_lossy().into_owned();
    let prev = cursors.load(AGENT_ID, &source_key);
    if let Some(cur) = &prev {
        if cur.file_size == file_size && cur.mtime_ms == mtime_ms {
            return;
        }
    }

    let prev_state: DshCursorState = prev
        .as_ref()
        .and_then(|c| serde_json::from_str(&c.state_json).ok())
        .unwrap_or_default();

    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            batch
                .warnings
                .push(format!("打开 dsh 会话文件失败 ({}): {}", path.display(), e));
            return;
        }
    };
    let decoder = match zstd::stream::read::Decoder::new(file) {
        Ok(d) => d,
        Err(e) => {
            batch
                .warnings
                .push(format!("初始化 dsh zstd 解码器失败 ({}): {}", path.display(), e));
            return;
        }
    };

    let fallback_session = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let mut session_id = if !prev_state.session_id.is_empty() {
        prev_state.session_id
    } else {
        fallback_session
    };
    let mut is_seeded = prev_state.is_seeded;
    let mut end_seed_seq = prev_state.end_seed_seq;
    let mut max_seq = prev_state.processed_max_seq;
    let mut saw_unsettled = false;

    let reader = BufReader::new(decoder);
    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ev_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ev_type {
            "session" => {
                if let Some(id) = obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    session_id = id.to_string();
                }
                is_seeded = obj.get("isSeeded").and_then(|v| v.as_bool()).unwrap_or(false);
            }
            "session/end-seed" => {
                if let Some(seq) = obj.get("seq").and_then(|v| v.as_i64()) {
                    end_seed_seq = Some(seq);
                    if seq > max_seq {
                        max_seq = seq;
                    }
                }
            }
            "assistant/message" => {
                let seq = obj.get("seq").and_then(|v| v.as_i64()).unwrap_or(-1);
                if seq <= max_seq {
                    continue;
                }
                if is_seeded {
                    match end_seed_seq {
                        Some(boundary) if seq <= boundary => continue,
                        None => continue,
                        _ => {}
                    }
                }
                match parse_assistant_event(&obj, &session_id, since_ts_ms, settle_before_ts_ms) {
                    Some((parsed_seq, maybe_rec)) => {
                        if parsed_seq > max_seq {
                            max_seq = parsed_seq;
                        }
                        if let Some(rec) = maybe_rec {
                            batch.records.push(rec);
                        }
                    }
                    None => {
                        if obj
                            .get("time")
                            .and_then(parse_timestamp_ms)
                            .is_some_and(|t| t > settle_before_ts_ms)
                        {
                            saw_unsettled = true;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let (save_size, save_mtime) = if saw_unsettled {
        (0, 0)
    } else {
        (file_size, mtime_ms)
    };
    let state_json = json!({
        "processed_max_seq": max_seq,
        "session_id": session_id,
        "is_seeded": is_seeded,
        "end_seed_seq": end_seed_seq,
    })
    .to_string();

    cursors.save(&ImportCursorRow {
        agent_id: AGENT_ID.to_string(),
        source_key,
        file_size: save_size,
        mtime_ms: save_mtime,
        byte_offset: 0,
        state_json,
        updated_at: Utc::now().timestamp_millis(),
    });
}

impl UsageSource for DshUsageSource {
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
            let files = discover_files(&root, &["zstd"], Some(since_ts_ms));
            for file in files {
                if file.path.file_name().and_then(|n| n.to_str()) != Some("session.v4.jsonl.zstd")
                {
                    continue;
                }
                scan_zstd_session(
                    &file.path,
                    file.size,
                    file.mtime_ms,
                    cursors,
                    since_ts_ms,
                    settle_before_ts_ms,
                    &mut batch,
                );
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
    use std::io::Write;

    #[test]
    fn parses_zstd_session_skips_seeded_and_advances_cursor() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-dsh-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let sess_dir = dir.join("ws").join("session-abc");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let file_path = sess_dir.join("session.v4.jsonl.zstd");

        let now_ms = Utc::now().timestamp_millis();
        let t1 = now_ms - 60_000;
        let t2 = now_ms - 30_000;

        let lines = vec![
            json!({"type":"session","version":4,"id":"session-abc","createdAt":t1,"isSeeded":true}),
            json!({"type":"assistant/message","seq":2,"time":t1,"data":{"message":{"source":{"provider":"openai","model":"step-5"}},"usage":{"inputTokens":999,"outputTokens":100,"cacheReadTokens":0}}}),
            json!({"type":"session/end-seed","seq":5,"time":t1 + 100,"data":{}}),
            json!({"type":"assistant/message","seq":10,"time":t2,"data":{"message":{"id":"m1","source":{"provider":"modelswitcher-stepfun-123","model":"step-5","replayState":{"response":{"responseId":"resp_dsh_001"}}}},"usage":{"inputTokens":824,"outputTokens":108,"cacheReadTokens":22272,"totalTokens":23204},"stream":[{"type":"chunk","time":t2 - 1500}]}}),
        ];

        {
            let f = File::create(&file_path).unwrap();
            let mut enc = zstd::stream::write::Encoder::new(f, 3).unwrap();
            for ln in &lines {
                writeln!(enc, "{}", ln).unwrap();
            }
            enc.finish().unwrap();
        }

        let source = DshUsageSource::with_roots(vec![dir.clone()]);
        let cursors = MemoryCursorStore::default();
        let b1 = source.scan(&cursors, now_ms - 3_600_000, now_ms - 3_000);
        assert_eq!(b1.records.len(), 1);
        let rec = &b1.records[0];
        assert_eq!(rec.ext_id, "dsh:session-abc:10");
        assert_eq!(rec.session_id.as_deref(), Some("session-abc"));
        assert_eq!(rec.response_id.as_deref(), Some("resp_dsh_001"));
        assert_eq!(rec.model, "step-5");
        assert!(rec.provider_hint.is_none());
        assert_eq!(rec.started_ts_ms, Some(t2 - 1500));
        assert_eq!(rec.duration_ms, Some(1500));
        // R8: 含缓存总输入 = 824 + 22272 = 23096
        assert_eq!(total_input_tokens(&rec.usage), 23096);
        assert_eq!(rec.usage.output_tokens, 108);

        // 文件未变更时二次扫描返回空
        let b2 = source.scan(&cursors, now_ms - 3_600_000, now_ms - 3_000);
        assert!(b2.records.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
