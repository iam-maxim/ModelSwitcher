//! Usage logs, local-import cursors, and four-level route-first deduplication.

use super::Db;
use crate::protocol::is_usable_response_id;
use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;

/// List/analytics queries intentionally omit `error_body` and `request_body`:
/// those prompt/response payloads are loaded on demand via `load_usage_log_bodies`.
const USAGE_LOG_SELECT_COLS: &str =
    "id, time, agent, sub, model, cost, input, output, cache, cache_pct, speed, ttft, date, http_status, '' AS error_body, source, ts_ms, started_ts_ms, response_id, session_id, session_id_kind, effort, '' AS request_body";
const MAX_USAGE_LOG_ROWS: i64 = 50_000;

/// 清空统计时记录在 `settings` 表中的水位线时间戳键（UTC epoch ms）。
pub const SETTING_USAGE_CLEARED_AT_MS: &str = "usage_cleared_at_ms";

/// L4 反向覆盖匹配默认区间窗参数。
const L4_BEFORE_MS: i64 = 20_000;
const L4_AFTER_MS: i64 = 25_000;
const L4_LOOKBACK_MS: i64 = 60_000;
const L4_LOOKAHEAD_MS: i64 = 60_000;

/// L1 响应 ID 匹配允许的时间差上限（5 分钟）。
const L1_MAX_TIME_DIFF_MS: i64 = 300_000;

/// L2/L3 查询候选网关行时，向未来扩展的最大流式耗时窗口（30 分钟）。
const MAX_GATEWAY_DURATION_LOOKAHEAD_MS: i64 = 1_800_000;

/// 本地增量导入游标行。
#[derive(Clone, Debug, Default)]
pub struct ImportCursorRow {
    pub agent_id: String,
    pub source_key: String,
    pub file_size: i64,
    pub mtime_ms: i64,
    pub byte_offset: i64,
    pub state_json: String,
    pub updated_at: i64,
}

/// 批量 upsert 本地用量日志的统计结果。
#[derive(Clone, Debug, Default)]
pub struct UpsertUsageResult {
    pub inserted: usize,
    pub updated: usize,
}

/// 去重命中级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DedupMatchKind {
    ResponseId,
    SessionWindow,
    IntervalWindow,
}

/// 向去重引擎查询匹配的待入库本地记录特征。
#[derive(Clone, Debug)]
pub struct DedupProbe<'a> {
    pub agent_id: &'a str,
    pub ts_ms: i64,
    pub started_ts_ms: i64,
    pub before_ms: i64,
    pub after_ms: i64,
    pub total_input_tokens: i64,
    pub output_tokens: i64,
    pub model: &'a str,
    pub response_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

/// 返回共享目录/跨 Agent 关联组（统一小写）。
pub fn equivalent_agents(agent_id: &str) -> Vec<String> {
    let low = agent_id.trim().to_ascii_lowercase();
    match low.as_str() {
        "claude" | "claude-desktop" => vec!["claude".to_string(), "claude-desktop".to_string()],
        other => vec![other.to_string()],
    }
}

fn push_source_filter_clause(clauses: &mut Vec<String>, source_filter: &str) {
    match source_filter.trim().to_ascii_lowercase().as_str() {
        "gateway" | "route" => {
            clauses.push("COALESCE(NULLIF(source, ''), 'gateway') = 'gateway'".to_string());
        }
        "local" => {
            clauses.push("source = 'local'".to_string());
        }
        _ => {}
    }
}

fn push_agent_in_clause(
    clauses: &mut Vec<String>,
    bind_vals: &mut Vec<rusqlite::types::Value>,
    agent_names: &[String],
) {
    if !agent_names.is_empty() {
        let placeholders = vec!["?"; agent_names.len()].join(", ");
        clauses.push(format!("LOWER(COALESCE(agent, '')) IN ({})", placeholders));
        for name in agent_names {
            bind_vals.push(rusqlite::types::Value::Text(name.to_lowercase()));
        }
    }
}

fn normalize_model_for_dedup(model: &str) -> String {
    let trimmed = model.trim().to_ascii_lowercase();
    let stripped = trimmed
        .split_once('@')
        .map(|(head, _)| head)
        .unwrap_or(trimmed.as_str());
    stripped.trim().to_string()
}

fn models_compatible(a: &str, b: &str) -> bool {
    let na = normalize_model_for_dedup(a);
    let nb = normalize_model_for_dedup(b);
    if na.is_empty() || nb.is_empty() || na == "-" || nb == "-" {
        return true;
    }
    na == nb || na.contains(&nb) || nb.contains(&na)
}

fn parse_stored_tokens(raw: &str) -> i64 {
    let mut txt = raw.trim().to_uppercase().replace(',', "");
    let mut mult = 1.0f64;
    if txt.ends_with('K') {
        mult = 1e3;
        txt.pop();
    } else if txt.ends_with('M') {
        mult = 1e6;
        txt.pop();
    } else if txt.ends_with('B') {
        mult = 1e9;
        txt.pop();
    }
    let val = txt
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0)
        * mult;
    if !val.is_finite() || val <= 0.0 {
        0
    } else if val >= i64::MAX as f64 {
        i64::MAX
    } else {
        val.round() as i64
    }
}

fn tokens_match(row_in: i64, row_out: i64, rec_in: i64, rec_out: i64) -> bool {
    let out_ok = if row_out == rec_out {
        true
    } else {
        let max_out = row_out.max(rec_out);
        let diff = (row_out - rec_out).abs();
        let tol = 4i64.max((max_out as f64 * 0.02).round() as i64);
        diff <= tol
    };
    if !out_ok {
        return false;
    }
    if row_in == rec_in {
        true
    } else {
        let max_in = row_in.max(rec_in).max(1);
        let diff = (row_in - rec_in).abs();
        diff <= 128 && (diff as f64 / max_in as f64) <= 0.05
    }
}

fn in_gateway_interval(
    gw_started: i64,
    gw_ts: i64,
    rec_ts: i64,
    before_ms: i64,
    after_ms: i64,
) -> bool {
    let eff_start = if gw_started > 0 {
        gw_started.min(gw_ts)
    } else {
        gw_ts
    };
    rec_ts >= eff_start.saturating_sub(before_ms) && rec_ts <= gw_ts.saturating_add(after_ms)
}

fn sql_in_placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

impl Db {
    pub fn load_usage_logs(&self, limit: i64) -> rusqlite::Result<Vec<Value>> {
        let sql = format!(
            "SELECT {} FROM usage_logs ORDER BY ts_ms DESC, id DESC LIMIT ?1",
            USAGE_LOG_SELECT_COLS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit], row_to_usage_json)?;
        let mut out = vec![];
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn load_usage_logs_page(
        &self,
        agent_names: &[String],
        since_ts_ms: Option<i64>,
        until_ts_ms: Option<i64>,
        source_filter: &str,
        limit: i64,
        offset: i64,
    ) -> rusqlite::Result<(Vec<Value>, i64)> {
        let mut clauses: Vec<String> = vec![];
        let mut bind_vals: Vec<rusqlite::types::Value> = vec![];

        if let Some(since) = since_ts_ms {
            clauses.push("ts_ms >= ?".to_string());
            bind_vals.push(rusqlite::types::Value::Integer(since));
        }
        if let Some(until) = until_ts_ms {
            clauses.push("ts_ms < ?".to_string());
            bind_vals.push(rusqlite::types::Value::Integer(until));
        }
        push_agent_in_clause(&mut clauses, &mut bind_vals, agent_names);
        push_source_filter_clause(&mut clauses, source_filter);

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let count_sql = format!("SELECT COUNT(*) FROM usage_logs {}", where_sql);
        let total: i64 = self.conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(bind_vals.iter()),
            |r| r.get(0),
        )?;

        let data_sql = format!(
            "SELECT {} FROM usage_logs {} ORDER BY ts_ms DESC, id DESC LIMIT ? OFFSET ?",
            USAGE_LOG_SELECT_COLS, where_sql
        );
        let mut stmt = self.conn.prepare(&data_sql)?;
        let mut all_params = bind_vals;
        all_params.push(rusqlite::types::Value::Integer(limit));
        all_params.push(rusqlite::types::Value::Integer(offset));

        let rows = stmt.query_map(rusqlite::params_from_iter(all_params), row_to_usage_json)?;
        let mut out = vec![];
        for r in rows {
            out.push(r?);
        }
        Ok((out, total))
    }

    pub fn load_usage_logs_filtered(
        &self,
        agent_names: &[String],
        since_ts_ms: Option<i64>,
        until_ts_ms: Option<i64>,
        source_filter: &str,
        limit: i64,
    ) -> rusqlite::Result<Vec<Value>> {
        let mut clauses: Vec<String> = vec![];
        let mut bind_vals: Vec<rusqlite::types::Value> = vec![];

        if let Some(since) = since_ts_ms {
            clauses.push("ts_ms >= ?".to_string());
            bind_vals.push(rusqlite::types::Value::Integer(since));
        }
        if let Some(until) = until_ts_ms {
            clauses.push("ts_ms < ?".to_string());
            bind_vals.push(rusqlite::types::Value::Integer(until));
        }
        push_agent_in_clause(&mut clauses, &mut bind_vals, agent_names);
        push_source_filter_clause(&mut clauses, source_filter);

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT {} FROM usage_logs {} ORDER BY ts_ms DESC, id DESC LIMIT ?",
            USAGE_LOG_SELECT_COLS, where_sql
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut all_params = bind_vals;
        all_params.push(rusqlite::types::Value::Integer(limit));

        let rows = stmt.query_map(rusqlite::params_from_iter(all_params), row_to_usage_json)?;
        let mut out = vec![];
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 方向一（L1 → L2 → L3）：为待入库的本地记录查找匹配的网关记录 ID。
    /// 通过 `excluded_ids` 支持批内 1-to-1 配对，避免 1 条网关记录吞掉多条并发本地请求。
    pub fn find_matching_gateway_usage_id(
        &self,
        probe: &DedupProbe<'_>,
        excluded_ids: &HashSet<i64>,
    ) -> rusqlite::Result<Option<(i64, DedupMatchKind)>> {
        let eq_agents = equivalent_agents(probe.agent_id);
        let placeholders = sql_in_placeholders(eq_agents.len());

        // L1：精确响应 ID（仅限模型响应 ID，固定限定在关联 Agent 组与 5 分钟内）
        if let Some(resp_id) = probe.response_id.map(str::trim).filter(|s| is_usable_response_id(s)) {
            let sql = format!(
                "SELECT id FROM usage_logs
                 WHERE COALESCE(NULLIF(source, ''), 'gateway') = 'gateway'
                   AND response_id = ?
                   AND LOWER(COALESCE(agent, '')) IN ({})
                   AND ts_ms >= ? AND ts_ms <= ?
                 ORDER BY ABS(ts_ms - ?) ASC
                 LIMIT 8",
                placeholders
            );
            let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(eq_agents.len() + 4);
            params_vec.push(rusqlite::types::Value::Text(resp_id.to_string()));
            for a in &eq_agents {
                params_vec.push(rusqlite::types::Value::Text(a.clone()));
            }
            params_vec.push(rusqlite::types::Value::Integer(
                probe.ts_ms.saturating_sub(L1_MAX_TIME_DIFF_MS),
            ));
            params_vec.push(rusqlite::types::Value::Integer(
                probe.ts_ms.saturating_add(L1_MAX_TIME_DIFF_MS),
            ));
            params_vec.push(rusqlite::types::Value::Integer(probe.ts_ms));

            let mut stmt = self.conn.prepare(&sql)?;
            let ids = stmt.query_map(rusqlite::params_from_iter(params_vec), |r| r.get::<_, i64>(0))?;
            for id_res in ids {
                let id = id_res?;
                if !excluded_ids.contains(&id) {
                    return Ok(Some((id, DedupMatchKind::ResponseId)));
                }
            }
        }

        let gw_ts_lo = probe.ts_ms.saturating_sub(probe.after_ms);
        let gw_ts_hi = probe
            .ts_ms
            .saturating_add(MAX_GATEWAY_DURATION_LOOKAHEAD_MS);

        // L2：显式会话 ID + 区间窗 + 模型/Token 容差
        if let Some(sid) = probe.session_id.map(str::trim).filter(|s| !s.is_empty()) {
            let sql = format!(
                "SELECT id, started_ts_ms, ts_ms, COALESCE(model, ''), COALESCE(input, ''), COALESCE(output, '')
                 FROM usage_logs
                 WHERE COALESCE(NULLIF(source, ''), 'gateway') = 'gateway'
                   AND session_id_kind = 'explicit'
                   AND session_id = ?
                   AND LOWER(COALESCE(agent, '')) IN ({})
                   AND ts_ms >= ? AND ts_ms <= ?
                 ORDER BY ABS(ts_ms - ?) ASC
                 LIMIT 16",
                placeholders
            );
            let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(eq_agents.len() + 4);
            params_vec.push(rusqlite::types::Value::Text(sid.to_string()));
            for a in &eq_agents {
                params_vec.push(rusqlite::types::Value::Text(a.clone()));
            }
            params_vec.push(rusqlite::types::Value::Integer(gw_ts_lo));
            params_vec.push(rusqlite::types::Value::Integer(gw_ts_hi));
            params_vec.push(rusqlite::types::Value::Integer(probe.ts_ms));

            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            for row_res in rows {
                let (id, gw_started, gw_ts, gw_model, gw_in, gw_out) = row_res?;
                if excluded_ids.contains(&id) {
                    continue;
                }
                let rec_ts_hit = in_gateway_interval(
                    gw_started,
                    gw_ts,
                    probe.ts_ms,
                    probe.before_ms,
                    probe.after_ms,
                ) || (probe.started_ts_ms > 0
                    && in_gateway_interval(
                        gw_started,
                        gw_ts,
                        probe.started_ts_ms,
                        probe.before_ms,
                        probe.after_ms,
                    ));
                if !rec_ts_hit {
                    continue;
                }
                if !models_compatible(&gw_model, probe.model) {
                    continue;
                }
                if tokens_match(
                    parse_stored_tokens(&gw_in),
                    parse_stored_tokens(&gw_out),
                    probe.total_input_tokens,
                    probe.output_tokens,
                ) {
                    return Ok(Some((id, DedupMatchKind::SessionWindow)));
                }
            }
        }

        // L3：关联 Agent 组 + 区间窗 + 模型/Token 容差（兜底）
        let agent_clauses = sql_in_placeholders(eq_agents.len());
        let sql = format!(
            "SELECT id, started_ts_ms, ts_ms, COALESCE(model, ''), COALESCE(input, ''), COALESCE(output, '')
             FROM usage_logs
             WHERE agent IN ({})
               AND source = 'gateway'
               AND ts_ms >= ? AND ts_ms <= ?
             ORDER BY ABS(ts_ms - ?) ASC
             LIMIT 32",
            agent_clauses
        );
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(eq_agents.len() + 3);
        for a in &eq_agents {
            params_vec.push(rusqlite::types::Value::Text(a.clone()));
        }
        params_vec.push(rusqlite::types::Value::Integer(gw_ts_lo));
        params_vec.push(rusqlite::types::Value::Integer(gw_ts_hi));
        params_vec.push(rusqlite::types::Value::Integer(probe.ts_ms));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        for row_res in rows {
            let (id, gw_started, gw_ts, gw_model, gw_in, gw_out) = row_res?;
            if excluded_ids.contains(&id) {
                continue;
            }
            let rec_ts_hit = in_gateway_interval(
                gw_started,
                gw_ts,
                probe.ts_ms,
                probe.before_ms,
                probe.after_ms,
            ) || (probe.started_ts_ms > 0
                && in_gateway_interval(
                    gw_started,
                    gw_ts,
                    probe.started_ts_ms,
                    probe.before_ms,
                    probe.after_ms,
                ));
            if !rec_ts_hit {
                continue;
            }
            if !models_compatible(&gw_model, probe.model) {
                continue;
            }
            if tokens_match(
                parse_stored_tokens(&gw_in),
                parse_stored_tokens(&gw_out),
                probe.total_input_tokens,
                probe.output_tokens,
            ) {
                return Ok(Some((id, DedupMatchKind::IntervalWindow)));
            }
        }

        Ok(None)
    }

    pub fn insert_usage_log(&self, e: &Value) -> rusqlite::Result<i64> {
        let date = e["date"].as_str().unwrap_or_default();
        let time = e["time"].as_str().unwrap_or_default();
        let source = e
            .get("source")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("gateway");
        let agent = e["agent"].as_str().unwrap_or_default();
        let model = e["model"].as_str().unwrap_or_default();
        let in_str = e["input"].as_str().unwrap_or_default();
        let out_str = e["output"].as_str().unwrap_or_default();
        let ext_id: Option<&str> = e
            .get("extId")
            .or_else(|| e.get("ext_id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let session_id: Option<&str> = e
            .get("sessionId")
            .or_else(|| e.get("session_id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let session_id_kind = e
            .get("sessionIdKind")
            .or_else(|| e.get("session_id_kind"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        let response_id: Option<&str> = e
            .get("responseId")
            .or_else(|| e.get("response_id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| is_usable_response_id(s));
        let ts_ms = resolve_entry_ts_ms(e, date, time);
        let started_ts_ms = e
            .get("startedTsMs")
            .or_else(|| e.get("started_ts_ms"))
            .and_then(|v| v.as_i64())
            .filter(|&n| n > 0)
            .unwrap_or(if source == "gateway" { ts_ms } else { 0 });
        let status = e.get("status").and_then(|v| v.as_i64()).unwrap_or(200);
        let effort: Option<&str> = e
            .get("effort")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());

        let tx = self.conn.unchecked_transaction()?;
        if source == "gateway" {
            let eff_start = if started_ts_ms > 0 {
                started_ts_ms.min(ts_ms)
            } else {
                ts_ms
            };
            if let Some(local_id) = find_conflicting_local_row_tx(
                &tx,
                agent,
                eff_start,
                ts_ms,
                response_id,
                session_id,
                session_id_kind,
                model,
                parse_stored_tokens(in_str),
                parse_stored_tokens(out_str),
            )? {
                tx.execute("DELETE FROM usage_logs WHERE id = ?1", params![local_id])?;
            }
        }

        tx.execute(
            "INSERT INTO usage_logs (time, agent, sub, model, cost, input, output, cache, cache_pct, speed, ttft, date, http_status, error_body, source, ext_id, ts_ms, started_ts_ms, response_id, session_id, session_id_kind, effort, request_body)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)",
            params![
                time,
                agent,
                e["sub"].as_str().unwrap_or_default(),
                model,
                e["cost"].as_str().unwrap_or_default(),
                in_str,
                out_str,
                e["cache"].as_str().unwrap_or_default(),
                e["cachePct"].as_str().unwrap_or_default(),
                e["speed"].as_str().unwrap_or_default(),
                e["ttft"].as_str().unwrap_or_default(),
                date,
                status,
                e["errorBody"].as_str().unwrap_or_default(),
                source,
                ext_id,
                ts_ms,
                started_ts_ms,
                response_id,
                session_id,
                session_id_kind,
                effort,
                e["requestBody"].as_str().unwrap_or_default(),
            ],
        )?;
        let id = tx.last_insert_rowid();
        if id % 100 == 0 {
            let _ = tx.execute(
                "DELETE FROM usage_logs WHERE id IN (
                    SELECT id FROM usage_logs ORDER BY ts_ms DESC, id DESC LIMIT -1 OFFSET ?1
                )",
                params![MAX_USAGE_LOG_ROWS],
            );
        }
        tx.commit()?;
        Ok(id)
    }

    /// 事务内批量按 `ext_id` 幂等写入本地用量行。
    pub fn upsert_local_usage_batch(&self, rows: &[Value]) -> rusqlite::Result<UpsertUsageResult> {
        let mut res = UpsertUsageResult::default();
        if rows.is_empty() {
            return Ok(res);
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut find_stmt = tx.prepare("SELECT id FROM usage_logs WHERE ext_id = ?1 LIMIT 1")?;
            let mut update_stmt = tx.prepare(
                "UPDATE usage_logs SET
                    time = ?1, agent = ?2, sub = ?3, model = ?4, cost = ?5,
                    input = ?6, output = ?7, cache = ?8, cache_pct = ?9, speed = ?10,
                    ttft = ?11, date = ?12, http_status = ?13, error_body = ?14,
                    ts_ms = ?15, started_ts_ms = ?16, response_id = ?17,
                    session_id = ?18, effort = ?19
                 WHERE id = ?20",
            )?;
            let mut insert_stmt = tx.prepare(
                "INSERT INTO usage_logs (
                    time, agent, sub, model, cost, input, output, cache, cache_pct, speed,
                    ttft, date, http_status, error_body, source, ext_id, ts_ms, started_ts_ms,
                    response_id, session_id, session_id_kind, effort, request_body
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,'local',?15,?16,?17,?18,?19,'explicit',?20,'')",
            )?;

            for e in rows {
                let date = e["date"].as_str().unwrap_or_default();
                let time = e["time"].as_str().unwrap_or_default();
                let ext_id = e
                    .get("extId")
                    .or_else(|| e.get("ext_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                let ts_ms = resolve_entry_ts_ms(e, date, time);
                let started_ts_ms = e
                    .get("startedTsMs")
                    .or_else(|| e.get("started_ts_ms"))
                    .and_then(|v| v.as_i64())
                    .filter(|&n| n > 0)
                    .unwrap_or(0);
                let response_id = e
                    .get("responseId")
                    .or_else(|| e.get("response_id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| is_usable_response_id(s));
                let session_id = e
                    .get("sessionId")
                    .or_else(|| e.get("session_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                let effort = e
                    .get("effort")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                let status = e.get("status").and_then(|v| v.as_i64()).unwrap_or(0);

                let existing_id: Option<i64> = if let Some(eid) = ext_id {
                    find_stmt
                        .query_row(params![eid], |r| r.get::<_, i64>(0))
                        .optional()?
                } else {
                    None
                };

                if let Some(id) = existing_id {
                    update_stmt.execute(params![
                        time,
                        e["agent"].as_str().unwrap_or_default(),
                        e["sub"].as_str().unwrap_or_default(),
                        e["model"].as_str().unwrap_or_default(),
                        e["cost"].as_str().unwrap_or_default(),
                        e["input"].as_str().unwrap_or_default(),
                        e["output"].as_str().unwrap_or_default(),
                        e["cache"].as_str().unwrap_or_default(),
                        e["cachePct"].as_str().unwrap_or_default(),
                        e["speed"].as_str().unwrap_or_default(),
                        e["ttft"].as_str().unwrap_or_default(),
                        date,
                        status,
                        e["errorBody"].as_str().unwrap_or_default(),
                        ts_ms,
                        started_ts_ms,
                        response_id,
                        session_id,
                        effort,
                        id,
                    ])?;
                    res.updated += 1;
                } else {
                    insert_stmt.execute(params![
                        time,
                        e["agent"].as_str().unwrap_or_default(),
                        e["sub"].as_str().unwrap_or_default(),
                        e["model"].as_str().unwrap_or_default(),
                        e["cost"].as_str().unwrap_or_default(),
                        e["input"].as_str().unwrap_or_default(),
                        e["output"].as_str().unwrap_or_default(),
                        e["cache"].as_str().unwrap_or_default(),
                        e["cachePct"].as_str().unwrap_or_default(),
                        e["speed"].as_str().unwrap_or_default(),
                        e["ttft"].as_str().unwrap_or_default(),
                        date,
                        status,
                        e["errorBody"].as_str().unwrap_or_default(),
                        ext_id,
                        ts_ms,
                        started_ts_ms,
                        response_id,
                        session_id,
                        effort,
                    ])?;
                    res.inserted += 1;
                }
            }
        }
        if res.inserted > 0 {
            let _ = tx.execute(
                "DELETE FROM usage_logs WHERE id IN (
                    SELECT id FROM usage_logs ORDER BY ts_ms DESC, id DESC LIMIT -1 OFFSET ?1
                )",
                params![MAX_USAGE_LOG_ROWS],
            );
        }
        tx.commit()?;
        Ok(res)
    }

    /// Load the stored request/response payloads for one usage log row on demand.
    pub fn load_usage_log_bodies(&self, id: i64) -> rusqlite::Result<Option<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT request_body, error_body FROM usage_logs WHERE id = ?1")?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            )))
        } else {
            Ok(None)
        }
    }

    /// 清空全部用量日志并记录清空水位线（UTC epoch ms），防止下次自动增量扫描回灌历史数据。
    pub fn clear_usage_logs(&self) -> rusqlite::Result<()> {
        let now_ms = Utc::now().timestamp_millis().to_string();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM usage_logs", [])?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            params![SETTING_USAGE_CLEARED_AT_MS, now_ms],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_usage_cleared_at_ms(&self) -> i64 {
        self.get_setting(SETTING_USAGE_CLEARED_AT_MS, "0")
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(0)
    }

    pub fn reset_usage_cleared_at_ms(&self) -> rusqlite::Result<()> {
        self.set_setting(SETTING_USAGE_CLEARED_AT_MS, "0")
    }

    pub fn load_import_cursor(
        &self,
        agent_id: &str,
        source_key: &str,
    ) -> rusqlite::Result<Option<ImportCursorRow>> {
        self.conn
            .query_row(
                "SELECT agent_id, source_key, file_size, mtime_ms, byte_offset, state_json, updated_at
                 FROM usage_import_cursors
                 WHERE agent_id = ?1 AND source_key = ?2",
                params![agent_id, source_key],
                |r| {
                    Ok(ImportCursorRow {
                        agent_id: r.get(0)?,
                        source_key: r.get(1)?,
                        file_size: r.get(2)?,
                        mtime_ms: r.get(3)?,
                        byte_offset: r.get(4)?,
                        state_json: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                },
            )
            .optional()
    }

    pub fn save_import_cursor(&self, row: &ImportCursorRow) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO usage_import_cursors
             (agent_id, source_key, file_size, mtime_ms, byte_offset, state_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.agent_id,
                row.source_key,
                row.file_size,
                row.mtime_ms,
                row.byte_offset,
                row.state_json,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    /// 仅用于测试：批量构造大量历史记录验证索引与 L4 性能。
    #[cfg(test)]
    pub fn seed_usage_rows_for_perf(&self, count: i64, base_ts_ms: i64) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO usage_logs (
                    time, agent, sub, model, cost, input, output, cache, cache_pct,
                    speed, ttft, date, http_status, source, ts_ms, started_ts_ms
                ) VALUES ('12:00:00','omp','S','m','$0','100','10','0','0%','—','—','2026-12-27',200,?1,?2,?2)",
            )?;
            for i in 0..count {
                let src = if i % 2 == 0 { "gateway" } else { "local" };
                let ts = base_ts_ms + i * 1_000;
                stmt.execute(params![src, ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn clear_import_cursors(&self) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM usage_import_cursors", [])?;
        Ok(())
    }
}

/// 方向二（L4 网关后到反向覆盖）：在网关写入事务内查找最多 1 条抢先落库的重复 `local` 行。
/// 候选查询严格限定索引列 + 时间窗口 + `LIMIT 8`，避免热路径全表扫描。
#[allow(clippy::too_many_arguments)]
fn find_conflicting_local_row_tx(
    tx: &rusqlite::Transaction<'_>,
    agent: &str,
    eff_start: i64,
    gw_ts: i64,
    response_id: Option<&str>,
    session_id: Option<&str>,
    session_id_kind: &str,
    gw_model: &str,
    gw_in: i64,
    gw_out: i64,
) -> rusqlite::Result<Option<i64>> {
    let eq_agents = equivalent_agents(agent);
    let placeholders = sql_in_placeholders(eq_agents.len());
    let win_lo = eff_start.saturating_sub(L4_LOOKBACK_MS);
    let win_hi = gw_ts.saturating_add(L4_LOOKAHEAD_MS);

    // 1. 精确响应 ID 匹配
    if let Some(rid) = response_id.filter(|s| is_usable_response_id(s)) {
        let sql = format!(
            "SELECT id FROM usage_logs
             WHERE source = 'local'
               AND response_id = ?
               AND LOWER(COALESCE(agent, '')) IN ({})
               AND ts_ms >= ? AND ts_ms <= ?
             ORDER BY ABS(ts_ms - ?) ASC
             LIMIT 8",
            placeholders
        );
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(eq_agents.len() + 4);
        params_vec.push(rusqlite::types::Value::Text(rid.to_string()));
        for a in &eq_agents {
            params_vec.push(rusqlite::types::Value::Text(a.clone()));
        }
        params_vec.push(rusqlite::types::Value::Integer(win_lo));
        params_vec.push(rusqlite::types::Value::Integer(win_hi));
        params_vec.push(rusqlite::types::Value::Integer(gw_ts));

        let mut stmt = tx.prepare(&sql)?;
        if let Some(id) = stmt
            .query_row(rusqlite::params_from_iter(params_vec), |r| r.get::<_, i64>(0))
            .optional()?
        {
            return Ok(Some(id));
        }
    }

    // 2. 显式会话 ID + 区间窗 + 模型/Token 容差
    if session_id_kind == "explicit" {
        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            let sql = format!(
                "SELECT id, ts_ms, started_ts_ms, COALESCE(model, ''), COALESCE(input, ''), COALESCE(output, '')
                 FROM usage_logs
                 WHERE source = 'local'
                   AND session_id = ?
                   AND LOWER(COALESCE(agent, '')) IN ({})
                   AND ts_ms >= ? AND ts_ms <= ?
                 ORDER BY ABS(ts_ms - ?) ASC
                 LIMIT 8",
                placeholders
            );
            let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(eq_agents.len() + 4);
            params_vec.push(rusqlite::types::Value::Text(sid.to_string()));
            for a in &eq_agents {
                params_vec.push(rusqlite::types::Value::Text(a.clone()));
            }
            params_vec.push(rusqlite::types::Value::Integer(win_lo));
            params_vec.push(rusqlite::types::Value::Integer(win_hi));
            params_vec.push(rusqlite::types::Value::Integer(gw_ts));

            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            for row_res in rows {
                let (id, local_ts, local_started, local_model, local_in, local_out) = row_res?;
                let hit = in_gateway_interval(eff_start, gw_ts, local_ts, L4_BEFORE_MS, L4_AFTER_MS)
                    || (local_started > 0
                        && in_gateway_interval(
                            eff_start,
                            gw_ts,
                            local_started,
                            L4_BEFORE_MS,
                            L4_AFTER_MS,
                        ));
                if !hit {
                    continue;
                }
                if !models_compatible(gw_model, &local_model) {
                    continue;
                }
                if tokens_match(
                    gw_in,
                    gw_out,
                    parse_stored_tokens(&local_in),
                    parse_stored_tokens(&local_out),
                ) {
                    return Ok(Some(id));
                }
            }
        }
    }

    // 3. 关联 Agent 组 + 区间窗 + 模型/Token 容差（走 idx_usage_logs_agent_src_time）
    let agent_win_hi = gw_ts.saturating_add(30_000);
    let sql = format!(
        "SELECT id, ts_ms, started_ts_ms, COALESCE(model, ''), COALESCE(input, ''), COALESCE(output, '')
         FROM usage_logs
         WHERE agent IN ({})
           AND source = 'local'
           AND ts_ms >= ? AND ts_ms <= ?
         ORDER BY ABS(ts_ms - ?) ASC
         LIMIT 8",
        placeholders
    );
    let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(eq_agents.len() + 3);
    for a in &eq_agents {
        params_vec.push(rusqlite::types::Value::Text(a.clone()));
    }
    params_vec.push(rusqlite::types::Value::Integer(win_lo));
    params_vec.push(rusqlite::types::Value::Integer(agent_win_hi));
    params_vec.push(rusqlite::types::Value::Integer(gw_ts));

    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params_vec), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    for row_res in rows {
        let (id, local_ts, local_started, local_model, local_in, local_out) = row_res?;
        let hit = in_gateway_interval(eff_start, gw_ts, local_ts, L4_BEFORE_MS, L4_AFTER_MS)
            || (local_started > 0
                && in_gateway_interval(
                    eff_start,
                    gw_ts,
                    local_started,
                    L4_BEFORE_MS,
                    L4_AFTER_MS,
                ));
        if !hit {
            continue;
        }
        if !models_compatible(gw_model, &local_model) {
            continue;
        }
        if tokens_match(
            gw_in,
            gw_out,
            parse_stored_tokens(&local_in),
            parse_stored_tokens(&local_out),
        ) {
            return Ok(Some(id));
        }
    }

    Ok(None)
}

fn row_to_usage_json(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let http_status: Option<i64> = row.get(13)?;
    let source = row
        .get::<_, Option<String>>(15)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gateway".to_string());
    let status = http_status.unwrap_or(if source == "local" { 0 } else { 200 });
    Ok(json!({
        "id": row.get::<_, i64>(0)?,
        "time": row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        "agent": row.get::<_, Option<String>>(2)?.unwrap_or_default(),
        "sub": row.get::<_, Option<String>>(3)?.unwrap_or_default(),
        "model": row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        "cost": row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        "input": row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        "output": row.get::<_, Option<String>>(7)?.unwrap_or_default(),
        "cache": row.get::<_, Option<String>>(8)?.unwrap_or_default(),
        "cachePct": row.get::<_, Option<String>>(9)?.unwrap_or_default(),
        "speed": row.get::<_, Option<String>>(10)?.unwrap_or_default(),
        "ttft": row.get::<_, Option<String>>(11)?.unwrap_or_default(),
        "date": row.get::<_, Option<String>>(12)?.unwrap_or_default(),
        "status": status,
        "errorBody": row.get::<_, Option<String>>(14)?.unwrap_or_default(),
        "source": source,
        "tsMs": row.get::<_, Option<i64>>(16)?.unwrap_or(0),
        "startedTsMs": row.get::<_, Option<i64>>(17)?.unwrap_or(0),
        "responseId": row.get::<_, Option<String>>(18)?.unwrap_or_default(),
        "sessionId": row.get::<_, Option<String>>(19)?.unwrap_or_default(),
        "sessionIdKind": row.get::<_, Option<String>>(20)?.unwrap_or_else(|| "unknown".to_string()),
        "effort": row.get::<_, Option<String>>(21)?.unwrap_or_default(),
        "requestBody": row.get::<_, Option<String>>(22)?.unwrap_or_default(),
    }))
}

pub(super) fn parse_local_date_time_ms(date: &str, time: &str) -> Option<i64> {
    let d = date.trim();
    let t = time.trim();
    if d.is_empty() || t.is_empty() {
        return None;
    }
    let combined = format!("{} {}", d, t);
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(&combined, fmt) {
            let local_dt = Local
                .from_local_datetime(&ndt)
                .earliest()
                .or_else(|| Local.from_local_datetime(&ndt).latest());
            if let Some(dt) = local_dt {
                return Some(dt.timestamp_millis());
            }
        }
    }
    None
}

pub(super) fn parse_local_date_only_ms(date: &str, id: i64) -> Option<i64> {
    let d = date.trim();
    if d.is_empty() {
        return None;
    }
    let nd = NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
    let ndt = nd.and_hms_opt(0, 0, 0)?;
    let local_dt = Local
        .from_local_datetime(&ndt)
        .earliest()
        .or_else(|| Local.from_local_datetime(&ndt).latest())?;
    Some(local_dt.timestamp_millis() + (id.max(0) % 86_400_000))
}

fn resolve_entry_ts_ms(e: &Value, date: &str, time: &str) -> i64 {
    e.get("tsMs")
        .or_else(|| e.get("ts_ms"))
        .and_then(|v| v.as_i64())
        .filter(|&n| n > 0)
        .or_else(|| parse_local_date_time_ms(date, time))
        .unwrap_or_else(|| Utc::now().timestamp_millis())
}
