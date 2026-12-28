use serde_json::{json, Value};

fn parse_num(s: &str) -> f64 {
    let cleaned: String = s
        .chars()
        .filter(|c| *c != '$' && *c != '%' && *c != ',')
        .collect();
    cleaned
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn parse_tokens(s: &str) -> i64 {
    let mut txt = s.trim().to_uppercase().replace(',', "");
    let mut mult = 1.0;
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

fn format_tokens(t: i64) -> String {
    if t >= 1_000_000_000 {
        format!("{:.2}B", t as f64 / 1e9)
    } else if t >= 1_000_000 {
        format!("{:.2}M", t as f64 / 1e6)
    } else if t >= 1000 {
        format!("{:.1}K", t as f64 / 1e3)
    } else {
        t.to_string()
    }
}

/// 将数值直接基于原始值四舍五入为紧凑整数标签（保留 K/M/B 单位，避免二次舍入误差）。
fn format_compact_rounded(v: f64) -> String {
    if !v.is_finite() || v <= 0.0 {
        return "0".to_string();
    }
    if v >= 1e9 {
        format!("{}B", (v / 1e9).round() as u64)
    } else if v >= 1e6 {
        let m = (v / 1e6).round() as u64;
        if m >= 1000 {
            "1B".to_string()
        } else {
            format!("{}M", m)
        }
    } else if v >= 1e3 {
        let k = (v / 1e3).round() as u64;
        if k >= 1000 {
            "1M".to_string()
        } else {
            format!("{}K", k)
        }
    } else {
        let n = v.round() as u64;
        if n >= 1000 {
            "1K".to_string()
        } else {
            n.to_string()
        }
    }
}

#[derive(Default, Clone)]
struct Agg {
    reqs: i64,
    input: i64,
    output: i64,
    cost: f64,
    cache_sum: f64,
    cache_reqs: i64,
}

#[derive(Default)]
struct MapAgg(std::collections::BTreeMap<String, Agg>);

impl MapAgg {
    fn entry(&mut self, k: String) -> &mut Agg {
        self.0.entry(k).or_default()
    }
}

fn agent_matches(ag: &str, filter: &str) -> bool {
    if filter.is_empty() || filter == "all" || filter == "全部" {
        return true;
    }
    let ag_low = ag.to_lowercase();
    let f_low = filter.to_lowercase();
    if ag_low == f_low {
        return true;
    }
    if let Some(desc) = crate::agents::agent_by_id(&f_low) {
        return ag_low == desc.id.to_lowercase() || ag_low == desc.display_name.to_lowercase();
    }
    if let Some(desc) = crate::agents::builtin_agents()
        .into_iter()
        .find(|a| a.display_name.eq_ignore_ascii_case(filter))
    {
        return ag_low == desc.id.to_lowercase() || ag_low == desc.display_name.to_lowercase();
    }
    false
}

fn source_matches(src: &str, filter: &str) -> bool {
    let f = filter.trim().to_ascii_lowercase();
    if f.is_empty() || f == "all" || f == "全部" {
        return true;
    }
    let eff = if src.trim().is_empty() {
        "gateway"
    } else {
        src.trim()
    };
    match f.as_str() {
        "gateway" | "route" => eff.eq_ignore_ascii_case("gateway"),
        "local" => eff.eq_ignore_ascii_case("local"),
        _ => true,
    }
}

fn resolve_row_local_date_hour<Tz: chrono::TimeZone>(
    row: &Value,
    tz: &Tz,
    today_str: &str,
) -> (String, Option<usize>) {
    let ts_ms = row
        .get("tsMs")
        .or_else(|| row.get("ts_ms"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if ts_ms > 0 {
        if let Some(utc) = chrono::DateTime::from_timestamp_millis(ts_ms) {
            let local_dt = utc.with_timezone(tz);
            let date = local_dt.date_naive().format("%Y-%m-%d").to_string();
            let hour = chrono::Timelike::hour(&local_dt) as usize;
            return (date, Some(hour));
        }
    }
    let d = row.get("date").and_then(|v| v.as_str()).unwrap_or("");
    let date = if d.is_empty() {
        today_str.to_string()
    } else {
        d.to_string()
    };
    let time_str = row.get("time").and_then(|v| v.as_str()).unwrap_or("");
    let hour = time_str
        .get(0..2)
        .and_then(|h| h.parse::<usize>().ok())
        .filter(|&h| h < 24);
    (date, hour)
}

#[allow(dead_code)]
pub fn compute_analytics(
    logs: &[Value],
    agent_filter: &str,
    metric_idx: i32,
    range: &str,
) -> Value {
    let today_date = chrono::Local::now().date_naive();
    compute_analytics_at(logs, agent_filter, metric_idx, range, today_date)
}

pub fn compute_analytics_at(
    logs: &[Value],
    agent_filter: &str,
    metric_idx: i32,
    range: &str,
    today_date: chrono::NaiveDate,
) -> Value {
    compute_analytics_in_tz(
        logs,
        agent_filter,
        "all",
        metric_idx,
        range,
        today_date,
        &chrono::Local,
    )
}

pub fn compute_analytics_in_tz<Tz: chrono::TimeZone>(
    logs: &[Value],
    agent_filter: &str,
    source_filter: &str,
    metric_idx: i32,
    range: &str,
    today_date: chrono::NaiveDate,
    tz: &Tz,
) -> Value {
    let mut total_cost = 0.0;
    let mut total_reqs = 0i64;
    let mut total_tokens = 0i64;
    let mut sum_cache = 0.0;
    let mut total_cache_reqs = 0i64;

    let mut by_sub = MapAgg::default();
    let mut by_agent = MapAgg::default();
    let mut by_model = MapAgg::default();
    let mut by_date = MapAgg::default();
    let mut by_hour: Vec<Agg> = vec![Agg::default(); 24];

    let today_str = today_date.format("%Y-%m-%d").to_string();
    let days: Option<u64> = match range {
        "today" => Some(1),
        "all" => None,
        other => Some(other.parse::<u64>().unwrap_or(30).clamp(1, 3650)),
    };
    let cutoff_str = days.map(|d| {
        today_date
            .checked_sub_days(chrono::Days::new(d.saturating_sub(1)))
            .unwrap_or(today_date)
            .format("%Y-%m-%d")
            .to_string()
    });

    for row in logs {
        let ag = row.get("agent").and_then(|v| v.as_str()).unwrap_or("");
        if !agent_matches(ag, agent_filter) {
            continue;
        }
        let src = row.get("source").and_then(|v| v.as_str()).unwrap_or("");
        if !source_matches(src, source_filter) {
            continue;
        }
        let (date, hour_opt) = resolve_row_local_date_hour(row, tz, &today_str);
        if let Some(ref cutoff) = cutoff_str {
            if date < *cutoff || date > today_str {
                continue;
            }
        }
        let cost = parse_num(row.get("cost").and_then(|v| v.as_str()).unwrap_or(""));
        let in_t = parse_tokens(row.get("input").and_then(|v| v.as_str()).unwrap_or(""));
        let out_t = parse_tokens(row.get("output").and_then(|v| v.as_str()).unwrap_or(""));
        let cpct = parse_num(row.get("cachePct").and_then(|v| v.as_str()).unwrap_or(""));
        let status_code = row
            .get("httpStatus")
            .or_else(|| row.get("status"))
            .and_then(|v| v.as_i64())
            .unwrap_or(200);
        let is_status_err = status_code >= 400;
        let is_err = row.get("isError").and_then(|v| v.as_bool()).unwrap_or(false) || is_status_err;
        let counts_for_cache = !is_err && in_t > 0;

        total_reqs = total_reqs.saturating_add(1);
        total_cost += cost;
        total_tokens = total_tokens.saturating_add(in_t.saturating_add(out_t));
        if counts_for_cache {
            sum_cache += cpct;
            total_cache_reqs = total_cache_reqs.saturating_add(1);
        }

        {
            let e = by_agent.entry(ag.to_string());
            e.reqs = e.reqs.saturating_add(1);
            e.input = e.input.saturating_add(in_t);
            e.output = e.output.saturating_add(out_t);
            e.cost += cost;
            if counts_for_cache {
                e.cache_sum += cpct;
                e.cache_reqs = e.cache_reqs.saturating_add(1);
            }
        }

        let sub_name = {
            let n = row.get("sub").and_then(|v| v.as_str()).unwrap_or("");
            if n.is_empty() {
                "未知订阅".to_string()
            } else {
                n.to_string()
            }
        };
        {
            let e = by_sub.entry(sub_name);
            e.reqs = e.reqs.saturating_add(1);
            e.input = e.input.saturating_add(in_t);
            e.output = e.output.saturating_add(out_t);
            e.cost += cost;
            if counts_for_cache {
                e.cache_sum += cpct;
                e.cache_reqs = e.cache_reqs.saturating_add(1);
            }
        }
        let model_name = {
            let n = row.get("model").and_then(|v| v.as_str()).unwrap_or("");
            if n.is_empty() {
                "未知模型".to_string()
            } else {
                n.to_string()
            }
        };
        {
            let e = by_model.entry(model_name);
            e.reqs = e.reqs.saturating_add(1);
            e.input = e.input.saturating_add(in_t);
            e.output = e.output.saturating_add(out_t);
            e.cost += cost;
            if counts_for_cache {
                e.cache_sum += cpct;
                e.cache_reqs = e.cache_reqs.saturating_add(1);
            }
        }
        if date == today_str {
            if let Some(hr) = hour_opt {
                if hr < 24 {
                    let e = &mut by_hour[hr];
                    e.reqs = e.reqs.saturating_add(1);
                    e.input = e.input.saturating_add(in_t);
                    e.output = e.output.saturating_add(out_t);
                    e.cost += cost;
                    if counts_for_cache {
                        e.cache_sum += cpct;
                        e.cache_reqs = e.cache_reqs.saturating_add(1);
                    }
                }
            }
        }
        {
            let e = by_date.entry(date);
            e.reqs = e.reqs.saturating_add(1);
            e.input = e.input.saturating_add(in_t);
            e.output = e.output.saturating_add(out_t);
            e.cost += cost;
            if counts_for_cache {
                e.cache_sum += cpct;
                e.cache_reqs = e.cache_reqs.saturating_add(1);
            }
        }
    }

    let to_entry = |name: &str, a: &Agg| -> Value {
        json!({
            "name": name,
            "requests": a.reqs,
            "tokens": format_tokens(a.input.saturating_add(a.output)),
            "cachePct": format!("{:.1}%", if a.cache_reqs > 0 { a.cache_sum / a.cache_reqs as f64 } else { 0.0 }),
            "cost": format!("${:.4}", a.cost),
        })
    };

    let by_sub_list: Vec<Value> = by_sub.0.iter().map(|(k, v)| to_entry(k, v)).collect();
    let by_agent_list: Vec<Value> = by_agent.0.iter().map(|(k, v)| to_entry(k, v)).collect();
    let by_model_list: Vec<Value> = by_model.0.iter().map(|(k, v)| to_entry(k, v)).collect();

    let mut bars = vec![];
    let is_hourly = range == "today";
    let bar_count = if is_hourly {
        24
    } else if let Some(d) = days {
        d as usize
    } else {
        by_date
            .0
            .keys()
            .filter_map(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
            .min()
            .map(|earliest| {
                let diff = today_date.signed_duration_since(earliest).num_days();
                (diff.max(0) as usize).saturating_add(1).clamp(1, 3650)
            })
            .unwrap_or(30)
    };
    let compact_bar_label = range == "30";
    let mut raw = vec![0.0f64; bar_count];
    let mut labels = vec![];
    let mut formatted = vec![];
    let mut bar_labels = vec![];
    let mut max_val = 0.0f64;
    for (i, raw_slot) in raw.iter_mut().enumerate() {
        let a = if is_hourly {
            labels.push(format!("{:02}:00", i));
            by_hour.get(i).cloned().unwrap_or_default()
        } else {
            let d = today_date
                .checked_sub_days(chrono::Days::new((bar_count - 1 - i) as u64))
                .unwrap_or(today_date);
            let iso = d.format("%Y-%m-%d").to_string();
            labels.push(d.format("%m/%d").to_string());
            by_date.0.get(&iso).cloned().unwrap_or_default()
        };
        let (v, fv, bv) = match metric_idx {
            0 => {
                let fv = format!("${:.2}", a.cost);
                let bv = if compact_bar_label {
                    format!("${}", format_compact_rounded(a.cost))
                } else {
                    fv.clone()
                };
                (a.cost, fv, bv)
            }
            1 => {
                let fv = a.reqs.to_string();
                let bv = if compact_bar_label {
                    format_compact_rounded(a.reqs as f64)
                } else {
                    fv.clone()
                };
                (a.reqs as f64, fv, bv)
            }
            2 => {
                let t = a.input.saturating_add(a.output);
                let fv = format_tokens(t);
                let bv = if compact_bar_label {
                    format_compact_rounded(t as f64)
                } else {
                    fv.clone()
                };
                (t as f64, fv, bv)
            }
            _ => {
                let p = if a.cache_reqs > 0 {
                    a.cache_sum / a.cache_reqs as f64
                } else {
                    0.0
                };
                let fv = format!("{:.1}%", p);
                let bv = if compact_bar_label {
                    format!("{}%", p.round().max(0.0) as u64)
                } else {
                    fv.clone()
                };
                (p, fv, bv)
            }
        };
        *raw_slot = v;
        formatted.push(fv);
        bar_labels.push(bv);
        if v > max_val {
            max_val = v;
        }
    }
    for i in 0..bar_count {
        let has_data = raw[i] > 0.0;
        let ratio = if has_data && max_val > 0.0 {
            (raw[i] / max_val).clamp(0.08, 1.0)
        } else {
            0.0
        };
        bars.push(json!({
            "label": labels[i],
            "ratio": ratio,
            "value": formatted[i],
            "barLabel": bar_labels[i],
            "hasData": has_data,
        }));
    }

    json!({
        "totalCost": format!("${:.2}", total_cost),
        "totalRequests": total_reqs.to_string(),
        "totalTokens": format_tokens(total_tokens),
        "avgCachePct": format!("{:.1}%", if total_cache_reqs > 0 { sum_cache / total_cache_reqs as f64 } else { 0.0 }),
        "bySub": by_sub_list,
        "byAgent": by_agent_list,
        "byModel": by_model_list,
        "bars": bars,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn by_agent_contains_only_harnesses_with_data_in_range() {
        let logs = vec![
            json!({"agent":"omp","date":"2026-12-22","input":"10","output":"5","cost":"0.1"}),
            json!({"agent":"dsh","date":"2026-12-21","input":"20","output":"5","cost":"0.2"}),
            json!({"agent":"old","date":"2026-12-01","input":"100","output":"5","cost":"1.0"}),
        ];
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let result = compute_analytics_at(&logs, "all", 2, "today", today);
        let agents = result["byAgent"].as_array().unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0]["name"], "omp");

        let filtered = compute_analytics_at(&logs, "dsh", 2, "7", today);
        let agents = filtered["byAgent"].as_array().unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0]["name"], "dsh");
    }

    #[test]
    fn analytics_buckets_by_ts_ms_in_local_tz() {
        use chrono::{FixedOffset, TimeZone};
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        // 2026-12-21 15:59:59 UTC == 2026-12-21 23:59:59 +08:00
        let before_midnight = tz
            .with_ymd_and_hms(2026, 12, 21, 23, 59, 59)
            .unwrap()
            .timestamp_millis();
        // 2026-12-21 16:00:01 UTC == 2026-12-22 00:00:01 +08:00
        let after_midnight = tz
            .with_ymd_and_hms(2026, 12, 22, 0, 0, 1)
            .unwrap()
            .timestamp_millis();
        // 故意写入错误的旧 date 字符串，验证聚合以 tsMs 为唯一事实来源
        let logs = vec![
            json!({"agent":"omp","source":"gateway","date":"2020-01-01","time":"00:00:00","tsMs":before_midnight,"input":"10","output":"5","cost":"0.1"}),
            json!({"agent":"omp","source":"local","date":"2020-01-01","time":"00:00:00","tsMs":after_midnight,"input":"20","output":"10","cost":"0.2"}),
        ];
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let res = compute_analytics_in_tz(&logs, "all", "all", 2, "7", today, &tz);
        let bars = res["bars"].as_array().unwrap();
        let day_21 = bars.iter().find(|b| b["label"] == "12/21").unwrap();
        let day_22 = bars.iter().find(|b| b["label"] == "12/22").unwrap();
        assert_eq!(day_21["value"], "15");
        assert_eq!(day_22["value"], "30");

        let only_local = compute_analytics_in_tz(&logs, "all", "local", 2, "7", today, &tz);
        assert_eq!(only_local["totalRequests"], "1");
        assert_eq!(only_local["totalTokens"], "30");

        let only_gw = compute_analytics_in_tz(&logs, "all", "gateway", 2, "7", today, &tz);
        assert_eq!(only_gw["totalRequests"], "1");
        assert_eq!(only_gw["totalTokens"], "15");
    }

    #[test]
    fn format_compact_rounded_handles_units_and_rounding_boundaries() {
        assert_eq!(format_compact_rounded(0.0), "0");
        assert_eq!(format_compact_rounded(-5.0), "0");
        assert_eq!(format_compact_rounded(f64::NAN), "0");
        assert_eq!(format_compact_rounded(512.0), "512");
        assert_eq!(format_compact_rounded(999.4), "999");
        assert_eq!(format_compact_rounded(999.5), "1K");
        // 验证基于原始值直接取整，避免 1.46K -> 1.5K -> 2K 的双舍入误差
        assert_eq!(format_compact_rounded(1_460.0), "1K");
        assert_eq!(format_compact_rounded(1_500.0), "2K");
        assert_eq!(format_compact_rounded(999_499.0), "999K");
        assert_eq!(format_compact_rounded(999_500.0), "1M");
        assert_eq!(format_compact_rounded(1_495_000.0), "1M");
        assert_eq!(format_compact_rounded(1_500_000.0), "2M");
        assert_eq!(format_compact_rounded(999_500_000.0), "1B");
        assert_eq!(format_compact_rounded(1_560_000_000.0), "2B");
    }

    #[test]
    fn thirty_day_bars_round_bar_label_while_keeping_exact_value() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let logs = vec![
            json!({"agent":"omp","date":"2026-12-22","input":"1460","output":"0","cost":"2.60"}),
            json!({"agent":"omp","date":"2026-12-21","input":"1500000","output":"0","cost":"1234.56"}),
        ];

        // 30 天 Tokens
        let tok_30 = compute_analytics_at(&logs, "all", 2, "30", today);
        let bars = tok_30["bars"].as_array().unwrap();
        let day_22 = bars.iter().find(|b| b["label"] == "12/22").unwrap();
        let day_21 = bars.iter().find(|b| b["label"] == "12/21").unwrap();
        assert_eq!(day_22["value"], "1.5K");
        assert_eq!(day_22["barLabel"], "1K");
        assert_eq!(day_21["value"], "1.50M");
        assert_eq!(day_21["barLabel"], "2M");

        // 30 天 费用
        let cost_30 = compute_analytics_at(&logs, "all", 0, "30", today);
        let bars = cost_30["bars"].as_array().unwrap();
        let day_22 = bars.iter().find(|b| b["label"] == "12/22").unwrap();
        let day_21 = bars.iter().find(|b| b["label"] == "12/21").unwrap();
        assert_eq!(day_22["value"], "$2.60");
        assert_eq!(day_22["barLabel"], "$3");
        assert_eq!(day_21["value"], "$1234.56");
        assert_eq!(day_21["barLabel"], "$1K");

        // 30 天 请求数（包含 >= 1000 的情况）
        let mut req_logs = vec![json!({"agent":"omp","date":"2026-12-22","input":"10","output":"0","cost":"0.1"})];
        for _ in 0..1460 {
            req_logs.push(json!({"agent":"omp","date":"2026-12-21","input":"10","output":"0","cost":"0.0"}));
        }
        let req_30 = compute_analytics_at(&req_logs, "all", 1, "30", today);
        let bars = req_30["bars"].as_array().unwrap();
        let day_22 = bars.iter().find(|b| b["label"] == "12/22").unwrap();
        let day_21 = bars.iter().find(|b| b["label"] == "12/21").unwrap();
        assert_eq!(day_22["value"], "1");
        assert_eq!(day_22["barLabel"], "1");
        assert_eq!(day_21["value"], "1460");
        assert_eq!(day_21["barLabel"], "1K");

        // 7 天与 today 的 barLabel 必须与 value 完全一致
        for range in ["7", "today"] {
            let res = compute_analytics_at(&logs, "all", 2, range, today);
            for b in res["bars"].as_array().unwrap() {
                assert_eq!(b["barLabel"], b["value"]);
            }
        }
    }
}
