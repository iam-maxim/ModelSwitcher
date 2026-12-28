use crate::agents::config_io::*;
use crate::agents::{
    command_exists, projection_plan_for_binding, Agent, AgentDescriptor, PlanCtx, ProjectionPlan,
    ThinkingForwardMode, ThinkingProjection,
};
use crate::model::{AgentBinding, ModelSpec, SubscriptionAccount, WireProtocol};
use crate::paths::{backups_dir, expand_home};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use yaml_edit::{Document, Mapping, Sequence};

pub struct OmpAgent;

fn filter_omp_modalities(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = normalize_input_modalities(raw)
        .into_iter()
        .filter(|m| m == "text" || m == "image" || m == "audio")
        .collect();
    if out.is_empty() {
        out.push("text".to_string());
    }
    out
}

fn omp_model_value(
    model_id: &str,
    label: &str,
    spec: Option<&ModelSpec>,
    per_model_api: &str,
    effective_proto: WireProtocol,
    projection: ProjectionPlan,
    proxy: bool,
) -> Mapping {
    let model = Mapping::new();
    model.set("id", model_id);
    model.set("name", label);
    if !per_model_api.is_empty() {
        model.set("api", per_model_api);
    }
    if let Some(spec) = spec {
        model.set("contextWindow", i64::from(spec.context_limit_k) * 1000);
        model.set("maxTokens", i64::from(spec.max_output_tokens_k) * 1000);
        let modalities = filter_omp_modalities(&spec.input_modalities);
        let input_seq = Sequence::new();
        for m in &modalities {
            input_seq.push(m.as_str());
        }
        model.set("input", input_seq);
        let levels = normalize_reasoning_levels(&spec.reasoning_levels);
        let has_none = levels.iter().any(|l| l.as_str() == "none");
        match projection {
            ProjectionPlan::Map(entries) => {
                let efforts_seq = Sequence::new();
                for entry in &entries {
                    if entry.tier_id != "off" {
                        efforts_seq.push(entry.tier_id.as_str());
                    }
                }
                let thinking = Mapping::new();
                thinking.set("mode", "effort");
                thinking.set("efforts", efforts_seq);
                if !proxy {
                    let effort_map = Mapping::new();
                    for entry in &entries {
                        if entry.tier_id != "off" {
                            effort_map.set(entry.tier_id.as_str(), entry.option_id.as_str());
                        }
                    }
                    if !effort_map.is_empty() {
                        thinking.set("effortMap", effort_map);
                    }
                }
                model.set("reasoning", true);
                model.set("thinking", thinking);
                if effective_proto == WireProtocol::OpenAiChat {
                    let compat = Mapping::new();
                    compat.set("supportsReasoningEffort", true);
                    compat.set("thinkingFormat", "openai");
                    if entries
                        .iter()
                        .any(|entry| entry.tier_id == "off" && entry.option_id == "none")
                    {
                        compat.set("reasoningDisableMode", "none-effort");
                    }
                    model.set("compat", compat);
                }
            }
            ProjectionPlan::OffOnly => model.set("reasoning", false),
            ProjectionPlan::NativeFallback | ProjectionPlan::Invalid(_) => {
                let efforts_seq = Sequence::new();
                for level in &levels {
                    if level.as_str() != "none" {
                        efforts_seq.push(level.as_str());
                    }
                }
                model.set("reasoning", !levels.is_empty());
                if !efforts_seq.is_empty() {
                    let thinking = Mapping::new();
                    thinking.set("mode", "effort");
                    thinking.set("efforts", efforts_seq);
                    model.set("thinking", thinking);
                    if effective_proto == WireProtocol::OpenAiChat {
                        let compat = Mapping::new();
                        compat.set("supportsReasoningEffort", true);
                        compat.set("thinkingFormat", "openai");
                        if has_none {
                            compat.set("reasoningDisableMode", "none-effort");
                        }
                        model.set("compat", compat);
                    }
                }
            }
        }
    }
    model
}

fn projection_for_binding(ctx: &PlanCtx<'_>, binding_key: &str) -> ProjectionPlan {
    projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &crate::agents::canonical_thinking_tiers(),
        binding_key,
        ThinkingProjection::TierValueMap,
    )
    .unwrap_or_else(|error| {
        eprintln!("[ModelSwitcher] omp 思考档位投影无效，回退原生档位（{binding_key}）：{error}");
        ProjectionPlan::NativeFallback
    })
}

fn omp_provider_value(api: &str, base_url: &str, api_key: &str, models: Vec<Mapping>) -> Mapping {
    let provider = Mapping::new();
    provider.set("api", api);
    provider.set("baseUrl", base_url);
    provider.set("apiKey", api_key);
    let seq = Sequence::new();
    for m in models {
        seq.push(m);
    }
    provider.set("models", seq);
    provider
}

fn parse_providers(text: &str) -> Option<Mapping> {
    let doc: Document = text.parse().ok()?;
    doc.get_mapping("providers")
}

fn remove_managed_providers(providers: &Mapping, managed_keys: &HashSet<String>) {
    for key in managed_keys {
        providers.remove(key.as_str());
    }
}

fn providers_mapping_from_text(text: &str, managed_keys: &HashSet<String>) -> Mapping {
    if let Some(providers) = parse_providers(text) {
        remove_managed_providers(&providers, managed_keys);
        // `providers: {}` parses as a flow mapping in `yaml_edit`; inserting block
        // entries into it produces broken YAML, so rebuild as a fresh block mapping.
        if providers.is_empty() {
            return Mapping::new();
        }
        return providers;
    }
    // 旧版本按 2 空格缩进追加托管项，而 omp 自己写 3 空格；同级缩进不一致会让整份文件
    // 解析失败，此时只抽取外来 provider 片段重新解析，避免丢失用户手工添加的配置。
    let foreign = preserve_foreign_omp_providers(text, managed_keys);
    if foreign.is_empty() {
        return Mapping::new();
    }
    let fragment = format!("providers:\n{}\n", foreign.join("\n"));
    let providers = parse_providers(&fragment).unwrap_or_default();
    remove_managed_providers(&providers, managed_keys);
    providers
}

fn preserve_foreign_omp_providers(
    existing_text: &str,
    managed_keys: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut kept = vec![];
    let mut in_providers = false;
    let mut skip_current = false;
    for ln in existing_text.split('\n') {
        let trimmed = ln.trim();
        let indent = ln.len() - ln.trim_start().len();
        if indent == 0 && !trimmed.is_empty() && !trimmed.starts_with('#') {
            in_providers = trimmed == "providers:";
            skip_current = false;
            continue;
        }
        if !in_providers {
            continue;
        }
        if indent == 2 && trimmed.ends_with(':') && !trimmed.starts_with('-') {
            let key = trimmed.trim_end_matches(':').trim().trim_matches('"');
            skip_current = managed_keys.contains(key);
        }
        if !skip_current && (!kept.is_empty() || !trimmed.is_empty()) {
            kept.push(ln.to_string());
        }
    }
    while kept.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        kept.pop();
    }
    kept
}

pub(crate) fn reset_omp_in(agent_dir: &Path, backup_root: &Path) -> Result<String, String> {
    let models_yml = agent_dir.join("models.yml");
    let models_yaml = agent_dir.join("models.yaml");
    let models_json = agent_dir.join("models.json");
    let had_alt = models_yaml.is_file() || models_json.is_file();
    remove_file_if_exists(&models_yaml)?;
    remove_file_if_exists(&models_json)?;
    if models_yml.is_file() || had_alt {
        atomic_replace(&models_yml, "providers: {}\n")?;
    }
    let mcp_json = agent_dir.join("mcp.json");
    if mcp_json.is_file() {
        atomic_replace(&mcp_json, "{\n  \"mcpServers\": {}\n}\n")?;
    }
    clear_agent_backups_in(backup_root, &["omp", "omp_prompt"]);
    Ok("已重置 omp 为官方默认配置".into())
}

impl Agent for OmpAgent {
    fn id(&self) -> &str {
        "omp"
    }

    fn is_installed(&self) -> bool {
        command_exists("omp")
    }

    fn icon_file(&self) -> &str {
        "omp.svg"
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: "omp".into(),
            display_name: "omp".into(),
            icon_glyph: "π".into(),
            supports_multi_provider: true,
            primary_config_path: "~/.omp/agent/models.yml".into(),
            skills_dir: "~/.omp/agent/skills".into(),
        }
    }

    // ---- Thinking tiers ----

    fn thinking_tiers(&self) -> Vec<crate::agents::HarnessThinkingTier> {
        crate::agents::canonical_thinking_tiers()
    }

    fn thinking_forward_mode(&self) -> ThinkingForwardMode {
        ThinkingForwardMode::CanonicalPassthrough
    }

    fn thinking_projection(&self) -> ThinkingProjection {
        ThinkingProjection::TierValueMap
    }

    fn default_ingress_protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiChat
    }

    fn preview_config(&self, ctx: &PlanCtx<'_>) -> String {
        let plan = ctx.plan;
        let ordered = ctx.ordered();
        let resolve_proto = |sub: Option<&SubscriptionAccount>| -> WireProtocol {
            match sub {
                None => WireProtocol::OpenAiChat,
                Some(s) => {
                    if let Some(prov) = crate::providers::registry().get(&s.provider_id) {
                        prov.resolve_upstream_protocol(s, WireProtocol::OpenAiChat, "")
                    } else if !s.protocol.contains('/') {
                        WireProtocol::from_label(&s.protocol).unwrap_or(WireProtocol::OpenAiChat)
                    } else {
                        WireProtocol::OpenAiChat
                    }
                }
            }
        };
        let mut managed_keys: HashSet<String> = HashSet::new();
        managed_keys.insert("modelswitcher".into());
        for b in &ordered {
            managed_keys.insert(b.sub_id.clone());
        }
        for key in read_managed_provider_keys("omp") {
            managed_keys.insert(key);
        }
        let existing_path = expand_home("~/.omp/agent/models.yml");
        let providers = if existing_path.exists() {
            fs::read_to_string(&existing_path)
                .map(|t| providers_mapping_from_text(&t, &managed_keys))
                .unwrap_or_default()
        } else {
            Mapping::new()
        };

        let exposed_map = ctx.exposed_model_map();
        if plan.route_mode == "proxy" {
            let mut seen = HashSet::new();
            let mut models = Vec::new();
            for b in &ordered {
                let info = exposed_map.get(&(b.sub_id.clone(), b.model_id.clone()));
                let exposed_id = info
                    .map(|v| v.exposed_id.as_str())
                    .unwrap_or(b.model_id.as_str());
                if !seen.insert(exposed_id.to_string()) {
                    continue;
                }
                let sub = ctx.find_sub(&b.sub_id);
                let spec = ctx.find_spec(&b.sub_id, &b.model_id);
                let label = info
                    .map(|v| v.display_name.as_str())
                    .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
                let effective_proto = if resolve_proto(sub) == WireProtocol::OpenAiResponses {
                    WireProtocol::OpenAiResponses
                } else {
                    WireProtocol::OpenAiChat
                };
                let api = if effective_proto == WireProtocol::OpenAiResponses {
                    "openai-responses"
                } else {
                    ""
                };
                let projection =
                    projection_for_binding(ctx, &format!("{}::{}", b.sub_id, b.model_id));
                models.push(omp_model_value(
                    exposed_id,
                    label,
                    spec,
                    api,
                    effective_proto,
                    projection,
                    true,
                ));
            }
            providers.set(
                "modelswitcher",
                omp_provider_value(
                    "openai-completions",
                    &format!("http://127.0.0.1:{}/route/omp/v1", plan.gateway_port),
                    &crate::gateway_auth::agent_gateway_token(),
                    models,
                ),
            );
        } else {
            let mut order: Vec<String> = vec![];
            let mut grouped: HashMap<String, Vec<AgentBinding>> = HashMap::new();
            for b in &ordered {
                if !grouped.contains_key(&b.sub_id) {
                    order.push(b.sub_id.clone());
                }
                grouped.entry(b.sub_id.clone()).or_default().push(b.clone());
            }
            for sid in order {
                let sub = match ctx.find_sub(&sid) {
                    Some(s) => s,
                    None => continue,
                };
                let sub_proto = resolve_proto(Some(sub));
                let models = grouped
                    .get(&sid)
                    .map(|bindings| {
                        bindings
                            .iter()
                            .map(|b| {
                                let spec = ctx.find_spec(&sid, &b.model_id);
                                let display_name = exposed_map
                                    .get(&(sid.clone(), b.model_id.clone()))
                                    .map(|v| v.display_name.as_str())
                                    .unwrap_or_else(|| ctx.model_display_name(&sid, &b.model_id));
                                let projection = projection_for_binding(
                                    ctx,
                                    &format!("{}::{}", b.sub_id, b.model_id),
                                );
                                omp_model_value(
                                    &b.model_id,
                                    display_name,
                                    spec,
                                    "",
                                    sub_proto,
                                    projection,
                                    false,
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let api_key = if sub.api_key.is_empty() {
                    "sk-••••"
                } else {
                    &sub.api_key
                };
                providers.set(
                    sub.id.as_str(),
                    omp_provider_value(
                        sub_proto.config_key(),
                        &crate::agents::endpoint_for_sub(sub, sub_proto),
                        api_key,
                        models,
                    ),
                );
            }
        }

        let doc = Document::new_mapping();
        doc.set("providers", providers);
        let mut output = doc.to_string();
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let plan = ctx.plan;
        let existing_path = expand_home("~/.omp/agent/models.yml");
        if existing_path.exists() {
            fs::read_to_string(&existing_path)
                .map_err(|e| format!("无法读取 omp 配置 {}：{}", existing_path.display(), e))?;
        }
        let mut keys = vec!["modelswitcher".to_string()];
        for b in ctx.ordered() {
            if !b.sub_id.is_empty() {
                keys.push(b.sub_id.clone());
            }
        }
        atomic_write_private(
            &plan.agent_id,
            "~/.omp/agent/models.yml",
            &self.preview_config(ctx),
        )?;
        record_managed_provider_keys(&plan.agent_id, &keys);
        Ok(format!(
            "已写入 {}",
            expand_home("~/.omp/agent/models.yml").display()
        ))
    }

    fn restore(&self) -> Result<(), String> {
        restore_backup_if_exists("omp_prompt", "~/.omp/agent/SYSTEM.md")?;
        let real = expand_home("~/.omp/agent/models.yml");
        if backup_file_path("omp", &real).exists() {
            let res = restore_backup("omp", "~/.omp/agent/models.yml");
            if res.is_ok() {
                clear_managed_provider_keys("omp");
            }
            return res;
        }
        if real.exists() {
            let mut managed_keys: HashSet<String> =
                read_managed_provider_keys("omp").into_iter().collect();
            managed_keys.insert("modelswitcher".to_string());
            let text = fs::read_to_string(&real)
                .map_err(|e| format!("读取 omp 配置失败：{} ({})", real.display(), e))?;
            let providers = providers_mapping_from_text(&text, &managed_keys);
            let out = if providers.is_empty() {
                "providers: {}\n".to_string()
            } else {
                let doc = Document::new();
                doc.set("providers", providers);
                let mut s = doc.to_string();
                if !s.ends_with('\n') {
                    s.push('\n');
                }
                s
            };
            atomic_replace(&real, &out)?;
            clear_managed_provider_keys("omp");
        }
        Ok(())
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        // Preserving merge: the omp app's own UI may add entries to this file.
        merge_json_mcp_and_write_preserving(
            "omp",
            "~/.omp/agent/mcp.json",
            "mcpServers",
            servers,
            JsonMcpFormat::Standard,
            None,
        )
    }

    fn scan_mcp(&self) -> Vec<Value> {
        read_json_mcp("~/.omp/agent/mcp.json", "mcpServers")
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        reset_omp_in(&expand_home("~/.omp/agent"), &backups_dir())
    }

    fn local_usage_source(&self) -> Option<Box<dyn crate::usage_import::UsageSource>> {
        Some(Box::new(crate::usage_import::omp::OmpUsageSource::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::thinking::ProjectedTier;
    use crate::model::AgentConfigPlan;

    fn partial_projection() -> ProjectionPlan {
        ProjectionPlan::Map(vec![
            ProjectedTier {
                tier_id: "off".into(),
                option_id: "none".into(),
            },
            ProjectedTier {
                tier_id: "low".into(),
                option_id: "max".into(),
            },
            ProjectedTier {
                tier_id: "high".into(),
                option_id: "minimal".into(),
            },
            ProjectedTier {
                tier_id: "xhigh".into(),
                option_id: "none".into(),
            },
        ])
    }

    fn full_spec() -> ModelSpec {
        ModelSpec::new(
            "demo",
            128,
            16,
            &["text"],
            &["none", "minimal", "low", "medium", "high", "xhigh", "max"],
        )
    }

    fn efforts(model: &Mapping) -> Vec<String> {
        model
            .get_mapping("thinking")
            .unwrap()
            .get_sequence("efforts")
            .unwrap()
            .values()
            .map(|value| value.as_scalar().unwrap().as_string().to_string())
            .collect()
    }

    #[test]
    fn omp_direct_projects_only_connected_tiers_and_mapped_options() {
        assert_eq!(
            OmpAgent.thinking_projection(),
            ThinkingProjection::TierValueMap
        );
        let model = omp_model_value(
            "demo",
            "Demo",
            Some(&full_spec()),
            "",
            WireProtocol::OpenAiChat,
            partial_projection(),
            false,
        );
        assert_eq!(efforts(&model), vec!["low", "high", "xhigh"]);
        let effort_map = model
            .get_mapping("thinking")
            .unwrap()
            .get_mapping("effortMap")
            .unwrap();
        assert_eq!(
            effort_map
                .get("low")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "max"
        );
        assert_eq!(
            effort_map
                .get("high")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "minimal"
        );
        assert_eq!(
            effort_map
                .get("xhigh")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "none"
        );
        assert!(!effort_map.contains_key("off"));
        assert!(!effort_map.contains_key("medium"));
        let compat = model.get_mapping("compat").unwrap();
        assert_eq!(
            compat
                .get("reasoningDisableMode")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "none-effort"
        );
    }

    #[test]
    fn omp_proxy_projects_tier_identity_without_effort_map() {
        let model = omp_model_value(
            "demo",
            "Demo",
            Some(&full_spec()),
            "",
            WireProtocol::OpenAiChat,
            partial_projection(),
            true,
        );
        assert_eq!(efforts(&model), vec!["low", "high", "xhigh"]);
        assert!(model
            .get_mapping("thinking")
            .unwrap()
            .get("effortMap")
            .is_none());
    }

    #[test]
    fn omp_off_only_disables_reasoning_without_requires_effort_clamping() {
        let model = omp_model_value(
            "demo",
            "Demo",
            Some(&full_spec()),
            "",
            WireProtocol::OpenAiChat,
            ProjectionPlan::OffOnly,
            false,
        );
        assert_eq!(model.get("reasoning").unwrap().to_bool(), Some(false));
        // No thinking.requiresEffort: omp would otherwise clamp Off to the lowest effort.
        assert!(model.get("thinking").is_none());
        assert!(model.get("compat").is_none());
    }

    #[test]
    fn omp_native_fallback_keeps_native_efforts() {
        let spec = ModelSpec::new("demo", 128, 16, &["text"], &["none", "low", "high"]);
        let model = omp_model_value(
            "demo",
            "Demo",
            Some(&spec),
            "",
            WireProtocol::OpenAiChat,
            ProjectionPlan::NativeFallback,
            false,
        );
        assert_eq!(efforts(&model), vec!["low", "high"]);
        assert!(model
            .get_mapping("thinking")
            .unwrap()
            .get("effortMap")
            .is_none());
        assert_eq!(
            model
                .get_mapping("compat")
                .unwrap()
                .get("reasoningDisableMode")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "none-effort"
        );
    }

    #[test]
    fn omp_invalid_projection_logs_and_falls_back_to_native() {
        let mut plan: AgentConfigPlan = serde_json::from_str(r#"{"agentId":"omp"}"#).unwrap();
        plan.thinking_auto_map = false;
        plan.thinking_level_mappings.insert(
            "sub::model".into(),
            std::collections::BTreeMap::from([("off".into(), "high".into())]),
        );
        let sub = SubscriptionAccount {
            id: "sub".into(),
            models: vec![ModelSpec::new(
                "model",
                128,
                16,
                &["text"],
                &["none", "high"],
            )],
            ..Default::default()
        };
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: std::slice::from_ref(&sub),
        };
        assert_eq!(
            projection_for_binding(&ctx, "sub::model"),
            ProjectionPlan::NativeFallback
        );
    }

    #[test]
    fn providers_mapping_salvages_foreign_entries_from_mixed_indentation() {
        let broken = concat!(
            "providers:\n",
            "   fundai:\n",
            "      baseUrl: https://newapi.fundeai.cn/v1\n",
            "  modelswitcher:\n",
            "    api: openai-completions\n",
            "    baseUrl: \"http://127.0.0.1:18080/route/omp/v1\"\n",
        );
        let mut managed = HashSet::new();
        managed.insert("modelswitcher".to_string());

        let providers = providers_mapping_from_text(broken, &managed);
        assert!(providers.contains_key("fundai"));
        assert!(!providers.contains_key("modelswitcher"));
    }

    #[test]
    fn providers_mapping_keeps_foreign_and_drops_managed_on_valid_yaml() {
        let existing = concat!(
            "providers:\n",
            "  fundai:\n",
            "    baseUrl: https://newapi.fundeai.cn/v1\n",
            "  modelswitcher:\n",
            "    api: openai-completions\n",
        );
        let mut managed = HashSet::new();
        managed.insert("modelswitcher".to_string());

        let providers = providers_mapping_from_text(existing, &managed);
        assert!(providers.contains_key("fundai"));
        assert!(!providers.contains_key("modelswitcher"));
    }

    #[test]
    fn providers_mapping_replaces_flow_empty_with_block_mapping() {
        let managed = HashSet::from(["modelswitcher".to_string()]);
        let providers = providers_mapping_from_text("providers: {}\n", &managed);
        providers.set(
            "modelswitcher",
            omp_provider_value(
                "openai-completions",
                "http://127.0.0.1:18080/route/omp/v1",
                "local-gateway-token",
                vec![omp_model_value(
                    "demo-model",
                    "Demo",
                    None,
                    "",
                    WireProtocol::OpenAiChat,
                    ProjectionPlan::NativeFallback,
                    false,
                )],
            ),
        );

        let doc = Document::new_mapping();
        doc.set("providers", providers);
        let output = format!("{}\n", doc.to_string().trim_end());
        assert!(
            !output.contains('{') && !output.contains('}'),
            "expected block YAML without flow braces, got:\n{output}"
        );

        let reparsed: Document = output.parse().expect("generated YAML must re-parse");
        let reparsed_providers = reparsed.get_mapping("providers").unwrap();
        assert!(reparsed_providers.contains_key("modelswitcher"));
    }

    #[test]
    fn omp_model_sets_openai_thinking_format_for_chat_only() {
        let spec = ModelSpec::new(
            "Qwen-Next",
            512,
            128,
            &["text", "image"],
            &["none", "low", "high", "xhigh"],
        );
        let chat_model = omp_model_value(
            "Qwen-Next",
            "Qwen-Next (Funde)",
            Some(&spec),
            "",
            WireProtocol::OpenAiChat,
            ProjectionPlan::NativeFallback,
            false,
        );
        let compat = chat_model
            .get_mapping("compat")
            .expect("chat model needs compat");
        assert_eq!(
            compat.get("supportsReasoningEffort").unwrap().to_bool(),
            Some(true)
        );
        assert_eq!(
            compat
                .get("thinkingFormat")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "openai"
        );
        assert_eq!(
            compat
                .get("reasoningDisableMode")
                .unwrap()
                .as_scalar()
                .unwrap()
                .as_string(),
            "none-effort"
        );

        let resp_model = omp_model_value(
            "gpt-5",
            "GPT-5",
            Some(&spec),
            "openai-responses",
            WireProtocol::OpenAiResponses,
            ProjectionPlan::NativeFallback,
            false,
        );
        assert!(resp_model.get("compat").is_none());
    }
}
