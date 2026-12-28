//! Runner for scanning all registered Agent local usage sources.

use super::cursor::DbCursorStore;
use super::{pricing, AgentImportStats, DedupMode, ImportReport, LocalUsageRecord};
use crate::protocol::ir::total_input_tokens;
use crate::state::AppState;
use crate::storage::{DedupMatchKind, DedupProbe};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

const DEFAULT_LOOKBACK_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const SETTLE_WINDOW_MS: i64 = 3_000;

struct SyncingGuard<'a>(&'a AtomicBool);

impl Drop for SyncingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 扫描全部已注册 Agent 的本地用量数据源并增量入库：
/// - 使用 `AtomicBool` + RAII guard 防止并发重入；
/// - 扫描与解析磁盘文件时不持有 `app.db` 锁，仅在读写游标与写库时短锁；
/// - 自动遵守清空水位线 `usage_cleared_at_ms`（仅 `reset_cursors = true` 时清零）；
/// - 批内维护 `consumed_gateway_ids` 做 1-to-1 四级路由优先去重。
pub fn run_all(app: &AppState, reset_cursors: bool) -> ImportReport {
    if app
        .local_usage_syncing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return ImportReport {
            skipped_busy: true,
            ..Default::default()
        };
    }
    let _guard = SyncingGuard(&app.local_usage_syncing);

    let cleared_at_ms = if let Ok(db) = app.db.lock() {
        if reset_cursors {
            let _ = db.clear_import_cursors();
            let _ = db.reset_usage_cleared_at_ms();
            0
        } else {
            db.load_usage_cleared_at_ms()
        }
    } else {
        0
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    app.last_local_usage_sync_ms.store(now_ms, Ordering::SeqCst);
    let since_ts_ms = (now_ms - DEFAULT_LOOKBACK_MS).max(cleared_at_ms);
    let settle_before_ts_ms = now_ms - SETTLE_WINDOW_MS;

    let (subs, plans) = app.routing_snapshot();
    let cursor_store = DbCursorStore { db: &app.db };
    let mut report = ImportReport::default();

    for agent in crate::agents::registry().all() {
        let Some(source) = agent.local_usage_source() else {
            continue;
        };

        // 1. 磁盘扫描与解析期间不持有 app.db 锁（仅游标读取/更新各自短锁）
        let agent_id = agent.id().to_string();
        let dedup_mode = source.dedup_mode();
        let batch = source.scan(&cursor_store, since_ts_ms, settle_before_ts_ms);

        // 2. 在锁外完成费率计算与行格式化
        let mut prepared: Vec<(LocalUsageRecord, Value)> = Vec::with_capacity(batch.records.len());
        for mut rec in batch.records {
            if rec.ts_ms < since_ts_ms {
                continue;
            }
            if rec.agent_id.is_empty() {
                rec.agent_id = agent_id.clone();
            }
            let row_val = pricing::format_local_usage_row(&rec, &subs, &plans, &app.models_dev);
            prepared.push((rec, row_val));
        }

        // 3. 短锁执行四级路由优先去重校验与事务批量 upsert
        let mut skipped_id = 0usize;
        let mut skipped_session = 0usize;
        let mut skipped_window = 0usize;
        let mut upsert_res = crate::storage::UpsertUsageResult::default();
        if !prepared.is_empty() {
            if let Ok(db) = app.db.lock() {
                let mut consumed_gateway_ids: HashSet<i64> = HashSet::new();
                let mut rows_to_write = Vec::with_capacity(prepared.len());
                for (rec, row_val) in &prepared {
                    let matched = match dedup_mode {
                        DedupMode::None => None,
                        DedupMode::IntervalWindow {
                            before_ms,
                            after_ms,
                        } => {
                            let probe = DedupProbe {
                                agent_id: &rec.agent_id,
                                ts_ms: rec.ts_ms,
                                started_ts_ms: rec.started_ts_ms.unwrap_or(0),
                                before_ms,
                                after_ms,
                                total_input_tokens: total_input_tokens(&rec.usage),
                                output_tokens: rec.usage.output_tokens,
                                model: &rec.model,
                                response_id: rec.response_id.as_deref(),
                                session_id: rec.session_id.as_deref(),
                            };
                            db.find_matching_gateway_usage_id(&probe, &consumed_gateway_ids)
                                .ok()
                                .flatten()
                        }
                    };
                    if let Some((gw_id, kind)) = matched {
                        consumed_gateway_ids.insert(gw_id);
                        match kind {
                            DedupMatchKind::ResponseId => skipped_id += 1,
                            DedupMatchKind::SessionWindow => skipped_session += 1,
                            DedupMatchKind::IntervalWindow => skipped_window += 1,
                        }
                    } else {
                        rows_to_write.push(row_val.clone());
                    }
                }

                if !rows_to_write.is_empty() {
                    if let Ok(res) = db.upsert_local_usage_batch(&rows_to_write) {
                        upsert_res = res;
                    }
                }
            }
        }

        let skipped_dedup = skipped_id + skipped_session + skipped_window;
        let scanned = prepared.len();
        report.total_scanned += scanned;
        report.total_inserted += upsert_res.inserted;
        report.total_updated += upsert_res.updated;
        report.total_skipped_dedup += skipped_dedup;
        report.total_skipped_dedup_id += skipped_id;
        report.total_skipped_dedup_session += skipped_session;
        report.total_skipped_dedup_window += skipped_window;

        report.agents.push(AgentImportStats {
            agent_id,
            scanned,
            inserted: upsert_res.inserted,
            updated: upsert_res.updated,
            skipped_dedup,
            skipped_dedup_id: skipped_id,
            skipped_dedup_session: skipped_session,
            skipped_dedup_window: skipped_window,
            warnings: batch.warnings,
        });
    }

    if report.total_inserted + report.total_updated > 0 {
        app.emit_usage_updated(Value::Null);
    }

    report
}
