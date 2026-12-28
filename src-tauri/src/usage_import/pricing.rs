//! 本地用量费率匹配、订阅归属与入库行格式化。

use crate::model::{AgentConfigPlan, ModelSpec, SubscriptionAccount};
use crate::modelsdev::ModelsDev;
use crate::protocol::ir::{cache_hit_percent, estimate_cost, total_input_tokens, Pricing};
use crate::usage_import::LocalUsageRecord;
use chrono::{DateTime, Local};
use serde_json::{json, Value};

/// 费率与订阅归属解析结果。
pub struct ResolvedPricing {
    pub pricing: Pricing,
    pub matched_sub_name: Option<String>,
}

const EFFORT_SUFFIXES: [&str; 5] = ["-xhigh", "-medium", "-high", "-low", "-max"];

/// 剥离模型名称末尾的推理强度后缀（`-low` / `-medium` / `-high` / `-xhigh` / `-max`）。
pub fn strip_effort_suffix(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in EFFORT_SUFFIXES {
        if lower.ends_with(suffix) && trimmed.len() > suffix.len() {
            return &trimmed[..trimmed.len() - suffix.len()];
        }
    }
    trimmed
}

fn pricing_from_spec(spec: &ModelSpec) -> Pricing {
    Pricing {
        has_pricing: spec.has_pricing,
        input: spec.input_cost_per_m,
        output: spec.output_cost_per_m,
        cache_read: spec.cache_read_cost_per_m,
        cache_write: spec.cache_write_cost_per_m,
    }
}

fn model_id_matches(spec_id: &str, target: &str) -> bool {
    if spec_id.eq_ignore_ascii_case(target) {
        return true;
    }
    if let Some((_, short)) = spec_id.rsplit_once('/') {
        if short.eq_ignore_ascii_case(target) {
            return true;
        }
    }
    if let Some((_, short)) = target.rsplit_once('/') {
        if spec_id.eq_ignore_ascii_case(short) {
            return true;
        }
    }
    false
}

fn find_in_bound_subs<'a>(
    subs: &'a [SubscriptionAccount],
    plans: &[AgentConfigPlan],
    agent_id: &str,
    provider_hint: Option<&str>,
    target_model: &str,
) -> (Option<&'a SubscriptionAccount>, Option<&'a ModelSpec>) {
    let Some(plan) = plans.iter().find(|p| p.agent_id == agent_id) else {
        return (None, None);
    };
    let target = target_model.trim();
    if target.is_empty() {
        return (None, None);
    }
    let hint = provider_hint.map(str::trim).filter(|s| !s.is_empty());
    let mut fallback_sub: Option<&SubscriptionAccount> = None;
    for binding in &plan.bindings {
        if !model_id_matches(&binding.model_id, target) {
            continue;
        }
        let Some(sub) = subs.iter().find(|s| s.id == binding.sub_id) else {
            continue;
        };
        if let Some(h) = hint {
            let sub_match = sub.provider_id.eq_ignore_ascii_case(h)
                || sub.name.eq_ignore_ascii_case(h);
            if !sub_match && fallback_sub.is_some() {
                continue;
            }
        }
        if let Some(spec) = sub.models.iter().find(|m| model_id_matches(&m.id, target)) {
            if spec.has_pricing {
                return (Some(sub), Some(spec));
            }
        }
        if fallback_sub.is_none() {
            fallback_sub = Some(sub);
        }
    }
    (fallback_sub, None)
}

fn find_in_subs<'a>(
    subs: &'a [SubscriptionAccount],
    provider_hint: Option<&str>,
    target_model: &str,
) -> (Option<&'a SubscriptionAccount>, Option<&'a ModelSpec>) {
    let target = target_model.trim();
    if target.is_empty() {
        return (None, None);
    }

    if let Some(hint) = provider_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let mut fallback_sub: Option<&SubscriptionAccount> = None;
        for sub in subs {
            let sub_match = sub.provider_id.eq_ignore_ascii_case(hint)
                || sub.name.eq_ignore_ascii_case(hint);
            if !sub_match {
                continue;
            }
            if let Some(spec) = sub.models.iter().find(|m| model_id_matches(&m.id, target)) {
                if spec.has_pricing {
                    return (Some(sub), Some(spec));
                }
                if fallback_sub.is_none() {
                    fallback_sub = Some(sub);
                }
            }
        }
        if let Some(sub) = fallback_sub {
            return (Some(sub), None);
        }
    }

    let mut fallback_sub: Option<&SubscriptionAccount> = None;
    for sub in subs {
        if let Some(spec) = sub.models.iter().find(|m| model_id_matches(&m.id, target)) {
            if spec.has_pricing {
                return (Some(sub), Some(spec));
            }
            if fallback_sub.is_none() {
                fallback_sub = Some(sub);
            }
        }
    }
    (fallback_sub, None)
}

fn lookup_models_dev(
    models_dev: &ModelsDev,
    provider_hint: Option<&str>,
    target_model: &str,
) -> Option<ModelSpec> {
    let target = target_model.trim();
    if target.is_empty() {
        return None;
    }
    let found = match provider_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(hint) => models_dev
            .lookup_for_provider(hint, target)
            .map(|(_, spec)| spec)
            .or_else(|| models_dev.lookup(target)),
        None => models_dev.lookup(target),
    }?;
    if found.has_pricing {
        Some(found)
    } else {
        None
    }
}

/// 按优先级解析模型费率与订阅名归属：
/// 1. 当前 Agent 的 `AgentConfigPlan` 绑定反查 `subs`；
/// 2. 全局 `subs` 匹配；
/// 3. `models_dev` 目录费率；
/// 4. 剥离推理强度后缀后重复上述匹配；
/// 5. 均未命中返回 `has_pricing = false`（调用方记 `$0.0000`，不虚构价格）。
pub fn resolve_pricing(
    subs: &[SubscriptionAccount],
    plans: &[AgentConfigPlan],
    models_dev: &ModelsDev,
    agent_id: &str,
    provider_hint: Option<&str>,
    model_id: &str,
) -> ResolvedPricing {
    let trimmed = model_id.trim();
    let stripped = strip_effort_suffix(trimmed);
    let has_stripped = !stripped.is_empty() && !stripped.eq_ignore_ascii_case(trimmed);

    // 1. 优先按 Agent 当前绑定反查订阅
    let (bound_sub, bound_spec) =
        find_in_bound_subs(subs, plans, agent_id, provider_hint, trimmed);
    let mut matched_sub_name = bound_sub.map(|s| s.name.clone());
    if let Some(spec) = bound_spec {
        return ResolvedPricing {
            pricing: pricing_from_spec(spec),
            matched_sub_name,
        };
    }

    // 2. 全局 subs 匹配
    let (sub_hit, spec_hit) = find_in_subs(subs, provider_hint, trimmed);
    if matched_sub_name.is_none() {
        matched_sub_name = sub_hit.map(|s| s.name.clone());
    }
    if let Some(spec) = spec_hit {
        return ResolvedPricing {
            pricing: pricing_from_spec(spec),
            matched_sub_name,
        };
    }

    // 3. models_dev 匹配
    if let Some(spec) = lookup_models_dev(models_dev, provider_hint, trimmed) {
        return ResolvedPricing {
            pricing: pricing_from_spec(&spec),
            matched_sub_name,
        };
    }

    // 4. 剥离推理强度后缀后重试
    if has_stripped {
        let (bsub2, bspec2) =
            find_in_bound_subs(subs, plans, agent_id, provider_hint, stripped);
        if matched_sub_name.is_none() {
            matched_sub_name = bsub2.map(|s| s.name.clone());
        }
        if let Some(spec) = bspec2 {
            return ResolvedPricing {
                pricing: pricing_from_spec(spec),
                matched_sub_name,
            };
        }
        let (sub2, spec2) = find_in_subs(subs, provider_hint, stripped);
        if matched_sub_name.is_none() {
            matched_sub_name = sub2.map(|s| s.name.clone());
        }
        if let Some(spec) = spec2 {
            return ResolvedPricing {
                pricing: pricing_from_spec(spec),
                matched_sub_name,
            };
        }
        if let Some(spec) = lookup_models_dev(models_dev, provider_hint, stripped) {
            return ResolvedPricing {
                pricing: pricing_from_spec(&spec),
                matched_sub_name,
            };
        }
    }

    ResolvedPricing {
        pricing: Pricing {
            has_pricing: false,
            input: 0.0,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
        },
        matched_sub_name,
    }
}

/// 判断提供商标识是否为本地网关自身占位名称（不应作为真实上游 hint）。
pub fn is_gateway_provider_label(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    low.is_empty()
        || low == "modelswitcher"
        || low.starts_with("modelswitcher-")
        || low == "providerdock"
        || low.starts_with("providerdock-")
}

/// 将 `LocalUsageRecord` 格式化为符合 `storage::usage` 写入结构的 JSON。
pub fn format_local_usage_row(
    rec: &LocalUsageRecord,
    subs: &[SubscriptionAccount],
    plans: &[AgentConfigPlan],
    models_dev: &ModelsDev,
) -> Value {
    let local_dt = DateTime::from_timestamp_millis(rec.ts_ms)
        .map(|u| u.with_timezone(&Local))
        .unwrap_or_else(Local::now);

    let resolved = resolve_pricing(
        subs,
        plans,
        models_dev,
        &rec.agent_id,
        rec.provider_hint.as_deref(),
        &rec.model,
    );

    let est_cost = if rec.usage.upstream_cost.is_finite() && rec.usage.upstream_cost > 0.0 {
        rec.usage.upstream_cost
    } else if resolved.pricing.has_pricing {
        estimate_cost(&rec.usage, &resolved.pricing)
    } else {
        0.0
    };

    let sub_label = rec
        .sub_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(resolved.matched_sub_name.as_deref())
        .or_else(|| {
            rec.provider_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_gateway_provider_label(s))
        })
        .unwrap_or("本地直接调用");

    let total_input = total_input_tokens(&rec.usage);
    let hit_pct = cache_hit_percent(&rec.usage);

    let speed = match (rec.duration_ms, rec.usage.output_tokens) {
        (Some(dur), out) if dur > 0 && out > 0 => {
            let sec = (dur as f64 / 1000.0).max(0.05);
            format!("≈{} tok/s", (out as f64 / sec).round() as i64)
        }
        _ => "—".to_string(),
    };
    let ttft = match rec.ttft_ms {
        Some(ms) if ms >= 0 => format!("≈{:.1}s", ms as f64 / 1000.0),
        _ => "—".to_string(),
    };

    json!({
        "date": local_dt.format("%Y-%m-%d").to_string(),
        "time": local_dt.format("%H:%M:%S").to_string(),
        "tsMs": rec.ts_ms,
        "startedTsMs": rec.started_ts_ms.unwrap_or(0),
        "responseId": rec.response_id.as_deref().unwrap_or(""),
        "sessionId": rec.session_id.as_deref().unwrap_or(""),
        "sessionIdKind": "explicit",
        "effort": rec.effort.as_deref().unwrap_or(""),
        "source": "local",
        "extId": rec.ext_id,
        "agent": rec.agent_id,
        "sub": sub_label,
        "model": if rec.model.trim().is_empty() { "-" } else { rec.model.trim() },
        "cost": format!("${:.4}", est_cost),
        "input": total_input.to_string(),
        "output": rec.usage.output_tokens.to_string(),
        "cache": rec.usage.cache_read_tokens.to_string(),
        "cachePct": format!("{:.1}%", hit_pct),
        "speed": speed,
        "ttft": ttft,
        "status": rec.status,
        "errorBody": rec.error_body,
        "requestBody": "",
    })
}
