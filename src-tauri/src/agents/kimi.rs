//! Kimi Code：`~/.kimi-code/config.toml` 用 toml_edit 改表，保留注释。
//!
//! MCP 只写 `mcp.json`，不往 `config.toml` 加 `[mcp]`。`api_key` 与 `api_key_env` 互斥。
//! 直写时同一协议的不同 key 或地址拆成多条 `modelswitcher-{slug}`。

use crate::agents::config_io::*;
use crate::agents::{
    anthropic_endpoint_for_sub, command_exists, endpoint_for_sub, projection_plan_for_binding,
    protocol_for_sub, sanitize_ascii_slug, Agent, AgentDescriptor, PlanCtx, ProjectionPlan,
    ThinkingForwardMode, ThinkingProjection,
};
use crate::model::{AgentBinding, SubscriptionAccount, WireProtocol};
use crate::paths::{backups_dir, expand_home};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use toml_edit::{Array, DocumentMut, Item, Table};

pub struct KimiAgent;

fn config_template() -> String {
    match std::env::var("KIMI_CODE_HOME") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim())
            .join("config.toml")
            .to_string_lossy()
            .into_owned(),
        _ => "~/.kimi-code/config.toml".into(),
    }
}

fn mcp_template() -> String {
    match std::env::var("KIMI_CODE_HOME") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim())
            .join("mcp.json")
            .to_string_lossy()
            .into_owned(),
        _ => "~/.kimi-code/mcp.json".into(),
    }
}

fn is_managed(id: &str) -> bool {
    id == "modelswitcher" || id.starts_with("modelswitcher-")
}

fn canonical(proto: WireProtocol) -> &'static str {
    match proto {
        WireProtocol::OpenAiChat => "modelswitcher",
        WireProtocol::OpenAiResponses => "modelswitcher-responses",
        WireProtocol::Anthropic => "modelswitcher-anthropic",
    }
}

fn kimi_type(proto: WireProtocol) -> &'static str {
    match proto {
        WireProtocol::OpenAiChat => "openai",
        WireProtocol::OpenAiResponses => "openai_responses",
        WireProtocol::Anthropic => "anthropic",
    }
}

fn proxy_base(port: u16, proto: WireProtocol) -> String {
    if proto == WireProtocol::Anthropic {
        format!("http://127.0.0.1:{port}/route/kimi")
    } else {
        format!("http://127.0.0.1:{port}/route/kimi/v1")
    }
}

fn direct_base(sub: &SubscriptionAccount, proto: WireProtocol) -> String {
    if proto == WireProtocol::Anthropic {
        anthropic_endpoint_for_sub(Some(sub))
    } else {
        endpoint_for_sub(sub, proto)
    }
}

struct Group {
    proto: WireProtocol,
    base: String,
    api_key: String,
    sub_id: String,
    bindings: Vec<AgentBinding>,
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

fn slugged(sub_id: &str, used: &mut HashSet<String>) -> String {
    let slug = sanitize_ascii_slug(sub_id).unwrap_or_else(|| "sub".into());
    let mut id = format!("modelswitcher-{slug}");
    if id == "modelswitcher-responses" || id == "modelswitcher-anthropic" {
        id.push_str("-key");
    }
    if used.insert(id.clone()) {
        return id;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{id}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

fn build_groups(ctx: &PlanCtx<'_>) -> Result<Vec<Group>, String> {
    let ordered = active_bindings(ctx);
    if ordered.is_empty() {
        return Err("没有可写入 Kimi Code 的模型绑定".into());
    }
    let proxy = ctx.plan.route_mode == "proxy";
    let mut groups: Vec<Group> = Vec::new();
    let mut index: HashMap<(u8, String, String), usize> = HashMap::new();
    for binding in ordered {
        let sub = ctx
            .find_sub(&binding.sub_id)
            .ok_or_else(|| format!("找不到订阅 {}", binding.sub_id))?;
        let proto = protocol_for_sub(Some(sub));
        let proto_tag = match proto {
            WireProtocol::OpenAiChat => 0,
            WireProtocol::OpenAiResponses => 1,
            WireProtocol::Anthropic => 2,
        };
        let base = if proxy {
            proxy_base(ctx.plan.gateway_port, proto)
        } else {
            direct_base(sub, proto)
        };
        let api_key = if proxy {
            crate::gateway_auth::agent_gateway_token()
        } else {
            sub.api_key.clone()
        };
        let key = (proto_tag, base.clone(), api_key.clone());
        if let Some(slot) = index.get(&key) {
            groups[*slot].bindings.push(binding);
        } else {
            index.insert(key, groups.len());
            groups.push(Group {
                proto,
                base,
                api_key,
                sub_id: binding.sub_id.clone(),
                bindings: vec![binding],
            });
        }
    }
    Ok(groups)
}

fn assign_ids(groups: &[Group]) -> Vec<String> {
    let mut per_proto: HashMap<u8, usize> = HashMap::new();
    for group in groups {
        let mark = match group.proto {
            WireProtocol::OpenAiChat => 0,
            WireProtocol::OpenAiResponses => 1,
            WireProtocol::Anthropic => 2,
        };
        *per_proto.entry(mark).or_default() += 1;
    }
    let mut used = HashSet::new();
    groups
        .iter()
        .map(|group| {
            let mark = match group.proto {
                WireProtocol::OpenAiChat => 0,
                WireProtocol::OpenAiResponses => 1,
                WireProtocol::Anthropic => 2,
            };
            if per_proto.get(&mark).copied().unwrap_or(0) <= 1 {
                let id = canonical(group.proto).to_string();
                used.insert(id.clone());
                id
            } else {
                slugged(&group.sub_id, &mut used)
            }
        })
        .collect()
}

fn ensure_implicit_table(doc: &mut DocumentMut, key: &str) -> Result<(), String> {
    match doc.get(key) {
        Some(item) if !item.is_table() => Err(format!("{key} 不是表，已中止写入")),
        Some(_) => Ok(()),
        None => {
            let mut table = Table::new();
            table.set_implicit(true);
            doc[key] = Item::Table(table);
            Ok(())
        }
    }
}

fn remove_managed(doc: &mut DocumentMut) {
    if let Some(table) = doc.get("providers").and_then(|item| item.as_table()) {
        let keys: Vec<String> = table
            .iter()
            .filter(|(key, _)| is_managed(key))
            .map(|(key, _)| key.to_string())
            .collect();
        if let Some(table) = doc
            .get_mut("providers")
            .and_then(|item| item.as_table_mut())
        {
            for key in keys {
                table.remove(&key);
            }
        }
    }
    let model_keys: Vec<String> = doc
        .get("models")
        .and_then(|item| item.as_table())
        .map(|table| {
            table
                .iter()
                .filter_map(|(key, item)| {
                    let provider = item.get("provider").and_then(|v| v.as_str()).unwrap_or("");
                    is_managed(provider).then(|| key.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(table) = doc.get_mut("models").and_then(|item| item.as_table_mut()) {
        for key in &model_keys {
            table.remove(key);
        }
    }
    if let Some(current) = doc.get("default_model").and_then(|item| item.as_str()) {
        if model_keys.iter().any(|key| key == current) {
            doc.as_table_mut().remove("default_model");
        }
    }
}

fn render(ctx: &PlanCtx<'_>) -> Result<String, String> {
    let groups = build_groups(ctx)?;
    let ids = assign_ids(&groups);
    let real = expand_home(&config_template());
    let text = if real.is_file() {
        std::fs::read_to_string(&real).map_err(|e| format!("无法读取 {}：{e}", real.display()))?
    } else {
        String::new()
    };
    let mut doc = if text.trim().is_empty() {
        DocumentMut::new()
    } else {
        text.parse::<DocumentMut>()
            .map_err(|e| format!("Kimi 配置不是合法 TOML：{e}（已中止写入）"))?
    };
    remove_managed(&mut doc);
    ensure_implicit_table(&mut doc, "providers")?;
    ensure_implicit_table(&mut doc, "models")?;

    let exposed = ctx.exposed_model_map();
    let ordered = active_bindings(ctx);
    let default_binding = choose_default(ctx, &ordered);
    let mut default_model = String::new();
    let mut used_model_keys = HashSet::new();

    for (group, provider_id) in groups.iter().zip(ids.iter()) {
        let mut provider = Table::new();
        provider.insert("type", toml_edit::value(kimi_type(group.proto)));
        provider.insert("base_url", toml_edit::value(&group.base));
        provider.insert("api_key", toml_edit::value(&group.api_key));
        doc["providers"]
            .as_table_mut()
            .ok_or("providers 不是表")?
            .insert(provider_id, Item::Table(provider));

        for binding in &group.bindings {
            let spec = ctx.find_spec(&binding.sub_id, &binding.model_id);
            let (exposed_id, display) = exposed
                .get(&(binding.sub_id.clone(), binding.model_id.clone()))
                .map(|info| (info.exposed_id.clone(), info.display_name.clone()))
                .unwrap_or_else(|| {
                    (
                        binding.model_id.clone(),
                        ctx.model_display_name(&binding.sub_id, &binding.model_id)
                            .to_string(),
                    )
                });
            let mut key = exposed_id.clone();
            if !used_model_keys.insert(key.clone()) {
                let slug = sanitize_ascii_slug(&binding.sub_id).unwrap_or_else(|| "sub".into());
                let base_key = format!("{key}@{slug}");
                let mut candidate = base_key.clone();
                let mut n = 2u32;
                while !used_model_keys.insert(candidate.clone()) {
                    candidate = format!("{base_key}-{n}");
                    n += 1;
                }
                key = candidate;
            }
            let mut model = Table::new();
            model.insert("provider", toml_edit::value(provider_id.as_str()));
            let wire_model_id = if ctx.plan.route_mode == "proxy" {
                &exposed_id
            } else {
                &binding.model_id
            };
            model.insert("model", toml_edit::value(wire_model_id));
            let context = spec.map(|item| item.context_limit_k).unwrap_or(0);
            let context = i64::from(context).saturating_mul(1000).max(1);
            model.insert("max_context_size", toml_edit::value(context));
            model.insert("display_name", toml_edit::value(&display));
            if let Some((efforts, off)) = projected_efforts(
                ctx,
                &format!("{}::{}", binding.sub_id, binding.model_id),
                spec,
            ) {
                let mut arr = Array::new();
                for effort in &efforts {
                    arr.push(effort.as_str());
                }
                model.insert("support_efforts", toml_edit::value(arr));
                if off {
                    model.insert("off_effort", toml_edit::value("none"));
                }
            }
            doc["models"]
                .as_table_mut()
                .ok_or("models 不是表")?
                .insert(&key, Item::Table(model));
            if binding.sub_id == default_binding.sub_id
                && binding.model_id == default_binding.model_id
            {
                default_model = key;
            }
        }
    }
    if default_model.is_empty() {
        return Err("无法确定 Kimi Code 的默认模型".into());
    }
    doc["default_model"] = toml_edit::value(default_model.as_str());
    let mut rendered = doc.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn projected_efforts(
    ctx: &PlanCtx<'_>,
    binding_key: &str,
    spec: Option<&crate::model::ModelSpec>,
) -> Option<(Vec<String>, bool)> {
    let native = spec
        .map(|spec| normalize_reasoning_levels(&spec.reasoning_levels))
        .unwrap_or_default();
    let projection = projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &crate::agents::canonical_thinking_tiers(),
        binding_key,
        ThinkingProjection::TierNameList,
    )
    .unwrap_or_else(ProjectionPlan::Invalid);
    let native_efforts = || {
        let efforts = native
            .iter()
            .filter(|level| level.as_str() != "none")
            .cloned()
            .collect();
        let off = native.iter().any(|level| level == "none");
        (efforts, off)
    };
    match projection {
        ProjectionPlan::Map(entries) => {
            let efforts = entries
                .iter()
                .filter(|entry| entry.tier_id != "off")
                .map(|entry| entry.tier_id.clone())
                .collect();
            let off = entries.iter().any(|entry| entry.tier_id == "off");
            Some((efforts, off))
        }
        ProjectionPlan::OffOnly => Some((Vec::new(), true)),
        ProjectionPlan::NativeFallback => (!native.is_empty()).then(native_efforts),
        ProjectionPlan::Invalid(reason) => {
            crate::logger::warn(
                "modelswitcher.agents.kimi",
                &format!("思考档位投影回退到原生档位: {}", reason),
            );
            Some(native_efforts())
        }
    }
}

fn strip_file() -> Result<(), String> {
    let template = config_template();
    let real = expand_home(&template);
    if !real.is_file() {
        return Ok(());
    }
    let text =
        std::fs::read_to_string(&real).map_err(|e| format!("无法读取 {}：{e}", real.display()))?;
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|e| format!("Kimi 配置不是合法 TOML：{e}"))?;
    remove_managed(&mut doc);
    let mut rendered = doc.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    atomic_replace_private(&template, &rendered)
}

impl Agent for KimiAgent {
    // ---- Thinking tiers ----

    fn thinking_tiers(&self) -> Vec<crate::agents::HarnessThinkingTier> {
        crate::agents::canonical_thinking_tiers()
    }

    fn thinking_forward_mode(&self) -> ThinkingForwardMode {
        ThinkingForwardMode::CanonicalPassthrough
    }

    fn thinking_projection(&self) -> ThinkingProjection {
        ThinkingProjection::TierNameList
    }

    fn id(&self) -> &str {
        "kimi"
    }

    fn icon_file(&self) -> &str {
        "kimi.svg"
    }

    fn is_installed(&self) -> bool {
        command_exists("kimi")
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: "kimi".into(),
            display_name: "Kimi Code".into(),
            icon_glyph: "☾".into(),
            supports_multi_provider: true,
            primary_config_path: config_template(),
            skills_dir: String::new(),
        }
    }

    fn preview_config(&self, ctx: &PlanCtx<'_>) -> String {
        render(ctx).unwrap_or_else(|err| err)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let text = render(ctx)?;
        atomic_write_private("kimi", &config_template(), &text)?;
        Ok("已写入 Kimi Code 配置".into())
    }

    fn restore(&self) -> Result<(), String> {
        let template = config_template();
        let real = expand_home(&template);
        if backup_file_path("kimi", &real).exists() {
            restore_backup("kimi", &template)
        } else {
            strip_file()
        }
    }

    fn sync_mcp(&self, servers: &[serde_json::Value]) -> Result<(), String> {
        merge_json_mcp_and_write_preserving(
            "kimi_mcp",
            &mcp_template(),
            "mcpServers",
            servers,
            JsonMcpFormat::Standard,
            None,
        )
    }

    fn scan_mcp(&self) -> Vec<serde_json::Value> {
        read_json_mcp(&mcp_template(), "mcpServers")
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        remove_owned_mcp_entries("kimi_mcp", &mcp_template(), "mcpServers")?;
        self.restore()?;
        // Also strip managed entries in case a legacy `.orig` backup was polluted.
        strip_file()?;
        clear_agent_backups_in(&backups_dir(), &["kimi", "kimi_mcp"]);
        Ok("已重置 Kimi Code 的 ModelSwitcher 配置".into())
    }

    fn local_usage_source(&self) -> Option<Box<dyn crate::usage_import::UsageSource>> {
        Some(Box::new(
            crate::usage_import::kimi::KimiUsageSource::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentConfigPlan, ModelSpec, SubscriptionAccount};
    use crate::tests::TempHomeGuard;
    use serde_json::json;
    use std::collections::BTreeMap;

    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }

    fn temp_home(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-kimi-{name}-{}-{}",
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
            models: vec![ModelSpec::new(model, 8, 2, &["text"], &["high"])],
            ..Default::default()
        }
    }

    fn plan(mode: &str, bindings: Vec<AgentBinding>, default: AgentBinding) -> AgentConfigPlan {
        AgentConfigPlan {
            agent_id: "kimi".into(),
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
    fn harness_kimi_proxy_types_and_quoted_model_names() {
        let dir = temp_home("proxy");
        let _guard = TempHomeGuard::set(&dir);
        let config = dir.join(".kimi-code/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            "# user comment\n[providers.kimi]\ntype = \"kimi\"\napi_key = \"user-secret\"\n",
        )
        .unwrap();
        let subs = vec![
            sub(
                "chat",
                "openai-completions",
                "https://chat.example/v1",
                "sk-chat",
                "gpt.4o",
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
                model_id: "gpt.4o".into(),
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
        KimiAgent.setup(&ctx).unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(text.contains("# user comment"));
        assert!(text.contains("user-secret"));
        assert!(text.contains("type = \"openai\""));
        assert!(text.contains("type = \"openai_responses\""));
        assert!(text.contains("type = \"anthropic\""));
        assert!(!text.contains("api_key_env"));
        assert!(text.contains("gpt.4o"));
        assert!(text.contains("support_efforts"));
        let bytes = std::fs::read(&config).unwrap();
        KimiAgent
            .sync_mcp(&[json!({"name": "dock", "transport": "uvx tool"})])
            .unwrap();
        assert_eq!(std::fs::read(&config).unwrap(), bytes);
        assert!(dir.join(".kimi-code/mcp.json").is_file());
        KimiAgent.restore().unwrap();
        let restored = std::fs::read_to_string(&config).unwrap();
        assert!(restored.contains("user-secret"));
        assert!(!restored.contains("modelswitcher"));
    }

    #[test]
    fn harness_kimi_direct_splits_keys_and_honors_home_override() {
        let dir = temp_home("home");
        let _guard = TempHomeGuard::set(&dir);
        let override_home = dir.join("kimi-override");
        std::env::set_var("KIMI_CODE_HOME", &override_home);
        let _env = EnvGuard("KIMI_CODE_HOME");
        let subs = vec![
            sub(
                "alpha",
                "openai-completions",
                "https://a.example/v1",
                "sk-a",
                "m-a",
            ),
            sub(
                "beta",
                "openai-completions",
                "https://b.example/v1",
                "sk-b",
                "m-b",
            ),
        ];
        let bindings = vec![
            AgentBinding {
                sub_id: "alpha".into(),
                model_id: "m-a".into(),
            },
            AgentBinding {
                sub_id: "beta".into(),
                model_id: "m-b".into(),
            },
        ];
        let plan = plan("direct", bindings.clone(), bindings[0].clone());
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        KimiAgent.setup(&ctx).unwrap();
        assert!(!dir.join(".kimi-code").exists());
        let text = std::fs::read_to_string(override_home.join("config.toml")).unwrap();
        assert!(text.contains("sk-a"));
        assert!(text.contains("sk-b"));
        assert!(text.contains("modelswitcher-alpha"));
        assert!(text.contains("modelswitcher-beta"));
        assert!(!text.contains("api_key_env"));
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
    fn kimi_proxy_projects_connected_tiers_and_native_off() {
        let (plan, subs) = projection_fixture(
            "proxy",
            &["none", "low", "high", "max"],
            &[("off", "none"), ("low", "max"), ("high", "low")],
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
            KimiAgent.thinking_projection(),
            ThinkingProjection::TierNameList
        );
    }

    #[test]
    fn kimi_direct_non_identity_falls_back_to_native_efforts() {
        let (plan, subs) =
            projection_fixture("direct", &["none", "low", "high", "max"], &[("low", "max")]);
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
    fn kimi_off_only_and_native_fallback_are_distinct() {
        let (plan, subs) = projection_fixture("direct", &["none"], &[]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        assert_eq!(
            projected_efforts(&ctx, "sub::model", ctx.find_spec("sub", "model")),
            Some((Vec::new(), true))
        );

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

    #[test]
    fn kimi_off_only_writes_empty_efforts_and_off_effort() {
        let dir = temp_home("off-only");
        let _guard = TempHomeGuard::set(&dir);
        let (plan, subs) = projection_fixture("direct", &["none"], &[]);
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        KimiAgent.setup(&ctx).unwrap();
        let text = std::fs::read_to_string(dir.join(".kimi-code/config.toml")).unwrap();
        let doc: DocumentMut = text.parse().unwrap();
        let model = doc["models"]["model"].as_table().unwrap();
        assert!(model["support_efforts"].as_array().unwrap().is_empty());
        assert_eq!(model["off_effort"].as_str(), Some("none"));
    }
}
