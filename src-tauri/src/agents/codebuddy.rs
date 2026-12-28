//! WorkBuddy（原 CodeBuddy）CLI：`~/.codebuddy/models.json` 只声明 OpenAI 接口。
//! 腾讯更名后命令与配置目录仍为 `codebuddy` / `~/.codebuddy`，因此 id 与路径不迁移。
//!
//! 直写遇到 Anthropic 订阅时拒绝写入。proxy 把 Anthropic 绑定折到网关的 Chat URL，
//! 由网关按入站路径做协议转换。每条模型自带自己的 `url` 和 `apiKey`。

use crate::agents::config_io::*;
use crate::agents::{
    command_exists, endpoint_for_sub, projection_plan_for_binding, protocol_for_sub,
    sanitize_ascii_slug, Agent, AgentDescriptor, PlanCtx, ProjectionPlan, ThinkingProjection,
};
use crate::model::{AgentBinding, WireProtocol};
use crate::paths::{backups_dir, expand_home};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::Path;

pub struct CodeBuddyAgent;

const MODELS: &str = "~/.codebuddy/models.json";
const SETTINGS: &str = "~/.codebuddy/settings.json";
const MCP: &str = "~/.codebuddy/mcp.json";
const VENDOR: &str = "ModelSwitcher";
const ANTHROPIC_DIRECT_ERR: &str =
    "WorkBuddy 不接受 Anthropic 协议，请改用本地路由或 OpenAI 兼容订阅";

struct ModelRow {
    id: String,
    body: Value,
}

fn active_bindings(ctx: &PlanCtx<'_>) -> Vec<AgentBinding> {
    ctx.ordered()
        .into_iter()
        .filter(|b| !b.sub_id.trim().is_empty() && !b.model_id.trim().is_empty())
        .collect()
}

fn choose_default<'a>(ctx: &'a PlanCtx<'a>, ordered: &'a [AgentBinding]) -> &'a AgentBinding {
    ordered
        .iter()
        .find(|b| {
            b.sub_id == ctx.plan.default_binding.sub_id
                && b.model_id == ctx.plan.default_binding.model_id
        })
        .unwrap_or(&ordered[0])
}

fn chat_url(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

fn responses_url(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/chat/completions")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

fn token_count(k: i32) -> Option<i64> {
    if k <= 0 {
        None
    } else {
        Some(i64::from(k) * 1000)
    }
}

fn read_models(path: &Path) -> Result<Value, String> {
    if !path.exists() {
        return Ok(json!({"models": []}));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("无法读取 {}：{e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(json!({"models": []}));
    }
    serde_json::from_str(&text).map_err(|e| {
        format!(
            "配置文件 {} 不是合法 JSON：{e}（已中止写入）",
            path.display()
        )
    })
}

fn prepare(ctx: &PlanCtx<'_>) -> Result<(Vec<ModelRow>, String), String> {
    let ordered = active_bindings(ctx);
    if ordered.is_empty() {
        return Err("没有可写入 WorkBuddy 的模型绑定".into());
    }
    let proxy = ctx.plan.route_mode == "proxy";
    for binding in &ordered {
        let sub = ctx
            .find_sub(&binding.sub_id)
            .ok_or_else(|| format!("找不到订阅 {}", binding.sub_id))?;
        let proto = protocol_for_sub(Some(sub));
        if !proxy && proto == WireProtocol::Anthropic {
            return Err(ANTHROPIC_DIRECT_ERR.into());
        }
    }

    let exposed = ctx.exposed_model_map();
    let default_binding = choose_default(ctx, &ordered);
    let mut used = HashSet::new();
    let mut rows = Vec::new();
    let mut default_id = String::new();
    for binding in &ordered {
        let sub = ctx
            .find_sub(&binding.sub_id)
            .ok_or_else(|| format!("找不到订阅 {}", binding.sub_id))?;
        let proto = protocol_for_sub(Some(sub));
        let (mut id, display) = exposed
            .get(&(binding.sub_id.clone(), binding.model_id.clone()))
            .map(|info| (info.exposed_id.clone(), info.display_name.clone()))
            .unwrap_or_else(|| {
                (
                    binding.model_id.clone(),
                    ctx.model_display_name(&binding.sub_id, &binding.model_id)
                        .to_string(),
                )
            });
        if proto == WireProtocol::OpenAiResponses && used.contains(&id) {
            id = format!("{id}-responses");
        }
        if used.contains(&id) {
            let slug = sanitize_ascii_slug(&binding.sub_id).unwrap_or_else(|| "sub".into());
            let base_id = format!("{id}-{slug}");
            let mut candidate = base_id.clone();
            let mut n = 2u32;
            while used.contains(&candidate) {
                candidate = format!("{base_id}-{n}");
                n += 1;
            }
            id = candidate;
        }
        used.insert(id.clone());

        let (url, api_key, write_responses) = if proxy {
            let url = if proto == WireProtocol::OpenAiResponses {
                format!(
                    "http://127.0.0.1:{}/route/codebuddy/v1",
                    ctx.plan.gateway_port
                )
            } else {
                format!(
                    "http://127.0.0.1:{}/route/codebuddy/v1/chat/completions",
                    ctx.plan.gateway_port
                )
            };
            (
                url,
                crate::gateway_auth::agent_gateway_token(),
                proto == WireProtocol::OpenAiResponses,
            )
        } else if proto == WireProtocol::OpenAiResponses {
            (
                responses_url(&endpoint_for_sub(sub, proto)),
                sub.api_key.clone(),
                true,
            )
        } else {
            (
                chat_url(&endpoint_for_sub(sub, WireProtocol::OpenAiChat)),
                sub.api_key.clone(),
                false,
            )
        };

        let mut body = Map::new();
        body.insert("id".into(), json!(id));
        body.insert("name".into(), json!(display));
        body.insert("vendor".into(), json!(VENDOR));
        body.insert("url".into(), json!(url));
        if write_responses {
            body.insert("api".into(), json!("openai-responses"));
        }
        body.insert("apiKey".into(), json!(api_key));
        body.insert("supportsToolCall".into(), json!(true));
        if let Some((efforts, off)) = projected_efforts(
            ctx,
            &format!("{}::{}", binding.sub_id, binding.model_id),
            ctx.find_spec(&binding.sub_id, &binding.model_id),
        ) {
            body.insert("supportsReasoning".into(), json!(!efforts.is_empty()));
            if !efforts.is_empty() {
                body.insert(
                    "reasoning".into(),
                    json!({"supportedEfforts": efforts, "canDisableThinking": off}),
                );
            }
        }
        if let Some(spec) = ctx.find_spec(&binding.sub_id, &binding.model_id) {
            if let Some(n) = token_count(spec.context_limit_k) {
                body.insert("maxInputTokens".into(), json!(n));
            }
            if let Some(n) = token_count(spec.max_output_tokens_k) {
                body.insert("maxOutputTokens".into(), json!(n));
            }
        }
        if binding.sub_id == default_binding.sub_id && binding.model_id == default_binding.model_id
        {
            default_id = id.clone();
        }
        rows.push(ModelRow {
            id,
            body: Value::Object(body),
        });
    }
    if default_id.is_empty() {
        default_id = rows.first().map(|row| row.id.clone()).unwrap_or_default();
    }
    Ok((rows, default_id))
}

fn projected_efforts(
    ctx: &PlanCtx<'_>,
    binding_key: &str,
    spec: Option<&crate::model::ModelSpec>,
) -> Option<(Vec<String>, bool)> {
    let native = spec
        .map(|spec| normalize_reasoning_levels(&spec.reasoning_levels))
        .unwrap_or_default();
    let schema_efforts = |levels: Vec<String>| {
        levels
            .into_iter()
            .filter(|level| matches!(level.as_str(), "low" | "medium" | "high" | "xhigh" | "max"))
            .collect()
    };
    let projection = projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &CodeBuddyAgent.thinking_tiers(),
        binding_key,
        ThinkingProjection::TierNameList,
    )
    .unwrap_or_else(ProjectionPlan::Invalid);
    match projection {
        ProjectionPlan::Map(entries) => {
            let off = entries
                .iter()
                .any(|entry| entry.tier_id == "off" && entry.option_id == "none");
            let efforts = schema_efforts(entries.into_iter().map(|entry| entry.tier_id).collect());
            Some((efforts, off))
        }
        ProjectionPlan::OffOnly => Some((Vec::new(), true)),
        ProjectionPlan::NativeFallback => spec.map(|_| {
            let off = native.iter().any(|level| level == "none");
            (schema_efforts(native), off)
        }),
        ProjectionPlan::Invalid(reason) => {
            crate::logger::warn(
                "modelswitcher.agents.codebuddy",
                &format!("思考档位投影回退到原生档位: {}", reason),
            );
            let off = native.iter().any(|level| level == "none");
            Some((schema_efforts(native), off))
        }
    }
}

fn merge_models(existing: &mut Value, rows: &[ModelRow]) -> Result<(), String> {
    if !existing.is_object() {
        return Err("models.json 根节点不是对象，已中止写入".into());
    }
    let models = existing
        .as_object_mut()
        .ok_or("models.json 根节点不是对象")?
        .entry("models")
        .or_insert_with(|| json!([]));
    let arr = models.as_array_mut().ok_or("models 不是数组，已中止写入")?;
    let previous_owned_ids: Vec<String> = arr
        .iter()
        .filter(|item| item.get("vendor").and_then(|v| v.as_str()) == Some(VENDOR))
        .filter_map(|item| item.get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    arr.retain(|item| item.get("vendor").and_then(|v| v.as_str()) != Some(VENDOR));
    let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
    for row in rows {
        arr.push(row.body.clone());
    }
    if let Some(available) = existing.get_mut("availableModels") {
        let Some(list) = available.as_array_mut() else {
            return Err("availableModels 不是数组，已中止写入".into());
        };
        list.retain(|item| {
            item.as_str()
                .map(|id| !previous_owned_ids.iter().any(|old| old == id))
                .unwrap_or(true)
        });
        for id in ids {
            if !list.iter().any(|item| item.as_str() == Some(id.as_str())) {
                list.push(json!(id));
            }
        }
    }
    Ok(())
}

fn write_settings_model(model_id: &str) -> Result<(), String> {
    let real = expand_home(SETTINGS);
    let root = read_jsonc_cst_strict(&real)?;
    let env = root.object_value_or_set().object_value_or_set("env");
    cst_set_prop(&env, "CODEBUDDY_MODEL", &json!(model_id));
    atomic_write("codebuddy", SETTINGS, &cst_to_string_trailing_nl(&root))
}

fn render_models(ctx: &PlanCtx<'_>) -> Result<(String, String), String> {
    let (rows, default_id) = prepare(ctx)?;
    let mut root = read_models(&expand_home(MODELS))?;
    merge_models(&mut root, &rows)?;
    let text =
        serde_json::to_string_pretty(&root).map_err(|e| format!("序列化 models.json 失败：{e}"))?;
    Ok((format!("{text}\n"), default_id))
}

fn owned_ids_from(root: &Value) -> Vec<String> {
    root.get("models")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter(|item| item.get("vendor").and_then(|v| v.as_str()) == Some(VENDOR))
                .filter_map(|item| item.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn strip_models() -> Result<Vec<String>, String> {
    let real = expand_home(MODELS);
    if !real.is_file() {
        return Ok(Vec::new());
    }
    let text =
        std::fs::read_to_string(&real).map_err(|e| format!("无法读取 {}：{e}", real.display()))?;
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("配置文件 {} 不是合法 JSON：{e}", real.display()))?;
    let owned = owned_ids_from(&root);
    if let Some(arr) = root.get_mut("models").and_then(|v| v.as_array_mut()) {
        arr.retain(|item| item.get("vendor").and_then(|v| v.as_str()) != Some(VENDOR));
    }
    if let Some(arr) = root
        .get_mut("availableModels")
        .and_then(|v| v.as_array_mut())
    {
        arr.retain(|item| {
            item.as_str()
                .map(|id| !owned.iter().any(|owned_id| owned_id == id))
                .unwrap_or(true)
        });
    }
    let pretty =
        serde_json::to_string_pretty(&root).map_err(|e| format!("序列化 models.json 失败：{e}"))?;
    atomic_write_private("codebuddy", MODELS, &format!("{pretty}\n"))?;
    Ok(owned)
}

fn clear_settings_model(owned: &[String]) -> Result<(), String> {
    let real = expand_home(SETTINGS);
    if !real.is_file() {
        return Ok(());
    }
    let root = read_jsonc_cst_strict(&real)?;
    let Some(obj) = root.object_value() else {
        return Ok(());
    };
    let Some(env) = obj.object_value("env") else {
        return Ok(());
    };
    let current = env
        .get("CODEBUDDY_MODEL")
        .and_then(|prop| prop.value())
        .and_then(|node| node.to_serde_value())
        .and_then(|value| value.as_str().map(str::to_string));
    if let Some(current) = current {
        if owned.iter().any(|id| id == &current) {
            cst_remove_prop(&env, "CODEBUDDY_MODEL");
            atomic_write("codebuddy", SETTINGS, &cst_to_string_trailing_nl(&root))?;
        }
    }
    Ok(())
}

impl Agent for CodeBuddyAgent {
    fn id(&self) -> &str {
        "codebuddy"
    }

    fn icon_file(&self) -> &str {
        "codebuddy.svg"
    }

    fn is_installed(&self) -> bool {
        command_exists("codebuddy")
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: "codebuddy".into(),
            display_name: "WorkBuddy".into(),
            icon_glyph: "◎".into(),
            supports_multi_provider: true,
            primary_config_path: MODELS.into(),
            skills_dir: "~/.codebuddy/skills".into(),
        }
    }

    // ---- Thinking tiers ----

    fn thinking_tiers(&self) -> Vec<crate::agents::HarnessThinkingTier> {
        crate::agents::canonical_thinking_tiers()
            .into_iter()
            .filter(|tier| tier.id != "minimal")
            .collect()
    }

    fn thinking_projection(&self) -> ThinkingProjection {
        ThinkingProjection::TierNameList
    }

    fn preview_config(&self, ctx: &PlanCtx<'_>) -> String {
        render_models(ctx)
            .map(|(text, _)| text)
            .unwrap_or_else(|err| err)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let (text, default_id) = render_models(ctx)?;
        atomic_write_private("codebuddy", MODELS, &text)?;
        write_settings_model(&default_id)?;
        Ok("已写入 WorkBuddy 配置".into())
    }

    fn restore(&self) -> Result<(), String> {
        let owned = strip_models()?;
        clear_settings_model(&owned)
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        merge_json_mcp_and_write_preserving(
            "codebuddy_mcp",
            MCP,
            "mcpServers",
            servers,
            JsonMcpFormat::Standard,
            None,
        )
    }

    fn scan_mcp(&self) -> Vec<Value> {
        read_json_mcp(MCP, "mcpServers")
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        self.restore()?;
        remove_owned_mcp_entries("codebuddy_mcp", MCP, "mcpServers")?;
        clear_agent_backups_in(&backups_dir(), &["codebuddy", "codebuddy_mcp"]);
        Ok("已重置 WorkBuddy 的 ModelSwitcher 配置".into())
    }

    fn local_usage_source(&self) -> Option<Box<dyn crate::usage_import::UsageSource>> {
        Some(Box::new(
            crate::usage_import::codebuddy::CodeBuddyUsageSource::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentConfigPlan, ModelSpec, SubscriptionAccount};
    use crate::tests::TempHomeGuard;
    use std::collections::BTreeMap;

    fn temp_home(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-codebuddy-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sub(
        id: &str,
        protocol: &str,
        endpoint: &str,
        key: &str,
        model: &str,
    ) -> SubscriptionAccount {
        SubscriptionAccount {
            id: id.into(),
            provider_id: "custom".into(),
            name: id.into(),
            protocol: protocol.into(),
            endpoint: endpoint.into(),
            api_key: key.into(),
            models: vec![ModelSpec::new(model, 32, 0, &["text"], &["none"])],
            ..Default::default()
        }
    }

    fn plan(mode: &str, bindings: Vec<AgentBinding>, default: AgentBinding) -> AgentConfigPlan {
        AgentConfigPlan {
            agent_id: "codebuddy".into(),
            enabled: true,
            route_mode: mode.into(),
            gateway_port: 18080,
            bindings,
            default_binding: default,
            lock_auxiliary_model: false,
            env: Default::default(),
            thinking_auto_map: true,
            thinking_level_mappings: Default::default(),
        }
    }

    #[test]
    fn harness_codebuddy_proxy_chat_responses_and_folded_anthropic() {
        let dir = temp_home("proxy");
        let _guard = TempHomeGuard::set(&dir);
        let settings = dir.join(".codebuddy/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(
            &settings,
            r#"{"env":{"CODEBUDDY_BASE_URL":"https://keep.example"}}"#,
        )
        .unwrap();
        let subs = vec![
            sub(
                "chat",
                "openai-completions",
                "https://chat.example/v1",
                "sk-chat",
                "gpt-a",
            ),
            sub(
                "resp",
                "openai-responses",
                "https://resp.example/v1",
                "sk-resp",
                "gpt-b",
            ),
            sub(
                "anth",
                "anthropic",
                "https://anth.example",
                "sk-anth",
                "claude-a",
            ),
        ];
        let bindings = vec![
            AgentBinding {
                sub_id: "chat".into(),
                model_id: "gpt-a".into(),
            },
            AgentBinding {
                sub_id: "resp".into(),
                model_id: "gpt-b".into(),
            },
            AgentBinding {
                sub_id: "anth".into(),
                model_id: "claude-a".into(),
            },
        ];
        let plan = plan("proxy", bindings.clone(), bindings[0].clone());
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        CodeBuddyAgent.setup(&ctx).unwrap();
        let value: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".codebuddy/models.json")).unwrap(),
        )
        .unwrap();
        let models = value["models"].as_array().unwrap();
        let chat = models.iter().find(|m| m["id"] == "gpt-a").unwrap();
        assert!(chat["url"].as_str().unwrap().ends_with("/chat/completions"));
        assert!(chat.get("api").is_none());
        let resp = models.iter().find(|m| m["id"] == "gpt-b").unwrap();
        assert_eq!(resp["api"], "openai-responses");
        assert!(!resp["url"].as_str().unwrap().ends_with("/chat/completions"));
        let anth = models.iter().find(|m| m["id"] == "claude-a").unwrap();
        assert!(anth["url"]
            .as_str()
            .unwrap()
            .ends_with("/route/codebuddy/v1/chat/completions"));
        assert!(anth.get("api").is_none());
        assert!(chat.get("maxInputTokens").is_some());
        assert!(chat.get("maxOutputTokens").is_none());
        let settings_text = std::fs::read_to_string(&settings).unwrap();
        assert!(settings_text.contains("CODEBUDDY_BASE_URL"));
        assert!(settings_text.contains("https://keep.example"));
        assert!(settings_text.contains("CODEBUDDY_MODEL"));
    }

    #[test]
    fn harness_codebuddy_direct_anthropic_does_not_touch_the_file() {
        let dir = temp_home("anth");
        let _guard = TempHomeGuard::set(&dir);
        let models = dir.join(".codebuddy/models.json");
        std::fs::create_dir_all(models.parent().unwrap()).unwrap();
        let original = br#"{"models":[{"id":"user","vendor":"Other"}]}"#;
        std::fs::write(&models, original).unwrap();
        let subs = vec![sub(
            "anth",
            "anthropic",
            "https://anth.example",
            "sk-anth",
            "claude-a",
        )];
        let binding = AgentBinding {
            sub_id: "anth".into(),
            model_id: "claude-a".into(),
        };
        let plan = plan("direct", vec![binding.clone()], binding);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        let err = CodeBuddyAgent.setup(&ctx).unwrap_err();
        assert!(err.contains("不接受 Anthropic"));
        assert_eq!(std::fs::read(&models).unwrap(), original);
    }

    #[test]
    fn harness_codebuddy_keeps_foreign_models_and_mcp() {
        let dir = temp_home("keep");
        let _guard = TempHomeGuard::set(&dir);
        let models = dir.join(".codebuddy/models.json");
        std::fs::create_dir_all(models.parent().unwrap()).unwrap();
        std::fs::write(
            &models,
            r#"{"models":[{"id":"user-model","vendor":"Other","url":"https://user.example"}],"availableModels":["user-model"]}"#,
        )
        .unwrap();
        let subs = vec![sub(
            "chat",
            "openai-completions",
            "https://chat.example/v1",
            "sk-chat",
            "gpt-a",
        )];
        let binding = AgentBinding {
            sub_id: "chat".into(),
            model_id: "gpt-a".into(),
        };
        let plan = plan("direct", vec![binding.clone()], binding);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        CodeBuddyAgent.setup(&ctx).unwrap();
        let mcp = dir.join(".codebuddy/mcp.json");
        std::fs::write(
            &mcp,
            r#"{"mcpServers":{"mine":{"command":"user-mcp","args":[]}}}"#,
        )
        .unwrap();
        CodeBuddyAgent
            .sync_mcp(&[json!({"name": "dock", "transport": "uvx tool"})])
            .unwrap();
        let before =
            serde_json::from_str::<Value>(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
        assert!(before["mcpServers"].get("mine").is_some());
        assert!(before["mcpServers"].get("dock").is_some());

        CodeBuddyAgent.restore().unwrap();
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(&models).unwrap()).unwrap();
        assert_eq!(value["models"].as_array().unwrap().len(), 1);
        assert_eq!(value["models"][0]["id"], "user-model");
        assert_eq!(value["availableModels"][0], "user-model");
        CodeBuddyAgent.sync_mcp(&[]).unwrap();
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
        assert!(after["mcpServers"].get("dock").is_none());
        assert!(after["mcpServers"].get("mine").is_some());
    }

    fn projection_fixture(
        mode: &str,
        levels: &[&str],
        mappings: &[(&str, &str)],
    ) -> (AgentConfigPlan, Vec<SubscriptionAccount>) {
        let binding = AgentBinding {
            sub_id: "sub".into(),
            model_id: "model".into(),
        };
        let mut plan = plan(mode, vec![binding.clone()], binding);
        plan.thinking_auto_map = false;
        if !mappings.is_empty() {
            plan.thinking_level_mappings = BTreeMap::from([(
                "sub::model".into(),
                mappings
                    .iter()
                    .map(|(tier, option)| (tier.to_string(), option.to_string()))
                    .collect(),
            )]);
        }
        let mut sub = sub(
            "sub",
            "openai-completions",
            "https://example.com/v1",
            "sk-test",
            "model",
        );
        sub.models[0].reasoning_levels = levels.iter().map(|level| level.to_string()).collect();
        (plan, vec![sub])
    }

    #[test]
    fn codebuddy_proxy_writes_connected_non_off_efforts_as_identity() {
        let (plan, subs) = projection_fixture(
            "proxy",
            &["none", "minimal", "low", "high", "max"],
            &[
                ("off", "none"),
                ("minimal", "low"),
                ("low", "max"),
                ("high", "low"),
            ],
        );
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        assert_eq!(
            projected_efforts(&ctx, "sub::model", ctx.find_spec("sub", "model")),
            Some((vec!["low".into(), "high".into()], true))
        );
        assert_eq!(
            CodeBuddyAgent.thinking_projection(),
            ThinkingProjection::TierNameList
        );

        let dir = temp_home("projection");
        let _guard = TempHomeGuard::set(&dir);
        CodeBuddyAgent.setup(&ctx).unwrap();
        let value: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".codebuddy/models.json")).unwrap(),
        )
        .unwrap();
        let model = value["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["id"] == "model")
            .unwrap();
        assert_eq!(model["supportsReasoning"], json!(true));
        assert_eq!(
            model["reasoning"]["supportedEfforts"],
            json!(["low", "high"])
        );
        assert_eq!(model["reasoning"]["canDisableThinking"], json!(true));
    }

    #[test]
    fn codebuddy_direct_non_identity_falls_back_to_native_efforts() {
        let (plan, subs) = projection_fixture(
            "direct",
            &["none", "minimal", "low", "high", "max"],
            &[("low", "max")],
        );
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        assert_eq!(
            projected_efforts(&ctx, "sub::model", ctx.find_spec("sub", "model")),
            Some((vec!["low".into(), "high".into(), "max".into()], true))
        );
    }

    #[test]
    fn codebuddy_off_only_disables_reasoning_and_native_fallback_keeps_efforts() {
        let (plan, subs) = projection_fixture("direct", &["none"], &[]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        assert_eq!(
            projected_efforts(&ctx, "sub::model", ctx.find_spec("sub", "model")),
            Some((Vec::new(), true))
        );

        let dir = temp_home("off-only");
        let _guard = TempHomeGuard::set(&dir);
        CodeBuddyAgent.setup(&ctx).unwrap();
        let value: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join(".codebuddy/models.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(value["models"][0]["supportsReasoning"], json!(false));
        assert!(value["models"][0].get("reasoning").is_none());

        let (plan, subs) = projection_fixture("direct", &["low", "high"], &[]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        assert_eq!(
            projected_efforts(&ctx, "sub::model", ctx.find_spec("sub", "model")),
            Some((vec!["low".into(), "high".into()], false))
        );
        assert_eq!(projected_efforts(&ctx, "sub::model", None), None);
    }
}
