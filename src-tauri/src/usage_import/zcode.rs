//! ZCode (`${ZCODE_HOME:-~/.zcode}/cli/db/db.sqlite`) 只读 SQLite 增量解析器。
//!
//! 仅读取 `model_usage` 表的已完成行（`status = 'completed'`），通过 `sqlite_master` 与
//! `PRAGMA table_info` 防御性探测列名，不读取 prompt/content 大文本列。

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

const AGENT_ID: &str = "zcode";

#[derive(Clone, Debug, Default)]
pub struct ZcodeUsageSource {
    db_paths_override: Option<Vec<PathBuf>>,
}

impl ZcodeUsageSource {
    #[allow(dead_code)]
    pub fn with_db_paths(paths: Vec<PathBuf>) -> Self {
        Self {
            db_paths_override: Some(paths),
        }
    }

    fn candidate_dbs(&self) -> Vec<PathBuf> {
        if let Some(ref ps) = self.db_paths_override {
            return ps.clone();
        }
        let mut out = Vec::new();
        if let Ok(raw) = std::env::var("ZCODE_HOME") {
            for seg in raw.split(',') {
                let s = seg.trim();
                if !s.is_empty() {
                    out.push(expand_home(s).join("cli/db/db.sqlite"));
                }
            }
        }
        out.push(expand_home("~/.zcode/cli/db/db.sqlite"));
        out
    }
}

fn pick_col<'a>(cols: &std::collections::HashSet<String>, candidates: &[&'a str]) -> Option<&'a str> {
    candidates.iter().copied().find(|c| cols.contains(*c))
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
                .push(format!("打开 ZCode SQLite 失败 ({}): {}", db_path.display(), e));
            return;
        }
    };
    if !table_exists(&conn, "model_usage") {
        return;
    }
    let cols = table_columns(&conn, "model_usage");
    let Some(id_col) = pick_col(&cols, &["id"]) else {
        return;
    };
    let Some(ts_col) = pick_col(&cols, &["completed_at", "finished_at", "updated_at", "created_at"]) else {
        return;
    };
    let sid_col = pick_col(&cols, &["session_id"]).unwrap_or("''");
    let model_col = pick_col(&cols, &["model", "model_id"]).unwrap_or("''");
    let in_col = pick_col(&cols, &["input_tokens", "prompt_tokens"]).unwrap_or("0");
    let out_col = pick_col(&cols, &["output_tokens", "completion_tokens"]).unwrap_or("0");
    let cr_col = pick_col(&cols, &["cache_read_tokens", "cached_tokens"]).unwrap_or("0");
    let cw_col = pick_col(&cols, &["cache_creation_tokens", "cache_write_tokens"]).unwrap_or("0");
    let status_where = if cols.contains("status") {
        "AND status = 'completed'"
    } else {
        ""
    };

    let sql = format!(
        "SELECT {}, {}, {}, {}, {}, {}, {}, {} FROM model_usage WHERE {} >= ?1 {} ORDER BY {} ASC, {} ASC",
        id_col, ts_col, sid_col, model_col, in_col, out_col, cr_col, cw_col, ts_col, status_where, ts_col, id_col
    );
    let mut stmt = match conn.prepare(&sql) {
        Ok(s) => s,
        Err(e) => {
            batch
                .warnings
                .push(format!("查询 ZCode model_usage 表失败: {}", e));
            return;
        }
    };
    let Ok(mut rows) = stmt.query(params![query_since]) else {
        return;
    };

    let mut max_ts = last_ts_ms;
    while let Ok(Some(row)) = rows.next() {
        let Ok(row_id) = row.get::<_, String>(0) else {
            continue;
        };
        let raw_ts: i64 = row.get(1).unwrap_or(0);
        let ts_ms = if raw_ts > 0 {
            parse_timestamp_ms(&json!(raw_ts)).unwrap_or(0)
        } else {
            0
        };
        if ts_ms < since_ts_ms || ts_ms > settle_before_ts_ms {
            continue;
        }
        let sid: String = row.get::<_, Option<String>>(2).ok().flatten().unwrap_or_default();
        let model: String = row.get::<_, Option<String>>(3).ok().flatten().unwrap_or_default();
        let input_tokens = row.get::<_, Option<i64>>(4).ok().flatten().unwrap_or(0).max(0);
        let output_tokens = row.get::<_, Option<i64>>(5).ok().flatten().unwrap_or(0).max(0);
        let cache_read_tokens = row.get::<_, Option<i64>>(6).ok().flatten().unwrap_or(0).max(0);
        let cache_creation_tokens = row.get::<_, Option<i64>>(7).ok().flatten().unwrap_or(0).max(0);
        if input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens <= 0 {
            continue;
        }

        max_ts = max_ts.max(ts_ms);
        batch.records.push(LocalUsageRecord {
            ext_id: format!("zcode:{}", row_id),
            agent_id: AGENT_ID.to_string(),
            ts_ms,
            started_ts_ms: None,
            response_id: None,
            session_id: (!sid.trim().is_empty()).then(|| sid.trim().to_string()),
            effort: None,
            model: model.trim().to_string(),
            provider_hint: Some("zhipu".to_string()),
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

impl UsageSource for ZcodeUsageSource {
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
        for db_path in self.candidate_dbs() {
            if db_path.is_file() {
                scan_db(&db_path, cursors, since_ts_ms, settle_before_ts_ms, &mut batch);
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
    use rusqlite::Connection;

    #[test]
    fn reads_only_completed_rows_from_zcode_sqlite() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-zcode-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("db.sqlite");
        let ts = Utc::now().timestamp_millis() - 25_000;
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE model_usage (
                    id TEXT PRIMARY KEY,
                    session_id TEXT,
                    model TEXT,
                    status TEXT,
                    completed_at INTEGER,
                    input_tokens INTEGER,
                    output_tokens INTEGER,
                    cache_read_tokens INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO model_usage VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params!["u1", "zs1", "glm-4.6", "completed", ts, 100, 40, 200],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO model_usage VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params!["u2", "zs1", "glm-4.6", "pending", ts, 999, 999, 0],
            )
            .unwrap();
        }

        let source = ZcodeUsageSource::with_db_paths(vec![db_path]);
        let cursors = MemoryCursorStore::default();
        let batch = source.scan(&cursors, ts - 10_000, Utc::now().timestamp_millis() - 3_000);
        assert_eq!(batch.records.len(), 1);
        assert_eq!(batch.records[0].ext_id, "zcode:u1");
        assert_eq!(batch.records[0].session_id.as_deref(), Some("zs1"));
        assert_eq!(total_input_tokens(&batch.records[0].usage), 300);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
