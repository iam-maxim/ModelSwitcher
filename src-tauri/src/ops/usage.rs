//! Usage-log and analytics operations over the persisted usage logs.

use crate::analytics::compute_analytics_in_tz;
use crate::state::AppState;
use chrono::{Days, Local, NaiveDate, TimeZone};
use serde_json::{json, Value};

pub fn logs(app: &AppState, limit: i64) -> Vec<Value> {
    app.db
        .lock()
        .ok()
        .and_then(|db| db.load_usage_logs(limit).ok())
        .unwrap_or_default()
}

fn local_day_start_utc_ms<Tz: TimeZone>(date: NaiveDate, tz: &Tz) -> Option<i64> {
    let ndt = date.and_hms_opt(0, 0, 0)?;
    tz.from_local_datetime(&ndt)
        .earliest()
        .or_else(|| tz.from_local_datetime(&ndt).latest())
        .map(|dt| dt.timestamp_millis())
}

/// 按指定时区计算时间范围对应的 UTC epoch 毫秒左闭右开边界 `[since_ts_ms, until_ts_ms)`。
pub fn ts_range_bounds_in_tz<Tz: TimeZone>(
    range: &str,
    today: NaiveDate,
    tz: &Tz,
) -> (Option<i64>, Option<i64>) {
    let days: Option<u64> = match range {
        "today" => Some(1),
        "all" => None,
        other => Some(other.parse::<u64>().unwrap_or(30).clamp(1, 3650)),
    };
    let Some(d) = days else {
        return (None, None);
    };
    let start_date = today
        .checked_sub_days(Days::new(d.saturating_sub(1)))
        .unwrap_or(today);
    let next_day = today.checked_add_days(Days::new(1)).unwrap_or(today);
    (
        local_day_start_utc_ms(start_date, tz),
        local_day_start_utc_ms(next_day, tz),
    )
}

pub fn ts_range_bounds_at(range: &str, today: NaiveDate) -> (Option<i64>, Option<i64>) {
    ts_range_bounds_in_tz(range, today, &Local)
}

fn resolve_agent_filter_names(agent_filter: &str) -> Vec<String> {
    let mut agent_names: Vec<String> = vec![];
    if !agent_filter.is_empty() && agent_filter != "all" && agent_filter != "全部" {
        let low = agent_filter.to_lowercase();
        agent_names.push(agent_filter.to_string());
        if let Some(desc) = crate::agents::agent_by_id(&low) {
            agent_names.push(desc.id.to_string());
            agent_names.push(desc.display_name.to_string());
        } else if let Some(desc) = crate::agents::builtin_agents()
            .into_iter()
            .find(|a| a.display_name.eq_ignore_ascii_case(agent_filter))
        {
            agent_names.push(desc.id.to_string());
            agent_names.push(desc.display_name.to_string());
        }
    }
    agent_names
}

pub fn logs_page(
    app: &AppState,
    agent_filter: &str,
    source_filter: &str,
    range: &str,
    page: i64,
    page_size: i64,
) -> Value {
    let today = Local::now().date_naive();
    let (since_ts_ms, until_ts_ms) = ts_range_bounds_at(range, today);
    let agent_names = resolve_agent_filter_names(agent_filter);

    let safe_size = page_size.clamp(1, 200);
    let safe_page = page.max(1);
    let offset = (safe_page - 1).saturating_mul(safe_size);

    let (items, total) = app
        .db
        .lock()
        .ok()
        .and_then(|db| {
            db.load_usage_logs_page(
                &agent_names,
                since_ts_ms,
                until_ts_ms,
                source_filter,
                safe_size,
                offset,
            )
            .ok()
        })
        .unwrap_or_default();

    json!({
        "items": items,
        "total": total,
    })
}

pub fn analytics(
    app: &AppState,
    agent_filter: &str,
    source_filter: &str,
    metric_idx: i32,
    range: &str,
) -> Value {
    let today_date = Local::now().date_naive();
    let (since_ts_ms, until_ts_ms) = ts_range_bounds_at(range, today_date);
    let agent_names = resolve_agent_filter_names(agent_filter);
    let rows = app
        .db
        .lock()
        .ok()
        .and_then(|db| {
            db.load_usage_logs_filtered(
                &agent_names,
                since_ts_ms,
                until_ts_ms,
                source_filter,
                100_000,
            )
            .ok()
        })
        .unwrap_or_default();
    compute_analytics_in_tz(
        &rows,
        agent_filter,
        source_filter,
        metric_idx,
        range,
        today_date,
        &Local,
    )
}

pub fn log_detail(app: &AppState, id: i64) -> Result<Value, String> {
    let db = app.db.lock().map_err(|_| "数据库锁异常".to_string())?;
    match db
        .load_usage_log_bodies(id)
        .map_err(|e| format!("读取日志详情失败: {}", e))?
    {
        Some((request_body, error_body)) => Ok(json!({
            "requestBody": request_body,
            "errorBody": error_body,
        })),
        None => Err("未找到请求日志".into()),
    }
}

pub fn clear_logs(app: &AppState) -> String {
    match app.db.lock().map(|db| db.clear_usage_logs()) {
        Ok(Ok(_)) => {
            app.emit_usage_updated(Value::Null);
            "✓ 已清空统计与请求日志".into()
        }
        _ => "清空统计失败，请检查日志".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn ts_range_bounds_respects_local_midnight() {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();

        let (since, until) = ts_range_bounds_in_tz("today", today, &tz);
        assert_eq!(
            since,
            Some(tz.with_ymd_and_hms(2026, 12, 27, 0, 0, 0).unwrap().timestamp_millis())
        );
        assert_eq!(
            until,
            Some(tz.with_ymd_and_hms(2026, 12, 28, 0, 0, 0).unwrap().timestamp_millis())
        );

        let (since7, until7) = ts_range_bounds_in_tz("7", today, &tz);
        assert_eq!(
            since7,
            Some(tz.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap().timestamp_millis())
        );
        assert_eq!(until7, until);

        assert_eq!(ts_range_bounds_in_tz("all", today, &tz), (None, None));
    }
}
