use crate::agents::config_io::*;
use crate::agents::{
    application_exists, command_exists, Agent, AgentDescriptor, HarnessThinkingTier, PlanCtx,
    ThinkingForwardMode, ThinkingProjection,
};
use crate::model::WireProtocol;
use crate::paths::{backups_dir, expand_home};
use serde_json::{json, Value};
use std::path::Path;

pub struct AntigravityAgent;

pub(crate) fn reset_antigravity_in(
    config_dir: &Path,
    backup_root: &Path,
) -> Result<String, String> {
    let cfg = config_dir.join("config.json");
    if cfg.is_file() {
        atomic_replace(&cfg, "{}\n")?;
    }
    let mcp = config_dir.join("mcp_config.json");
    if mcp.is_file() {
        atomic_replace(&mcp, "{\n  \"mcpServers\": {}\n}\n")?;
    }
    clear_agent_backups_in(backup_root, &["antigravity", "antigravity_prompt"]);
    Ok("已重置 Antigravity 为官方默认配置".into())
}

impl Agent for AntigravityAgent {
    fn id(&self) -> &str {
        "antigravity"
    }

    fn icon_file(&self) -> &str {
        "antigravity.svg"
    }

    fn is_installed(&self) -> bool {
        command_exists("agy")
            || command_exists("antigravity")
            || application_exists(&["Antigravity"])
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: "antigravity".into(),
            display_name: "Antigravity".into(),
            icon_glyph: "▲".into(),
            supports_multi_provider: true,
            primary_config_path: "~/.gemini/config/config.json".into(),
            skills_dir: "~/.gemini/config/skills".into(),
        }
    }

    fn default_ingress_protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiChat
    }

    fn supports_auxiliary_model_lock(&self) -> bool {
        true
    }

    // ---- Thinking tiers ----

    fn thinking_tiers(&self) -> Vec<HarnessThinkingTier> {
        crate::agents::canonical_thinking_tiers()
    }

    fn thinking_forward_mode(&self) -> ThinkingForwardMode {
        ThinkingForwardMode::CanonicalPassthrough
    }

    fn thinking_projection(&self) -> ThinkingProjection {
        ThinkingProjection::GatewayOnly
    }

    fn intercept_background_probes(&self, plan: Option<&crate::model::AgentConfigPlan>) -> bool {
        plan.is_some_and(|p| p.lock_auxiliary_model)
    }

    fn preview_config(&self, ctx: &PlanCtx<'_>) -> String {
        let plan = ctx.plan;
        let real = expand_home("~/.gemini/config/config.json");
        let mut root = read_jsonc(&real);
        if !root.is_object() {
            root = json!({});
        }
        let def_sub = ctx.find_sub(&plan.default_binding.sub_id);
        let ordered = ctx.ordered();
        let exposed_map = ctx.exposed_model_map();
        let is_proxy = plan.route_mode == "proxy";
        let mut model_list = vec![];
        for b in &ordered {
            let spec = ctx.find_spec(&b.sub_id, &b.model_id);
            let max_tokens = spec
                .filter(|s| s.context_limit_k > 0)
                .map(|s| i64::from(s.context_limit_k).saturating_mul(1000))
                .unwrap_or(200_000);
            let max_out = spec
                .filter(|s| s.max_output_tokens_k > 0)
                .map(|s| i64::from(s.max_output_tokens_k).saturating_mul(1000))
                .unwrap_or(64_000);
            let supports_img = spec
                .map(|s| {
                    s.input_modalities
                        .iter()
                        .any(|m| canonical_input_modality(m) == Some("image"))
                })
                .unwrap_or(false);
            let info = exposed_map.get(&(b.sub_id.clone(), b.model_id.clone()));
            let exposed_id = if is_proxy {
                info.map(|v| v.exposed_id.as_str())
                    .unwrap_or(b.model_id.as_str())
            } else {
                b.model_id.as_str()
            };
            let display = info
                .map(|v| v.display_name.as_str())
                .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
            let mut model = json!({
                "modelId": exposed_id,
                "displayName": display,
                "maxTokens": max_tokens,
                "maxOutputTokens": max_out,
                "supportsImages": supports_img
            });
            // 自定义网关模型没有档位选择器；只声明是否支持思考，不虚构等级或预算字段。
            if spec.is_some_and(|spec| {
                normalize_reasoning_levels(&spec.reasoning_levels)
                    .iter()
                    .any(|level| level != "none")
            }) {
                model["supportsThinking"] = json!(true);
            }
            model_list.push(model);
        }
        let default_model_id = if !plan.default_binding.model_id.is_empty() {
            if is_proxy {
                exposed_map
                    .get(&(
                        plan.default_binding.sub_id.clone(),
                        plan.default_binding.model_id.clone(),
                    ))
                    .map(|v| v.exposed_id.clone())
                    .unwrap_or_else(|| plan.default_binding.model_id.clone())
            } else {
                plan.default_binding.model_id.clone()
            }
        } else {
            ordered
                .first()
                .map(|b| {
                    if is_proxy {
                        exposed_map
                            .get(&(b.sub_id.clone(), b.model_id.clone()))
                            .map(|v| v.exposed_id.clone())
                            .unwrap_or_else(|| b.model_id.clone())
                    } else {
                        b.model_id.clone()
                    }
                })
                .unwrap_or_default()
        };
        let mut models_obj = json!({ "list": model_list });
        if !default_model_id.is_empty() {
            models_obj["defaultModelId"] = json!(default_model_id);
        }
        let gw_url = if is_proxy {
            format!(
                "http://127.0.0.1:{}/route/antigravity/v1",
                plan.gateway_port
            )
        } else {
            match def_sub {
                Some(s) => {
                    let ep = crate::agents::endpoint_for_sub(s, WireProtocol::OpenAiChat);
                    if ep.is_empty() {
                        "https://api.openai.com/v1".into()
                    } else {
                        ep
                    }
                }
                None => "https://api.openai.com/v1".into(),
            }
        };
        let gw_key = if is_proxy {
            crate::gateway_auth::agent_gateway_token()
        } else {
            def_sub.map(|s| s.api_key.clone()).unwrap_or_default()
        };
        root["gateway"] = json!({
            "enabled": true,
            "url": gw_url,
            "apiKey": gw_key,
            "wireProtocol": "openai"
        });
        // Antigravity 的模型发现只读取顶层 `models.list`（Tier 1 Inline），
        // `gateway.models` 仅供网关路由自身使用，两处同步写入。
        root["models"] = models_obj;
        json_pretty(&root)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let path = "~/.gemini/config/config.json";
        let real = expand_home(path);
        let _ = read_jsonc_strict(&real)?;
        atomic_write_private("antigravity", path, &self.preview_config(ctx))?;
        Ok(format!("已写入 {}", path))
    }

    fn restore(&self) -> Result<(), String> {
        restore_backup_if_exists("antigravity_prompt", "~/.gemini/GEMINI.md")?;
        let real = expand_home("~/.gemini/config/config.json");
        if backup_file_path("antigravity", &real).exists() {
            restore_backup("antigravity", "~/.gemini/config/config.json")
        } else if real.exists() {
            let mut root = read_jsonc_strict(&real)?;
            if let Some(obj) = root.as_object_mut() {
                obj.remove("gateway");
                obj.remove("models");
            }
            write_atomic(&real, json_pretty(&root).as_bytes())
                .map_err(|e| format!("还原 Antigravity 配置失败：{}", e))
        } else {
            Ok(())
        }
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        // Antigravity keeps its MCP servers in the shared global config, which its
        // own settings UI also edits, so preserve entries this app does not own.
        merge_json_mcp_and_write_preserving(
            "antigravity",
            "~/.gemini/config/mcp_config.json",
            "mcpServers",
            servers,
            JsonMcpFormat::Standard,
            None,
        )
    }

    fn scan_mcp(&self) -> Vec<Value> {
        read_json_mcp("~/.gemini/config/mcp_config.json", "mcpServers")
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        reset_antigravity_in(&expand_home("~/.gemini/config"), &backups_dir())
    }

    fn local_usage_source(&self) -> Option<Box<dyn crate::usage_import::UsageSource>> {
        Some(Box::new(
            crate::usage_import::antigravity::AntigravityUsageSource::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentBinding, AgentConfigPlan, ModelSpec, SubscriptionAccount};
    use crate::tests::TempHomeGuard;

    #[test]
    fn antigravity_marks_reasoning_models_without_inventing_level_fields() {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-antigravity-projection-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempHomeGuard::set(&dir);
        let bindings: Vec<AgentBinding> = ["reasoning", "off-only", "unknown"]
            .into_iter()
            .map(|model_id| AgentBinding {
                sub_id: "sub".into(),
                model_id: model_id.into(),
            })
            .collect();
        let plan = AgentConfigPlan {
            agent_id: "antigravity".into(),
            enabled: true,
            route_mode: "proxy".into(),
            gateway_port: 18080,
            default_binding: bindings[0].clone(),
            bindings,
            lock_auxiliary_model: false,
            env: Default::default(),
            thinking_auto_map: true,
            thinking_level_mappings: Default::default(),
        };
        let sub = SubscriptionAccount {
            id: "sub".into(),
            provider_id: "custom".into(),
            name: "Sub".into(),
            endpoint: "https://example.com/v1".into(),
            api_key: "sk-test".into(),
            models: vec![
                ModelSpec::new("reasoning", 128, 8, &["text"], &["none", "low", "high"]),
                ModelSpec::new("off-only", 128, 8, &["text"], &["none"]),
                ModelSpec::new("unknown", 128, 8, &["text"], &[]),
            ],
            ..Default::default()
        };
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: std::slice::from_ref(&sub),
        };
        let value: Value = serde_json::from_str(&AntigravityAgent.preview_config(&ctx)).unwrap();
        let models = value["models"]["list"].as_array().unwrap();
        assert_eq!(models[0]["supportsThinking"], json!(true));
        assert!(models[1].get("supportsThinking").is_none());
        assert!(models[2].get("supportsThinking").is_none());
        for model in models {
            for field in [
                "reasoningEfforts",
                "supportedEfforts",
                "thinkingBudget",
                "maxEffort",
            ] {
                assert!(model.get(field).is_none(), "unsupported field: {field}");
            }
        }
        assert_eq!(
            AntigravityAgent.thinking_projection(),
            ThinkingProjection::GatewayOnly
        );
    }
}
