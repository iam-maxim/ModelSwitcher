use crate::agents::config_io::*;
use crate::agents::{
    anthropic_endpoint_for_sub, command_exists, projection_plan_for_binding, Agent,
    AgentDescriptor, PlanCtx, ProjectionPlan, ThinkingForwardMode, ThinkingProjection,
};
use crate::model::WireProtocol;
use crate::paths::{backups_dir, expand_home};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

pub struct ClaudeCodeAgent;

fn normalize_effort_level(level: &str) -> Option<&'static str> {
    match level {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn effort_rank(level: &str) -> u8 {
    match level {
        "low" => 0,
        "medium" => 1,
        "high" => 2,
        "xhigh" => 3,
        "max" => 4,
        _ => 0,
    }
}

fn projected_max_effort(ctx: &PlanCtx<'_>, binding_key: &str) -> Option<&'static str> {
    let projection = projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &ClaudeCodeAgent.thinking_tiers(),
        binding_key,
        ThinkingProjection::AliasCap,
    )
    .unwrap_or_else(ProjectionPlan::Invalid);
    match projection {
        ProjectionPlan::Map(entries) => entries
            .iter()
            .filter_map(|entry| normalize_effort_level(&entry.tier_id))
            .max_by_key(|level| effort_rank(level)),
        ProjectionPlan::OffOnly | ProjectionPlan::NativeFallback => None,
        ProjectionPlan::Invalid(reason) => {
            crate::logger::warn(
                "modelswitcher.agents.claude",
                &format!("思考档位投影回退到原生行为: {}", reason),
            );
            None
        }
    }
}

fn apply_model_effort_caps(
    root: &mut Value,
    caps: &[(String, Option<&'static str>)],
    previous_managed_models: &[String],
) {
    let Some(obj) = root.as_object_mut() else {
        return;
    };
    if obj
        .get("modelSettings")
        .is_some_and(|value| !value.is_object())
    {
        crate::logger::warn(
            "modelswitcher.agents.claude",
            "modelSettings 不是对象，保留原配置并跳过思考上限投影",
        );
        return;
    }
    let remove_empty = {
        let Some(settings) = obj
            .entry("modelSettings")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        else {
            return;
        };
        let mut empty_models = Vec::new();
        let current_models: HashSet<&str> = caps.iter().map(|(model, _)| model.as_str()).collect();
        for model_id in previous_managed_models {
            if current_models.contains(model_id.as_str()) {
                continue;
            }
            if let Some(entry) = settings.get_mut(model_id).and_then(Value::as_object_mut) {
                entry.remove("maxEffortLevel");
                if entry.is_empty() {
                    empty_models.push(model_id.clone());
                }
            }
        }
        for (model_id, cap) in caps {
            match cap {
                Some(cap) => {
                    let entry = settings
                        .entry(model_id.clone())
                        .or_insert_with(|| json!({}));
                    if let Some(entry) = entry.as_object_mut() {
                        entry.insert("maxEffortLevel".into(), json!(cap));
                    }
                }
                None => {
                    if let Some(entry) = settings.get_mut(model_id).and_then(Value::as_object_mut) {
                        entry.remove("maxEffortLevel");
                        if entry.is_empty() {
                            empty_models.push(model_id.clone());
                        }
                    }
                }
            }
        }
        for model_id in empty_models {
            settings.remove(&model_id);
        }
        settings.is_empty()
    };
    if remove_empty {
        obj.remove("modelSettings");
    }
}

/// 更新 settings.json 中由 ModelSwitcher 管理的自定义 ENV。
/// 先移除上一批自定义键，再写入新值，避免删除配置项后旧键残留。
pub fn write_custom_env(
    previous: &BTreeMap<String, String>,
    next: &BTreeMap<String, String>,
) -> Result<(), String> {
    let path = "~/.claude/settings.json";
    let real = expand_home(path);
    let mut root = read_jsonc_strict(&real)?;
    let mut env = root
        .get("env")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for key in previous.keys() {
        env.remove(key);
    }
    let next = crate::agents::env_policy::validate_env_map(next.clone())?;
    for (key, value) in &next {
        env.insert(key.clone(), json!(value));
    }
    if env.is_empty() {
        root.as_object_mut().map(|obj| obj.remove("env"));
    } else {
        root["env"] = Value::Object(env);
    }
    atomic_write_private("claude", path, &json_pretty(&root))
}

pub(crate) fn render_claude_code_settings(ctx: &PlanCtx<'_>, mut root: Value) -> String {
    let plan = ctx.plan;
    if !root.is_object() {
        root = json!({});
    }
    let def_sub = ctx.find_sub(&plan.default_binding.sub_id);
    let mut env = root
        .get("env")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if plan.route_mode == "proxy" {
        env.insert(
            "ANTHROPIC_BASE_URL".into(),
            json!(format!(
                "http://127.0.0.1:{}/route/claude",
                plan.gateway_port
            )),
        );
        env.insert(
            "ANTHROPIC_AUTH_TOKEN".into(),
            json!(crate::gateway_auth::agent_gateway_token()),
        );
    } else {
        env.insert(
            "ANTHROPIC_BASE_URL".into(),
            json!(anthropic_endpoint_for_sub(def_sub)),
        );
        let token = match def_sub {
            Some(s) if !s.api_key.is_empty() => s.api_key.clone(),
            _ => "sk-••••".to_string(),
        };
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), json!(token));
    }
    // 不再写入 ANTHROPIC_MODEL，避免覆盖 settings.json 的 `model` 字段导致 /model 切换在下次启动失效。
    env.remove("ANTHROPIC_MODEL");
    let alias_keys = [
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    ];
    let exposed_map = ctx.exposed_model_map();
    let default_exposed_model = if plan.default_binding.model_id.is_empty() {
        String::new()
    } else if plan.route_mode == "proxy" {
        exposed_map
            .get(&(
                plan.default_binding.sub_id.clone(),
                plan.default_binding.model_id.clone(),
            ))
            .map(|v| v.exposed_id.clone())
            .unwrap_or_else(|| plan.default_binding.model_id.clone())
    } else {
        plan.default_binding.model_id.clone()
    };
    if !default_exposed_model.is_empty() {
        for key in alias_keys {
            env.insert(key.into(), json!(default_exposed_model));
        }
        root["model"] = json!(default_exposed_model);
    } else {
        for key in alias_keys {
            env.remove(key);
        }
        if let Some(obj) = root.as_object_mut() {
            obj.remove("model");
        }
    }
    // 用户显式配置的自定义 ENV 优先级最高，可覆盖生成值（仍必须通过安全策略）。
    for (key, value) in &plan.env {
        if crate::agents::env_policy::is_allowed_env_key(key) {
            env.insert(key.trim().to_string(), json!(value));
        }
    }
    root["env"] = Value::Object(env);

    // 写入 modelPicker，使 Claude Code /model 列表与 ModelSwitcher 配置一致。
    let previous_managed_models: Vec<String> = root
        .pointer("/modelPicker/options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter_map(|option| option.get("model").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut options = vec![];
    let mut effort_caps = Vec::new();
    for b in ctx.ordered() {
        if b.model_id.is_empty() {
            continue;
        }
        if plan.route_mode != "proxy"
            && !plan.default_binding.sub_id.is_empty()
            && b.sub_id != plan.default_binding.sub_id
        {
            continue;
        }
        let info = exposed_map.get(&(b.sub_id.clone(), b.model_id.clone()));
        let exposed_id = if plan.route_mode == "proxy" {
            info.map(|v| v.exposed_id.as_str())
                .unwrap_or(b.model_id.as_str())
        } else {
            b.model_id.as_str()
        };
        if !seen.insert(exposed_id.to_string()) {
            continue;
        }
        effort_caps.push((
            exposed_id.to_string(),
            projected_max_effort(ctx, &format!("{}::{}", b.sub_id, b.model_id)),
        ));
        let sub = ctx.find_sub(&b.sub_id);
        let spec = ctx.find_spec(&b.sub_id, &b.model_id);
        let shown = info
            .map(|v| v.display_name.as_str())
            .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
        let mut entry = json!({
            "model": exposed_id,
            "label": shown,
        });
        if let Some(s) = sub.filter(|s| !s.name.is_empty()) {
            let desc = if shown != b.model_id {
                format!("{} · {}", s.name, b.model_id)
            } else {
                s.name.clone()
            };
            entry["description"] = json!(desc);
        } else if shown != b.model_id {
            entry["description"] = json!(b.model_id);
        }
        if !b.model_id.to_lowercase().starts_with("claude-")
            && spec.is_some_and(|s| !s.reasoning_levels.is_empty())
        {
            entry["behavesAs"] = json!("claude-sonnet-4-6");
        }
        options.push(entry);
    }
    if options.is_empty() {
        if let Some(obj) = root.as_object_mut() {
            obj.remove("modelPicker");
        }
    } else {
        root["modelPicker"] = json!({
            "replaceBuiltInOptions": true,
            "options": options,
        });
    }
    apply_model_effort_caps(&mut root, &effort_caps, &previous_managed_models);

    json_pretty(&root)
}

pub(crate) fn reset_claude_code_in(
    settings_path: &Path,
    backup_root: &Path,
) -> Result<String, String> {
    if settings_path.is_file() {
        atomic_replace(settings_path, "{}\n")?;
    }
    clear_agent_backups_in(backup_root, &["claude"]);
    Ok("已重置 Claude Code 为官方默认配置".into())
}

impl Agent for ClaudeCodeAgent {
    fn id(&self) -> &str {
        "claude"
    }

    fn is_installed(&self) -> bool {
        command_exists("claude")
    }

    fn icon_file(&self) -> &str {
        "claude-color.svg"
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: "claude".into(),
            display_name: "Claude Code".into(),
            icon_glyph: "✳".into(),
            supports_multi_provider: true,
            primary_config_path: "~/.claude/settings.json".into(),
            skills_dir: "~/.claude/skills".into(),
        }
    }

    // ---- Thinking tiers ----

    fn thinking_tiers(&self) -> Vec<crate::agents::HarnessThinkingTier> {
        // 该 harness 的目录不包含 minimal 档；关闭 + low/medium/high/xhigh/max。
        crate::agents::claude_thinking_tiers()
    }

    fn thinking_forward_mode(&self) -> ThinkingForwardMode {
        ThinkingForwardMode::AliasInherited
    }

    fn thinking_projection(&self) -> ThinkingProjection {
        ThinkingProjection::AliasCap
    }

    fn default_ingress_protocol(&self) -> WireProtocol {
        WireProtocol::Anthropic
    }

    fn normalize_incoming_model(&self, model_id: &str) -> String {
        if model_id.to_lowercase().ends_with("[1m]") {
            model_id[..model_id.len() - 4].to_string()
        } else {
            model_id.to_string()
        }
    }

    fn preview_config(&self, ctx: &PlanCtx<'_>) -> String {
        let real = expand_home("~/.claude/settings.json");
        let mut root = read_jsonc(&real);
        if !root.is_object() {
            root = json!({});
        }
        render_claude_code_settings(ctx, root)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let path = "~/.claude/settings.json";
        let real = expand_home(path);
        let _ = read_jsonc_strict(&real)?;
        atomic_write_private("claude", path, &self.preview_config(ctx))?;
        Ok(format!("已写入 {}", path))
    }

    fn restore(&self) -> Result<(), String> {
        let real = expand_home("~/.claude/settings.json");
        if backup_file_path("claude", &real).exists() {
            restore_backup("claude", "~/.claude/settings.json")
        } else if real.exists() {
            let mut root = read_jsonc_strict(&real)?;
            if let Some(obj) = root.as_object_mut() {
                obj.remove("modelPicker");
                obj.remove("model");
                if let Some(env) = obj.get_mut("env").and_then(|v| v.as_object_mut()) {
                    for key in [
                        "ANTHROPIC_BASE_URL",
                        "ANTHROPIC_AUTH_TOKEN",
                        "ANTHROPIC_MODEL",
                        "ANTHROPIC_DEFAULT_SONNET_MODEL",
                        "ANTHROPIC_DEFAULT_OPUS_MODEL",
                        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                    ] {
                        env.remove(key);
                    }
                }
            }
            write_atomic(&real, json_pretty(&root).as_bytes())
                .map_err(|e| format!("还原 Claude Code 配置失败：{}", e))
        } else {
            Ok(())
        }
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        // Preserving merge: ~/.claude.json holds lots of state the app itself
        // writes; only ModelSwitcher-owned mcpServers entries may be replaced.
        merge_json_mcp_and_write_preserving(
            "claude",
            "~/.claude.json",
            "mcpServers",
            servers,
            JsonMcpFormat::Standard,
            None,
        )
    }

    fn scan_mcp(&self) -> Vec<Value> {
        read_json_mcp("~/.claude.json", "mcpServers")
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        remove_owned_mcp_entries("claude", "~/.claude.json", "mcpServers")?;
        reset_claude_code_in(&expand_home("~/.claude/settings.json"), &backups_dir())
    }

    fn local_usage_source(&self) -> Option<Box<dyn crate::usage_import::UsageSource>> {
        Some(Box::new(
            crate::usage_import::claude_code::ClaudeCodeUsageSource::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentBinding, AgentConfigPlan, ModelSpec, SubscriptionAccount};
    use std::collections::BTreeMap;

    fn fixture(
        mode: &str,
        levels: &[&str],
        mappings: &[(&str, &str)],
    ) -> (AgentConfigPlan, Vec<SubscriptionAccount>) {
        let binding = AgentBinding {
            sub_id: "sub".into(),
            model_id: "model".into(),
        };
        let mut plan = AgentConfigPlan {
            agent_id: "claude".into(),
            enabled: true,
            route_mode: mode.into(),
            gateway_port: 18080,
            bindings: vec![binding.clone()],
            default_binding: binding,
            lock_auxiliary_model: false,
            env: Default::default(),
            thinking_auto_map: false,
            thinking_level_mappings: BTreeMap::from([(
                "sub::model".into(),
                mappings
                    .iter()
                    .map(|(tier, option)| (tier.to_string(), option.to_string()))
                    .collect(),
            )]),
        };
        if mappings.is_empty() {
            plan.thinking_level_mappings.clear();
        }
        let sub = SubscriptionAccount {
            id: "sub".into(),
            provider_id: "custom".into(),
            name: "Sub".into(),
            endpoint: "https://example.com".into(),
            api_key: "sk-test".into(),
            models: vec![ModelSpec::new("model", 128, 8, &["text"], levels)],
            ..Default::default()
        };
        (plan, vec![sub])
    }

    #[test]
    fn claude_code_projects_per_model_alias_ceilings_from_connected_tiers() {
        let (mut plan, mut subs) = fixture(
            "proxy",
            &["none", "low", "high", "max"],
            &[("off", "none"), ("low", "max"), ("high", "low")],
        );
        subs[0]
            .models
            .push(ModelSpec::new("other", 128, 8, &["text"], &["none", "max"]));
        plan.bindings.push(AgentBinding {
            sub_id: "sub".into(),
            model_id: "other".into(),
        });
        plan.thinking_level_mappings.insert(
            "sub::other".into(),
            BTreeMap::from([("max".into(), "max".into())]),
        );
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        let value: Value =
            serde_json::from_str(&render_claude_code_settings(&ctx, json!({}))).unwrap();
        assert_eq!(
            value["modelPicker"]["options"][0]["behavesAs"],
            "claude-sonnet-4-6"
        );
        assert_eq!(value["modelSettings"]["model"]["maxEffortLevel"], "high");
        assert_eq!(value["modelSettings"]["other"]["maxEffortLevel"], "max");
        assert!(value["modelPicker"]["options"][0]
            .get("maxEffortLevel")
            .is_none());
        assert_eq!(
            ClaudeCodeAgent.thinking_projection(),
            ThinkingProjection::AliasCap
        );
    }

    #[test]
    fn claude_code_removes_stale_managed_caps_but_preserves_user_settings() {
        let (plan, subs) = fixture("proxy", &["low", "high"], &[("low", "low")]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        let root = json!({
            "modelPicker": {
                "replaceBuiltInOptions": true,
                "options": [{"model": "old-managed", "label": "Old"}]
            },
            "modelSettings": {
                "old-managed": {"maxEffortLevel": "max"},
                "user-model": {"maxEffortLevel": "high", "temperature": 0.2}
            }
        });
        let value: Value = serde_json::from_str(&render_claude_code_settings(&ctx, root)).unwrap();
        assert!(value["modelSettings"].get("old-managed").is_none());
        assert_eq!(
            value["modelSettings"]["user-model"]["maxEffortLevel"],
            "high"
        );
        assert_eq!(value["modelSettings"]["user-model"]["temperature"], 0.2);
    }

    #[test]
    fn claude_code_invalid_projection_keeps_behaves_as_without_a_cap() {
        let (plan, subs) = fixture("direct", &["low", "high"], &[("off", "low")]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        let value: Value =
            serde_json::from_str(&render_claude_code_settings(&ctx, json!({}))).unwrap();
        assert_eq!(
            value["modelPicker"]["options"][0]["behavesAs"],
            "claude-sonnet-4-6"
        );
        assert!(value.get("modelSettings").is_none());
    }

    #[test]
    fn claude_code_native_fallback_removes_only_managed_cap_fields() {
        let (plan, subs) = fixture("direct", &["low", "high"], &[]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        let root = json!({
            "modelSettings": {
                "model": {"maxEffortLevel": "high", "autoCompactWindow": 200000},
                "other": {"maxEffortLevel": "max"}
            }
        });
        let value: Value = serde_json::from_str(&render_claude_code_settings(&ctx, root)).unwrap();
        assert!(value["modelSettings"]["model"]
            .get("maxEffortLevel")
            .is_none());
        assert_eq!(value["modelSettings"]["model"]["autoCompactWindow"], 200000);
        assert_eq!(value["modelSettings"]["other"]["maxEffortLevel"], "max");

        let (plan, subs) = fixture("direct", &["none"], &[]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        let value: Value =
            serde_json::from_str(&render_claude_code_settings(&ctx, json!({}))).unwrap();
        assert!(value.get("modelSettings").is_none());
    }
}
