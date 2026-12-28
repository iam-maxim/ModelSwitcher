//! MiMo Code (`~/.local/share/mimocode/mimocode.db` 及 `$MIMOCODE_HOME`) 只读 SQLite 增量解析器。
//!
//! 仅读取 `message` / `session_message` 表的元数据与用量 JSON，跳过 `part` 大文本表。

use crate::paths::expand_home;
use crate::protocol::ir::Usage;
use crate::storage::ImportCursorRow;
use crate::usage_import::jsonl::parse_timestamp_ms;
use crate::usage_import::sqlite_util::{
    open_readonly_sqlite, table_columns, table_exists, wal_combined_fingerprint,
};
use crate::usage_import::{CursorStore, DedupMode, LocalUsageRecord, ScanBatch, UsageSource};
use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const AGENT_ID: &str = "mimocode";

#[derive(Clone, Debug, Default)]
pub struct MimoCodeUsageSource {
    db_path_override: Option<PathBuf>,
}

impl MimoCodeUsageSource {
    #[allow(dead_code)]
    pub fn with_db_path(path: PathBuf) -> Self {
        Self {
            db_path_override: Some(path),
        }
    }

    fn candidate_dbs(&self) -> Vec<PathBuf> {
        if let Some(ref p) = self.db_path_override {
            return vec![p.clone()];
        }
        let mut out = Vec::new();
        if let Ok(raw) = std::env::var("MIMOCODE_HOME") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                out.push(expand_home(trimmed).join("mimocode.db"));
            }
        }
        out.push(expand_home("~/.local/share/mimocode/mimocode.db"));
        out
    }
}

fn json_i64(val: Option<&Value>) -> i64 {
    val.and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().map(|u| u.min(i64::MAX as u64) as i64))
            .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64))
    })
    .unwrap_or(0)
    .max(0)
}

fn scan_db(
    db_path: &Path,
    cursors: &dyn CursorStore,
    since_ts_ms: i64,
    settle_before_ts_ms: i64,
    batch: &mut ScanBatch,
) {
    let Some((mtime_ms, file_size)) = wal_combined_fingerprint(db_path) else {
        return;
    };
    let source_key = db_path.to_string_lossy().into_owned();
    let prev = cursors.load(AGENT_ID, &source_key);
    if let Some(cur) = &prev {
        if cur.mtime_ms == mtime_ms && cur.file_size == file_size {
            return;
        }
    }
    let last_ts_ms = prev
        .as_ref()
        .and_then(|c| serde_json::from_str::<Value>(&c.state_json).ok())
        .and_then(|v| v.get("last_ts_ms").and_then(|n| n.as_i64()))
        .unwrap_or(0);
    let query_since = last_ts_ms.saturating_sub(5_000).max(since_ts_ms);

    let conn = match open_readonly_sqlite(db_path) {
        Ok(c) => c,
        Err(e) => {
            batch
                .warnings
                .push(format!("打开 MiMo Code SQLite 失败 ({}): {}", db_path.display(), e));
            return;
        }
    };

    let table = if table_exists(&conn, "message") {
        "message"
    } else if table_exists(&conn, "session_message") {
        "session_message"
    } else {
        return;
    };
    let cols = table_columns(&conn, table);
    if !cols.contains("id") || !cols.contains("data") {
        return;
    }
    let ts_expr = if cols.contains("time_updated") && cols.contains("time_created") {
        "COALESCE(time_updated, time_created)"
    } else if cols.contains("time_created") {
        "time_created"
    } else if cols.contains("time") {
        "time"
    } else {
        return;
    };
    let session_col = if cols.contains("session_id") {
        "session_id"
    } else {
        "''"
    };

    let sql = format!(
        "SELECT id, {}, data, {} FROM {} WHERE {} >= ?1 ORDER BY {} ASC, id ASC",
        ts_expr, session_col, table, ts_expr, ts_expr
    );
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(e) => {
            batch
                .warnings
                .push(format!("查询 MiMo Code {} 表失败: {}", table, e));
            return;
        }
    };
    let Ok(mut rows) = stmt.query(params![query_since]) else {
        return;
    };

    let mut max_ts = last_ts_ms;
    while let Ok(Some(row)) = rows.next() {
        let Ok(msg_id) = row.get::<_, String>(0) else {
            continue;
        };
        let raw_ts: i64 = row.get(1).unwrap_or(0);
        let Ok(data_raw) = row.get::<_, String>(2) else {
            continue;
        };
        let col_sid: String = row.get::<_, Option<String>>(3).ok().flatten().unwrap_or_default();
        let Ok(data) = serde_json::from_str::<Value>(&data_raw) else {
            continue;
        };
        if let Some(role) = data.get("role").and_then(|v| v.as_str()) {
            if role != "assistant" {
                continue;
            }
        }
        let ts_ms = data
            .get("time")
            .and_then(|t| t.get("created"))
            .and_then(parse_timestamp_ms)
            .or_else(|| (raw_ts > 0).then(|| parse_timestamp_ms(&json!(raw_ts))).flatten())
            .unwrap_or(0);
        if ts_ms < since_ts_ms || ts_ms > settle_before_ts_ms {
            continue;
        }
        let tokens = data.get("tokens").or_else(|| data.get("usage"));
        let input_tokens = json_i64(tokens.and_then(|t| t.get("input")));
        let output_tokens = json_i64(tokens.and_then(|t| t.get("output")));
        let cache_read_tokens = json_i64(
            tokens
                .and_then(|t| t.get("cache"))
                .and_then(|c| c.get("read")),
        );
        let cache_creation_tokens = json_i64(
            tokens
                .and_then(|t| t.get("cache"))
                .and_then(|c| c.get("write")),
        );
        if input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens <= 0 {
            continue;
        }

        max_ts = max_ts.max(ts_ms);
        let model = data
            .get("modelID")
            .or_else(|| data.get("model"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let sid = data
            .get("sessionID")
            .or_else(|| data.get("session_id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!col_sid.trim().is_empty()).then(|| col_sid.trim().to_string()));

        batch.records.push(LocalUsageRecord {
            ext_id: format!("mimocode:{}", msg_id),
            agent_id: AGENT_ID.to_string(),
            ts_ms,
            started_ts_ms: Some(ts_ms),
            response_id: None,
            session_id: sid,
            effort: None,
            model,
            provider_hint: Some("xiaomi".to_string()),
            sub_name: None,
            usage: Usage {
                input_tokens,
                output_tokens,
                reasoning_tokens: 0,
                cache_read_tokens,
                cache_creation_tokens,
                input_includes_cache: false,
                upstream_cost: data
                    .get("cost")
                    .and_then(|v| v.as_f64())
                    .filter(|c| c.is_finite() && *c > 0.0)
                    .unwrap_or(0.0),
            },
            duration_ms: None,
            ttft_ms: None,
            status: 0,
            error_body: String::new(),
        });
    }

    cursors.save(&ImportCursorRow {
        agent_id: AGENT_ID.to_string(),
        source_key,
        file_size,
        mtime_ms,
        byte_offset: 0,
        state_json: json!({ "last_ts_ms": max_ts }).to_string(),
        updated_at: Utc::now().timestamp_millis(),
    });
}

impl UsageSource for MimoCodeUsageSource {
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
        if let Some(db_path) = self.candidate_dbs().into_iter().find(|p| p.is_file()) {
            scan_db(&db_path, cursors, since_ts_ms, settle_before_ts_ms, &mut batch);
        }
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ir::total_input_tokens;
    use crate::usage_import::MemoryCursorStore;
    use rusqlite::Connection;

    #[test]
    fn reads_mimocode_sqlite_readonly_and_incremental() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-mimocode-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("mimocode.db");
        let ts = Utc::now().timestamp_millis() - 25_000;
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);",
            )
            .unwrap();
            let payload = json!({
                "role": "assistant",
                "modelID": "mimo-v2-flash",
                "time": { "created": ts },
                "tokens": { "input": 120, "output": 30, "cache": { "read": 280, "write": 0 } }
            });
            conn.execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?4, ?5)",
                params!["m-1", "ses-mimo", ts, ts, payload.to_string()],
            )
            .unwrap();
        }

        let source = MimoCodeUsageSource::with_db_path(db_path);
        let cursors = MemoryCursorStore::default();
        let b1 = source.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() - 3_000);
        assert_eq!(b1.records.len(), 1);
        assert_eq!(b1.records[0].ext_id, "mimocode:m-1");
        assert_eq!(b1.records[0].session_id.as_deref(), Some("ses-mimo"));
        assert_eq!(total_input_tokens(&b1.records[0].usage), 400);

        let b2 = source.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() - 3_000);
        assert!(b2.records.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
