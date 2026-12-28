//! Harness thinking-tier definitions and incoming request detection helpers.

use crate::model::WireProtocol;
use crate::model::{ordered_bindings_default_first, AgentConfigPlan, SubscriptionAccount};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Harness 向用户暴露的思考档位（右侧桑基图列）。
///
/// `id` 是 harness 私有命名空间（如 `off`、`low`、`xhigh`），
/// 与 `ModelSpec.reasoningLevels` 的规范七档不要求一一对应，由用户映射显式指定落点。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessThinkingTier {
    pub id: String,
    pub label: String,
    pub desc: String,
    /// 0.0 ~ 1.0，保留供档位语义权重参考。
    pub target_weight: f64,
    /// 语义色键："off" | "low" | "medium" | "high" | "max"。
    pub tone: String,
}

/// Harness 能将思考档位映射投影到原生配置的能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThinkingProjection {
    /// 原生配置支持「档位 → 发送值」映射。
    TierValueMap,
    /// 原生配置只支持档位名列表，显示名与发送值相同。
    TierNameList,
    /// 通过别名模型继承档位，只能截断上限。
    AliasCap,
    /// 只能由网关运行时映射，无法投影选择器。
    GatewayOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectedTier {
    pub tier_id: String,
    pub option_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionPlan {
    Map(Vec<ProjectedTier>),
    OffOnly,
    NativeFallback,
    Invalid(String),
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingRecommendation {
    pub mappings: BTreeMap<String, BTreeMap<String, String>>,
    pub unmatched: BTreeMap<String, Vec<String>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentBinding, ModelSpec};

    #[test]
    fn auto_map_defaults_on_and_selects_nearest_levels() {
        let mut plan: AgentConfigPlan = serde_json::from_str(r#"{"agentId":"omp"}"#).unwrap();
        assert!(plan.thinking_auto_map);
        plan.bindings.push(AgentBinding {
            sub_id: "sub".into(),
            model_id: "model".into(),
        });
        let mut sub = SubscriptionAccount {
            id: "sub".into(),
            ..Default::default()
        };
        sub.models.push(ModelSpec::new(
            "model",
            1000,
            100,
            &["text"],
            &["none", "high"],
        ));
        let tiers = canonical_thinking_tiers();
        let mappings =
            recommend_thinking_mappings(&plan, std::slice::from_ref(&sub), &tiers).mappings;
        assert_eq!(mappings["sub::model"]["off"], "none");
        assert_eq!(mappings["sub::model"]["high"], "high");
        assert!(!mappings["sub::model"].contains_key("max"));
    }

    #[test]
    fn every_harness_exposes_and_rewrites_thinking_by_default() {
        for agent in crate::agents::registry().all() {
            assert!(
                !agent.thinking_tiers().is_empty(),
                "{} 缺少思考档位清单",
                agent.id()
            );
            assert_ne!(
                agent.thinking_forward_mode(),
                ThinkingForwardMode::PassthroughIdentity,
                "{} 未启用思考参数改写",
                agent.id()
            );
        }
    }

    fn levels(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|level| level.to_string()).collect()
    }

    #[test]
    fn one_to_one_recommendation_uses_semantic_exact_matches_and_non_off_targets() {
        let tiers = canonical_thinking_tiers();
        let (mapping, unmatched) = recommend_binding(&levels(&["low", "high", "max"]), &tiers);
        assert_eq!(
            mapping,
            BTreeMap::from([
                ("low".to_string(), "low".to_string()),
                ("high".to_string(), "high".to_string()),
                ("max".to_string(), "max".to_string()),
            ])
        );
        assert!(unmatched.is_empty());

        let (mapping, unmatched) = recommend_binding(
            &levels(&["low", "high", "max"]),
            &tiers
                .iter()
                .filter(|tier| matches!(tier.id.as_str(), "off" | "low" | "high"))
                .cloned()
                .collect::<Vec<_>>(),
        );
        assert_eq!(mapping.get("low").map(String::as_str), Some("low"));
        assert_eq!(mapping.get("high").map(String::as_str), Some("high"));
        assert!(!mapping.contains_key("off"));
        assert_eq!(unmatched, vec!["max".to_string()]);
    }

    #[test]
    fn projection_plan_rejects_off_only_non_none_and_direct_list_non_identity() {
        let mut sub = SubscriptionAccount {
            id: "sub".into(),
            ..Default::default()
        };
        sub.models.push(ModelSpec::new(
            "model",
            1000,
            100,
            &["text"],
            &["none", "low", "high"],
        ));
        let tiers = canonical_thinking_tiers();
        let mut plan: AgentConfigPlan = serde_json::from_str(r#"{"agentId":"dsh"}"#).unwrap();
        plan.thinking_auto_map = false;
        plan.route_mode = "direct".into();
        plan.thinking_level_mappings.insert(
            "sub::model".into(),
            BTreeMap::from([("off".into(), "low".into())]),
        );
        assert!(projection_plan_for_binding(
            &plan,
            std::slice::from_ref(&sub),
            &tiers,
            "sub::model",
            ThinkingProjection::TierValueMap,
        )
        .is_err());

        plan.thinking_level_mappings.insert(
            "sub::model".into(),
            BTreeMap::from([("high".into(), "low".into())]),
        );
        assert!(projection_plan_for_binding(
            &plan,
            std::slice::from_ref(&sub),
            &tiers,
            "sub::model",
            ThinkingProjection::TierNameList,
        )
        .is_err());
    }

    #[test]
    fn one_to_one_recommendation_matches_brute_force_for_all_subset_pairs() {
        let all_levels = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        let tiers = canonical_thinking_tiers();

        for model_mask in 1..(1usize << all_levels.len()) {
            let models: Vec<String> = all_levels
                .iter()
                .enumerate()
                .filter(|(index, _)| model_mask & (1usize << index) != 0)
                .map(|(_, level)| level.to_string())
                .collect();
            for tier_mask in 1..(1usize << tiers.len()) {
                let targets: Vec<HarnessThinkingTier> = tiers
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| tier_mask & (1usize << index) != 0)
                    .map(|(_, tier)| tier.clone())
                    .collect();
                let (actual, actual_unmatched) = recommend_binding(&models, &targets);
                let (expected, expected_unmatched) = brute_force_recommendation(&models, &targets);
                assert_eq!(actual, expected, "models={models:?} targets={targets:?}");
                assert_eq!(
                    actual_unmatched, expected_unmatched,
                    "models={models:?} targets={targets:?}"
                );
            }
        }
    }

    fn brute_force_recommendation(
        models: &[String],
        targets: &[HarnessThinkingTier],
    ) -> (BTreeMap<String, String>, Vec<String>) {
        fn better(candidate: &MatchState, current: &MatchState) -> bool {
            if candidate.exact != current.exact {
                return candidate.exact > current.exact;
            }
            if candidate.path.len() != current.path.len() {
                return candidate.path.len() > current.path.len();
            }
            if candidate.cost != current.cost {
                return candidate.cost < current.cost;
            }
            if candidate.target_weights != current.target_weights {
                return candidate.target_weights < current.target_weights;
            }
            candidate.path < current.path
        }

        fn visit(
            index: usize,
            models: &[String],
            targets: &[HarnessThinkingTier],
            used: &mut HashSet<usize>,
            state: &MatchState,
            best: &mut Option<MatchState>,
        ) {
            if index == models.len() {
                if best.as_ref().is_none_or(|current| better(state, current)) {
                    *best = Some(state.clone());
                }
                return;
            }
            let model = &models[index];
            visit(index + 1, models, targets, used, state, best);
            for (target_index, target) in targets.iter().enumerate() {
                if used.contains(&target_index) {
                    continue;
                }
                if model == "none" && target.id != "off" {
                    continue;
                }
                if model != "none" && target.id == "off" {
                    continue;
                }
                let Some(model_weight) = reasoning_weight(model) else {
                    continue;
                };
                let target_weight = (target.target_weight * 100.0).round() as i32;
                let mut candidate = state.clone();
                candidate.cost += (model_weight - target_weight).abs();
                if model == &target.id || (model == "none" && target.id == "off") {
                    candidate.exact += 1;
                }
                candidate.target_weights.push(target_weight);
                candidate.path.push((model.clone(), target.id.clone()));
                used.insert(target_index);
                visit(index + 1, models, targets, used, &candidate, best);
                used.remove(&target_index);
            }
        }

        let mut best = None;
        visit(
            0,
            models,
            targets,
            &mut HashSet::new(),
            &MatchState {
                cost: 0,
                exact: 0,
                target_weights: Vec::new(),
                path: Vec::new(),
            },
            &mut best,
        );
        let best = best.expect("at least the empty matching exists");
        let mut mapping = BTreeMap::new();
        for (model, tier) in &best.path {
            mapping.insert(tier.clone(), model.clone());
        }
        let unmatched = models
            .iter()
            .filter(|model| !mapping.values().any(|option| option == *model))
            .cloned()
            .collect();
        (mapping, unmatched)
    }
}

/// Harness 的思考参数转发模式；网关运行时按此分派映射改写策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThinkingForwardMode {
    /// schema 与 PD 七档同构：按映射改写后原样透传（opencode/omp/codex/kimi/dsh）。
    CanonicalPassthrough,
    /// 档位清单是 harness 私有的，但线协议字段与标准同名：按映射改写后写同名字段。
    PrivateSchema,
    /// 别名继承架构：配置层无法逐档声明（behavesAs），仅在网关运行时按映射改写
    /// （claude-desktop / claude）。
    AliasInherited,
    /// harness 配置无思考字段：任何情况下不干预请求。
    PassthroughIdentity,
}

/// 入站请求携带的思考状态（网关 Step 1 识别产出）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IncomingThinking {
    /// 未携带任何思考字段——不主动注入，除非 off 档显式映射且目标非 none。
    Absent,
    /// 显式关闭（`"none"`/`"off"`/`thinking.type == "disabled"` 等）。
    ExplicitOff,
    /// 携带档位（已归一化为 harness 标准档位 ID；Anthropic budget 经桶划分后的桶名）。
    Tier(String),
}

/// 与 PD 七档同构的 harness（OpenCode / omp / Codex / DSH / Kimi / Pi 等）的标准档位清单，
/// 含关闭档。各子类直接复用，避免跨文件硬编码。
pub fn canonical_thinking_tiers() -> Vec<HarnessThinkingTier> {
    vec![
        HarnessThinkingTier {
            id: "off".into(),
            label: "Off".into(),
            desc: "不启用思考，直接输出".into(),
            target_weight: 0.0,
            tone: "off".into(),
        },
        HarnessThinkingTier {
            id: "minimal".into(),
            label: "minimal".into(),
            desc: "极轻量校验".into(),
            target_weight: 0.15,
            tone: "low".into(),
        },
        HarnessThinkingTier {
            id: "low".into(),
            label: "low".into(),
            desc: "低预算快速响应".into(),
            target_weight: 0.3,
            tone: "low".into(),
        },
        HarnessThinkingTier {
            id: "medium".into(),
            label: "medium".into(),
            desc: "标准推理".into(),
            target_weight: 0.55,
            tone: "medium".into(),
        },
        HarnessThinkingTier {
            id: "high".into(),
            label: "high".into(),
            desc: "高预算深度推理".into(),
            target_weight: 0.8,
            tone: "high".into(),
        },
        HarnessThinkingTier {
            id: "xhigh".into(),
            label: "xhigh".into(),
            desc: "超高预算".into(),
            target_weight: 0.92,
            tone: "high".into(),
        },
        HarnessThinkingTier {
            id: "max".into(),
            label: "max".into(),
            desc: "最大思考预算".into(),
            target_weight: 1.0,
            tone: "max".into(),
        },
    ]
}

fn reasoning_weight(level: &str) -> Option<i32> {
    match level {
        "none" => Some(0),
        "minimal" => Some(15),
        "low" => Some(30),
        "medium" => Some(55),
        "high" => Some(80),
        "xhigh" => Some(92),
        "max" => Some(100),
        _ => None,
    }
}

#[derive(Clone, Debug)]
struct MatchState {
    cost: i32,
    exact: i32,
    target_weights: Vec<i32>,
    path: Vec<(String, String)>,
}

fn state_is_better(candidate: &MatchState, current: &MatchState) -> bool {
    candidate
        .cost
        .cmp(&current.cost)
        .then_with(|| current.exact.cmp(&candidate.exact))
        .then_with(|| candidate.target_weights.cmp(&current.target_weights))
        .then_with(|| candidate.path.cmp(&current.path))
        .is_lt()
}

fn recommend_binding(
    levels: &[String],
    tiers: &[HarnessThinkingTier],
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut tier_map = BTreeMap::new();
    let mut used_tiers = HashSet::new();
    let mut used_models = HashSet::new();

    // 语义同名优先锁定；none 与 off 视为同名。
    for level in levels {
        let wanted = if level == "none" {
            "off"
        } else {
            level.as_str()
        };
        if let Some(tier) = tiers
            .iter()
            .find(|tier| tier.id == wanted && !used_tiers.contains(&tier.id))
        {
            tier_map.insert(tier.id.clone(), level.clone());
            used_tiers.insert(tier.id.clone());
            used_models.insert(level.clone());
        }
    }

    let models: Vec<String> = levels
        .iter()
        .filter(|level| level.as_str() != "none" && !used_models.contains(*level))
        .cloned()
        .collect();
    let mut targets: Vec<HarnessThinkingTier> = tiers
        .iter()
        .filter(|tier| tier.id != "off" && !used_tiers.contains(&tier.id))
        .cloned()
        .collect();
    targets.sort_by(|a, b| {
        a.target_weight
            .total_cmp(&b.target_weight)
            .then_with(|| a.id.cmp(&b.id))
    });

    let n = models.len();
    let m = targets.len();
    let k = n.min(m);
    let mut dp = vec![None; 1usize << m];
    dp[0] = Some(MatchState {
        cost: 0,
        exact: 0,
        target_weights: Vec::new(),
        path: Vec::new(),
    });

    for (i, model) in models.iter().enumerate() {
        let mut next = vec![None; 1usize << m];
        for (mask, current) in dp.iter().enumerate() {
            let Some(current) = current else { continue };
            let used = mask.count_ones() as usize;
            if used < k {
                for (j, target) in targets.iter().enumerate() {
                    if mask & (1usize << j) != 0 {
                        continue;
                    }
                    let Some(model_weight) = reasoning_weight(model) else {
                        continue;
                    };
                    let target_weight = (target.target_weight * 100.0).round() as i32;
                    let mut candidate = current.clone();
                    candidate.cost += (model_weight - target_weight).abs();
                    if model == &target.id {
                        candidate.exact += 1;
                    }
                    candidate.target_weights.push(target_weight);
                    candidate.path.push((model.clone(), target.id.clone()));
                    let next_mask = mask | (1usize << j);
                    if next[next_mask]
                        .as_ref()
                        .is_none_or(|existing| state_is_better(&candidate, existing))
                    {
                        next[next_mask] = Some(candidate);
                    }
                }
            }
            // 只有剩余模型仍足够填满 k 对时才允许跳过。
            if n - (i + 1) >= k - used
                && next[mask]
                    .as_ref()
                    .is_none_or(|existing| state_is_better(current, existing))
            {
                next[mask] = Some(current.clone());
            }
        }
        dp = next;
    }

    let best = dp
        .into_iter()
        .enumerate()
        .filter(|(mask, _)| mask.count_ones() as usize == k)
        .filter_map(|(_, state)| state)
        .min_by(|a, b| {
            a.cost
                .cmp(&b.cost)
                .then_with(|| b.exact.cmp(&a.exact))
                .then_with(|| a.target_weights.cmp(&b.target_weights))
                .then_with(|| a.path.cmp(&b.path))
        });

    let mut unmatched = Vec::new();
    if let Some(best) = best {
        for (model, tier) in best.path {
            tier_map.insert(tier, model);
        }
    }
    for model in levels {
        if !tier_map.values().any(|option| option == model) {
            unmatched.push(model.clone());
        }
    }
    (tier_map, unmatched)
}

/// 生成一对一就近推荐，并返回每个绑定无法暴露的模型档位。
pub fn recommend_thinking_mappings(
    plan: &AgentConfigPlan,
    subs: &[SubscriptionAccount],
    tiers: &[HarnessThinkingTier],
) -> ThinkingRecommendation {
    let mut mappings = BTreeMap::new();
    let mut unmatched = BTreeMap::new();
    for binding in ordered_bindings_default_first(plan) {
        let Some(raw_levels) = subs
            .iter()
            .find(|sub| sub.id == binding.sub_id)
            .and_then(|sub| sub.models.iter().find(|model| model.id == binding.model_id))
            .map(|model| model.reasoning_levels.clone())
        else {
            continue;
        };
        let levels = crate::agents::config_io::normalize_reasoning_levels(&raw_levels);
        if levels.is_empty() {
            continue;
        }
        let key = format!("{}::{}", binding.sub_id, binding.model_id);
        let (tier_map, missing) = recommend_binding(&levels, tiers);
        if !tier_map.is_empty() {
            mappings.insert(key.clone(), tier_map);
        }
        if !missing.is_empty() {
            unmatched.insert(key, missing);
        }
    }
    ThinkingRecommendation {
        mappings,
        unmatched,
    }
}

/// 自动映射与手动映射的唯一解析入口。
pub fn effective_thinking_mappings(
    plan: &AgentConfigPlan,
    subs: &[SubscriptionAccount],
    tiers: &[HarnessThinkingTier],
) -> BTreeMap<String, BTreeMap<String, String>> {
    if plan.thinking_auto_map {
        recommend_thinking_mappings(plan, subs, tiers).mappings
    } else {
        plan.thinking_level_mappings.clone()
    }
}

/// 为单个绑定计算可写入 Harness 的投影计划。
pub fn projection_plan_for_binding(
    plan: &AgentConfigPlan,
    subs: &[SubscriptionAccount],
    tiers: &[HarnessThinkingTier],
    binding_key: &str,
    projection: ThinkingProjection,
) -> Result<ProjectionPlan, String> {
    let Some((sub_id, model_id)) = binding_key.split_once("::") else {
        return Ok(ProjectionPlan::NativeFallback);
    };
    let Some(levels) = subs
        .iter()
        .find(|sub| sub.id == sub_id)
        .and_then(|sub| sub.models.iter().find(|model| model.id == model_id))
        .map(|model| crate::agents::config_io::normalize_reasoning_levels(&model.reasoning_levels))
    else {
        return Ok(ProjectionPlan::NativeFallback);
    };
    if levels.is_empty() || levels.iter().all(|level| level == "none") {
        return Ok(ProjectionPlan::OffOnly);
    }

    let mappings = effective_thinking_mappings(plan, subs, tiers);
    let Some(tier_map) = mappings.get(binding_key) else {
        return Ok(if plan.thinking_auto_map {
            ProjectionPlan::OffOnly
        } else {
            ProjectionPlan::NativeFallback
        });
    };
    if tier_map.is_empty() {
        return Ok(if plan.thinking_auto_map {
            ProjectionPlan::OffOnly
        } else {
            ProjectionPlan::NativeFallback
        });
    }
    if tier_map.len() == 1 && tier_map.contains_key("off") {
        return if tier_map.get("off").map(String::as_str) == Some("none") {
            Ok(ProjectionPlan::OffOnly)
        } else {
            Err("仅连接 Off 且映射到非 none 时，Harness 无法只显示 Off 却发送其他档位；请至少连接一个非 Off 档位，或将 Off 改为 none".into())
        };
    }
    if projection == ThinkingProjection::TierNameList && plan.route_mode == "direct" {
        let invalid = tier_map
            .iter()
            .any(|(tier, option)| !(tier == "off" && option == "none") && tier != option);
        if invalid {
            return Err(
                "当前 Harness 在直写模式下只能写入模型原生档位名；请切换到本地路由，或改用恒等映射"
                    .into(),
            );
        }
    }

    let valid_tiers: HashSet<&str> = tiers.iter().map(|tier| tier.id.as_str()).collect();
    let valid_levels: HashSet<&str> = levels.iter().map(String::as_str).collect();
    let mut entries = Vec::new();
    for tier in tiers {
        let Some(option) = tier_map.get(&tier.id) else {
            continue;
        };
        if valid_tiers.contains(tier.id.as_str()) && valid_levels.contains(option.as_str()) {
            entries.push(ProjectedTier {
                tier_id: tier.id.clone(),
                option_id: option.clone(),
            });
        }
    }
    if entries.is_empty() {
        Ok(if plan.thinking_auto_map {
            ProjectionPlan::OffOnly
        } else {
            ProjectionPlan::NativeFallback
        })
    } else {
        Ok(ProjectionPlan::Map(entries))
    }
}

/// Claude Code / Desktop 的 Effort 界面名称（英文标题式）。
pub fn claude_thinking_tiers() -> Vec<HarnessThinkingTier> {
    let mut tiers: Vec<HarnessThinkingTier> = canonical_thinking_tiers()
        .into_iter()
        .filter(|t| t.id != "minimal")
        .collect();
    for tier in &mut tiers {
        let label = match tier.id.as_str() {
            "low" => "Low",
            "medium" => "Medium",
            "high" => "High",
            "xhigh" => "Xhigh",
            "max" => "Max",
            _ => "Off",
        };
        tier.label = label.into();
    }
    tiers
}

/// 父类默认的入站档位识别：按线协议读取字段并归一化为 `IncomingThinking`。
///
/// - `OpenAiChat`：`reasoning_effort`；
/// - `OpenAiResponses`：`reasoning.effort`；
/// - `Anthropic`：`output_config.effort` → `thinking.budget_tokens`（按桶）→ `thinking.type`。
///
/// 子类一般无需覆写；需要私有归档规则（如 Antigravity 剥 model 后缀）时覆写
/// `Agent::incoming_tier_of` 而非本函数。
pub fn default_read_incoming_thinking(req: &Value, protocol: WireProtocol) -> IncomingThinking {
    let off_like = |s: &str| {
        let l = s.trim().to_ascii_lowercase();
        l == "none" || l == "off" || l == "disabled"
    };
    match protocol {
        WireProtocol::OpenAiChat => {
            if let Some(s) = req
                .get("reasoning_effort")
                .or_else(|| req.pointer("/chat_template_kwargs/reasoning_effort"))
                .or_else(|| req.pointer("/reasoning/effort"))
                .and_then(|v| v.as_str())
            {
                return if off_like(s) {
                    IncomingThinking::ExplicitOff
                } else {
                    IncomingThinking::Tier(s.trim().to_ascii_lowercase())
                };
            }
            if req
                .get("enable_thinking")
                .or_else(|| req.pointer("/chat_template_kwargs/enable_thinking"))
                .and_then(|v| v.as_bool())
                == Some(false)
            {
                return IncomingThinking::ExplicitOff;
            }
            if let Some(ty) = req.pointer("/thinking/type").and_then(|v| v.as_str()) {
                if off_like(ty) {
                    return IncomingThinking::ExplicitOff;
                }
            }
            if let Some(effort) = req.pointer("/thinking/effort").and_then(|v| v.as_str()) {
                return if off_like(effort) {
                    IncomingThinking::ExplicitOff
                } else {
                    IncomingThinking::Tier(effort.trim().to_ascii_lowercase())
                };
            }
            IncomingThinking::Absent
        }
        WireProtocol::OpenAiResponses => req
            .get("reasoning")
            .and_then(|r| r.get("effort"))
            .and_then(|v| v.as_str())
            .map(|s| {
                if off_like(s) {
                    IncomingThinking::ExplicitOff
                } else {
                    IncomingThinking::Tier(s.trim().to_ascii_lowercase())
                }
            })
            .unwrap_or(IncomingThinking::Absent),
        WireProtocol::Anthropic => {
            if let Some(e) = req
                .pointer("/output_config/effort")
                .and_then(|v| v.as_str())
            {
                return if off_like(e) {
                    IncomingThinking::ExplicitOff
                } else {
                    IncomingThinking::Tier(e.trim().to_ascii_lowercase())
                };
            }
            let thinking = req.get("thinking");
            let ty = thinking
                .and_then(|t| t.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if off_like(ty) {
                return IncomingThinking::ExplicitOff;
            }
            if let Some(b) = thinking
                .and_then(|t| t.get("budget_tokens"))
                .and_then(|v| v.as_i64())
            {
                // 与 protocol/ir/effort.rs::bucket_budget 同尺：<=1024 minimal，<=3000 low，
                // <=12000 medium，<=24000 high，其余 xhigh（max 仅在显式 effort 时成立）。
                let tier = if b <= 1024 {
                    "minimal"
                } else if b <= 3000 {
                    "low"
                } else if b <= 12000 {
                    "medium"
                } else if b <= 24000 {
                    "high"
                } else {
                    "xhigh"
                };
                return IncomingThinking::Tier(tier.to_string());
            }
            if ty == "adaptive" {
                // adaptive 且未给 budget/effort：归均衡档；无 medium 档的 harness 由
                // incoming_tier_of 覆写就近归档。
                return IncomingThinking::Tier("medium".to_string());
            }
            if ty.is_empty() {
                IncomingThinking::Absent
            } else {
                IncomingThinking::Tier(ty.to_ascii_lowercase())
            }
        }
    }
}
