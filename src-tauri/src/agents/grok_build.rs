use crate::agents::config_io::*;
use crate::agents::{
    canonical_thinking_tiers, command_exists, projection_plan_for_binding, Agent, AgentDescriptor,
    PlanCtx, ProjectedTier, ProjectionPlan, ThinkingProjection,
};
use crate::model::WireProtocol;
use crate::paths::{backups_dir, expand_home};
use serde_json::Value;
use std::fs;
use std::path::Path;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

pub struct GrokBuildAgent;

fn config_path() -> &'static str {
    "~/.grok/config.toml"
}

/// 删除 Grok Build CLI 配置中 ModelSwitcher 托管的模型表：
/// `[model.modelswitcher-*]`，以及指向这些表的 `[models].default`。
/// 其余 `[models]` 键（如 `default_reasoning_effort`）和注释原样保留。
pub(crate) fn strip_grok_managed_models(text: &str) -> String {
    let Ok(mut doc) = text.parse::<DocumentMut>() else {
        return text.to_string();
    };
    let mut removal = ManagedTableRemoval::default();
    if let Some(model_tbl) = doc.get_mut("model").and_then(|item| item.as_table_mut()) {
        let managed: Vec<String> = model_tbl
            .iter()
            .map(|(name, _)| name.to_string())
            .filter(|name| name.starts_with("modelswitcher-"))
            .collect();
        for name in managed {
            removal.remove(model_tbl, &name);
        }
    }
    if let Some(models) = doc.get_mut("models").and_then(|item| item.as_table_mut()) {
        let managed_default = models
            .get("default")
            .and_then(|item| item.as_str())
            .is_some_and(|value| value.starts_with("modelswitcher-"));
        if managed_default {
            models.remove("default");
        }
    }
    removal.finish(&mut doc)
}

fn projection_for(ctx: &PlanCtx<'_>, binding: &crate::model::AgentBinding) -> ProjectionPlan {
    let key = format!("{}::{}", binding.sub_id, binding.model_id);
    projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &canonical_thinking_tiers(),
        &key,
        ThinkingProjection::TierValueMap,
    )
    .unwrap_or_else(ProjectionPlan::Invalid)
}

fn tier_label(tier: &str) -> &'static str {
    match tier {
        "off" => "Off",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        _ => "Reasoning",
    }
}

fn insert_reasoning_efforts(
    table: &mut Table,
    entries: &[ProjectedTier],
    proxy: bool,
    default_effort: Option<&str>,
) {
    let default_tier = entries
        .iter()
        .find(|entry| {
            default_effort
                .is_some_and(|default| default == entry.tier_id || default == entry.option_id)
        })
        .or_else(|| entries.iter().find(|entry| entry.tier_id != "off"))
        .or_else(|| entries.first());
    let mut efforts = ArrayOfTables::new();
    for entry in entries {
        let wire = if proxy {
            &entry.tier_id
        } else {
            &entry.option_id
        };
        let mut effort = Table::new();
        effort.insert("id", toml_edit::value(&entry.tier_id));
        effort.insert("value", toml_edit::value(wire));
        effort.insert("label", toml_edit::value(tier_label(&entry.tier_id)));
        effort.insert(
            "default",
            toml_edit::value(default_tier.is_some_and(|default| default.tier_id == entry.tier_id)),
        );
        efforts.push(effort);
    }
    table.insert("reasoning_efforts", Item::ArrayOfTables(efforts));
}

fn apply_projection(
    table: &mut Table,
    projection: ProjectionPlan,
    proxy: bool,
    default_effort: Option<&str>,
) {
    match projection {
        ProjectionPlan::Map(entries) => {
            insert_reasoning_efforts(table, &entries, proxy, default_effort);
        }
        ProjectionPlan::OffOnly => {
            let option = if proxy { "off" } else { "none" };
            insert_reasoning_efforts(
                table,
                &[ProjectedTier {
                    tier_id: "off".into(),
                    option_id: option.into(),
                }],
                proxy,
                default_effort,
            );
        }
        ProjectionPlan::NativeFallback => {}
        ProjectionPlan::Invalid(reason) => {
            crate::logger::warn(
                "modelswitcher.agents.grok-build",
                &format!("思考档位投影回退到原生档位: {reason}"),
            );
        }
    }
}

fn build_grok_config(ctx: &PlanCtx<'_>) -> Result<String, String> {
    let plan = ctx.plan;
    let real = expand_home(config_path());
    let mut doc: DocumentMut = if real.exists() {
        let text = fs::read_to_string(&real)
            .map_err(|e| format!("读取 Grok Build CLI 配置失败：{} ({})", real.display(), e))?;
        text.parse()
            .map_err(|e| format!("{} 解析失败：{}", real.display(), e))?
    } else {
        DocumentMut::new()
    };

    let root = doc.as_table_mut();
    let default_effort = root
        .get("models")
        .and_then(|item| item.get("default_reasoning_effort"))
        .and_then(|item| item.as_str())
        .map(str::to_string);
    if let Some(model_tbl) = root.get_mut("model").and_then(|i| i.as_table_mut()) {
        let managed: Vec<String> = model_tbl
            .iter()
            .filter(|(k, _)| k.starts_with("modelswitcher-"))
            .map(|(k, _)| k.to_string())
            .collect();
        for name in managed {
            model_tbl.remove(&name);
        }
    }

    let is_proxy = plan.route_mode == "proxy";
    let ordered = ctx.ordered();
    let exposed_map = ctx.exposed_model_map();
    for (i, b) in ordered.iter().enumerate() {
        let name = format!("modelswitcher-{}-{}", i + 1, i + 1);
        let sub = ctx.find_sub(&b.sub_id);
        let spec = ctx.find_spec(&b.sub_id, &b.model_id);
        let mut table = Table::new();
        let info = exposed_map.get(&(b.sub_id.clone(), b.model_id.clone()));
        let exposed_id = if is_proxy {
            info.map(|v| v.exposed_id.as_str())
                .unwrap_or(b.model_id.as_str())
        } else {
            b.model_id.as_str()
        };
        let display_name = info
            .map(|v| v.display_name.as_str())
            .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
        table.insert("model", toml_edit::value(exposed_id));
        table.insert("name", toml_edit::value(display_name));
        if is_proxy {
            table.insert(
                "base_url",
                toml_edit::value(format!(
                    "http://127.0.0.1:{}/route/grok-build/v1",
                    plan.gateway_port
                )),
            );
            table.insert("api_backend", toml_edit::value("chat_completions"));
            table.insert(
                "api_key",
                toml_edit::value(crate::gateway_auth::agent_gateway_token()),
            );
        } else {
            let ep = match sub {
                Some(s) => crate::agents::endpoint_for_sub(s, WireProtocol::OpenAiChat),
                None => String::new(),
            };
            if !ep.is_empty() {
                table.insert("base_url", toml_edit::value(ep));
            }
            table.insert("api_backend", toml_edit::value("chat_completions"));
            if let Some(s) = sub {
                if !s.api_key.is_empty() {
                    table.insert("api_key", toml_edit::value(s.api_key.as_str()));
                }
            }
        }
        let ctx_win = spec
            .map(|s| i64::from(s.context_limit_k).saturating_mul(1000).max(1000))
            .unwrap_or(200000);
        table.insert("context_window", toml_edit::value(ctx_win));
        apply_projection(
            &mut table,
            projection_for(ctx, b),
            is_proxy,
            default_effort.as_deref(),
        );
        if root.get("model").is_none() {
            root.insert("model", Item::Table(Table::new()));
        }
        if let Some(model_tbl) = root.get_mut("model").and_then(|i| i.as_table_mut()) {
            model_tbl.insert(name.as_str(), Item::Table(table));
        }
    }

    // 默认模型：优先默认绑定，否则第一个绑定。
    let default_model = if !plan.default_binding.model_id.is_empty() {
        &plan.default_binding
    } else {
        ordered.first().unwrap_or(&plan.default_binding)
    };
    if !default_model.model_id.is_empty() {
        let idx = ordered
            .iter()
            .position(|x| x.sub_id == default_model.sub_id && x.model_id == default_model.model_id)
            .unwrap_or(0);
        let default_key = format!("modelswitcher-{}-{}", idx + 1, idx + 1);
        if root.get("models").is_none() {
            root.insert("models", Item::Table(Table::new()));
        }
        if let Some(models) = root.get_mut("models").and_then(|i| i.as_table_mut()) {
            models.insert("default", toml_edit::value(default_key));
        }
    }

    Ok(doc.to_string())
}

pub(crate) fn reset_grok_build_in(
    config_file: &Path,
    backup_root: &Path,
) -> Result<String, String> {
    if config_file.is_file() {
        atomic_replace(config_file, "")?;
    }
    clear_agent_backups_in(backup_root, &["grok-build"]);
    Ok("已重置 Grok Build CLI 为官方默认配置".into())
}

impl Agent for GrokBuildAgent {
    fn id(&self) -> &str {
        "grok-build"
    }

    fn icon_file(&self) -> &str {
        "grok.svg"
    }

    fn is_installed(&self) -> bool {
        command_exists("grok")
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: "grok-build".into(),
            display_name: "Grok Build CLI".into(),
            icon_glyph: "⚡".into(),
            supports_multi_provider: true,
            primary_config_path: config_path().into(),
            skills_dir: "".into(),
        }
    }

    fn default_ingress_protocol(&self) -> WireProtocol {
        WireProtocol::OpenAiChat
    }

    fn thinking_projection(&self) -> ThinkingProjection {
        ThinkingProjection::TierValueMap
    }

    fn preview_config(&self, ctx: &PlanCtx<'_>) -> String {
        build_grok_config(ctx).unwrap_or_default()
    }

    fn preview_config_with_mcp(&self, ctx: &PlanCtx<'_>, mcp_servers: &[Value]) -> String {
        let base = self.preview_config(ctx);
        if mcp_servers.is_empty() {
            return base;
        }
        crate::agents::config_io::merge_mcp_servers_into_toml(
            "grok-build",
            config_path(),
            &base,
            mcp_servers,
        )
        .map(|m| m.text)
        .unwrap_or(base)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let content = build_grok_config(ctx)?;
        atomic_write_private("grok-build", config_path(), &content)?;
        Ok(format!("已写入 {}", expand_home(config_path()).display()))
    }

    fn restore(&self) -> Result<(), String> {
        let real = expand_home(config_path());
        if backup_file_path("grok-build", &real).exists() {
            return restore_backup("grok-build", config_path());
        }
        if !real.exists() {
            return Ok(());
        }
        // 全新安装（无备份）：按托管命名规则移除模型表与 MCP 条目。
        let text = fs::read_to_string(&real)
            .map_err(|e| format!("读取 Grok Build CLI 配置失败：{} ({})", real.display(), e))?;
        let text = strip_grok_managed_models(&text);
        let cleaned = crate::agents::config_io::remove_owned_mcp_servers_from_toml(
            "grok-build",
            config_path(),
            &text,
        );
        write_atomic(
            &real,
            if cleaned.trim().is_empty() {
                b""
            } else {
                cleaned.as_bytes()
            },
        )
        .map_err(|e| format!("还原 Grok Build CLI 配置失败：{}", e))
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        let real = expand_home(config_path());
        let existing_raw = if real.exists() {
            fs::read_to_string(&real)
                .map_err(|e| format!("读取 Grok Build CLI 配置失败：{} ({})", real.display(), e))?
        } else {
            String::new()
        };
        let merged = crate::agents::config_io::merge_mcp_servers_into_toml(
            "grok-build",
            config_path(),
            &existing_raw,
            servers,
        )?;
        atomic_write_private("grok-build", config_path(), &merged.text)?;
        crate::agents::config_io::record_mcp_owned_entries_in_file(
            "grok-build",
            config_path(),
            &merged.owned,
        );
        Ok(())
    }

    fn scan_mcp(&self) -> Vec<Value> {
        let text = fs::read_to_string(expand_home(config_path())).unwrap_or_default();
        crate::agents::config_io::scan_toml_mcp(&text)
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        reset_grok_build_in(&expand_home(config_path()), &backups_dir())
    }

    fn local_usage_source(&self) -> Option<Box<dyn crate::usage_import::UsageSource>> {
        Some(Box::new(
            crate::usage_import::grok_build::GrokBuildUsageSource::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentBinding, AgentConfigPlan, ModelSpec, SubscriptionAccount};
    use crate::tests::TempHomeGuard;

    fn temp_home(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-grok-build-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sub(id: &str, model: &str, levels: &[&str]) -> SubscriptionAccount {
        SubscriptionAccount {
            id: id.into(),
            provider_id: "custom".into(),
            name: id.into(),
            protocol: "openai-completions".into(),
            endpoint: "https://chat.example/v1".into(),
            api_key: "sk-chat".into(),
            models: vec![ModelSpec::new(model, 32, 4, &["text"], levels)],
            ..Default::default()
        }
    }

    fn make_plan(
        mode: &str,
        bindings: Vec<AgentBinding>,
        default: AgentBinding,
    ) -> AgentConfigPlan {
        AgentConfigPlan {
            agent_id: "grok-build".into(),
            enabled: true,
            route_mode: mode.into(),
            gateway_port: 18080,
            bindings,
            default_binding: default,
            lock_auxiliary_model: false,
            env: Default::default(),
            thinking_auto_map: false,
            thinking_level_mappings: Default::default(),
        }
    }

    fn manual_plan(
        mode: &str,
        levels: &[&str],
        mappings: &[(&str, &str)],
    ) -> (SubscriptionAccount, AgentBinding, AgentConfigPlan) {
        let sub = sub("chat", "grok-model", levels);
        let binding = AgentBinding {
            sub_id: "chat".into(),
            model_id: "grok-model".into(),
        };
        let mut plan = make_plan(mode, vec![binding.clone()], binding.clone());
        plan.thinking_level_mappings.insert(
            "chat::grok-model".into(),
            mappings
                .iter()
                .map(|(tier, option)| ((*tier).into(), (*option).into()))
                .collect(),
        );
        (sub, binding, plan)
    }

    fn efforts<'a>(doc: &'a DocumentMut, model: &str) -> &'a ArrayOfTables {
        doc["model"][model]["reasoning_efforts"]
            .as_array_of_tables()
            .unwrap()
    }

    #[test]
    fn harness_grok_projects_partial_mapping_and_toml_roundtrip() {
        let dir = temp_home("projection");
        let _guard = TempHomeGuard::set(&dir);
        let path = dir.join(".grok/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# keep\n[models]\ndefault_reasoning_effort = \"medium\"\n\n[model.foreign]\nmodel = \"foreign-model\"\n",
        )
        .unwrap();
        let (sub, _binding, plan) = manual_plan(
            "direct",
            &["none", "low", "high", "max"],
            &[("off", "none"), ("low", "high"), ("high", "none")],
        );
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: std::slice::from_ref(&sub),
        };
        GrokBuildAgent.setup(&ctx).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep"));
        assert!(text.contains("[[model.modelswitcher-1-1.reasoning_efforts]]"));
        let doc: DocumentMut = text.parse().unwrap();
        assert_eq!(
            doc["models"]["default_reasoning_effort"].as_str(),
            Some("medium")
        );
        assert_eq!(
            doc["model"]["foreign"]["model"].as_str(),
            Some("foreign-model")
        );
        let rows = efforts(&doc, "modelswitcher-1-1");
        assert_eq!(rows.len(), 3);
        let values: Vec<&str> = rows
            .iter()
            .map(|row| row["value"].as_str().unwrap())
            .collect();
        assert_eq!(values, ["none", "high", "none"]);
        assert!(rows.iter().all(|row| row.get("id").is_some()));
        assert!(rows.iter().all(|row| row.get("label").is_some()));
        assert!(rows.iter().all(|row| row.get("default").is_some()));
        assert_eq!(
            rows.iter()
                .filter(|row| row["default"].as_bool() == Some(true))
                .count(),
            1
        );

        let roundtrip = doc.to_string();
        let reparsed: DocumentMut = roundtrip.parse().unwrap();
        assert_eq!(reparsed.to_string(), roundtrip);
        assert_eq!(efforts(&reparsed, "modelswitcher-1-1").len(), 3);
    }

    #[test]
    fn harness_grok_proxy_writes_tier_identity_per_binding() {
        let dir = temp_home("proxy");
        let _guard = TempHomeGuard::set(&dir);
        let subs = vec![
            sub("a", "model-a", &["none", "low", "high"]),
            sub("b", "model-b", &["none", "medium", "max"]),
        ];
        let bindings = vec![
            AgentBinding {
                sub_id: "a".into(),
                model_id: "model-a".into(),
            },
            AgentBinding {
                sub_id: "b".into(),
                model_id: "model-b".into(),
            },
        ];
        let mut plan = make_plan("proxy", bindings.clone(), bindings[0].clone());
        plan.thinking_level_mappings.insert(
            "a::model-a".into(),
            [("off".into(), "none".into()), ("low".into(), "high".into())]
                .into_iter()
                .collect(),
        );
        plan.thinking_level_mappings.insert(
            "b::model-b".into(),
            [
                ("off".into(), "none".into()),
                ("medium".into(), "max".into()),
            ]
            .into_iter()
            .collect(),
        );
        let ctx = PlanCtx {
            plan: &plan,
            subscriptions: &subs,
        };
        GrokBuildAgent.setup(&ctx).unwrap();
        let text = std::fs::read_to_string(dir.join(".grok/config.toml")).unwrap();
        let doc: DocumentMut = text.parse().unwrap();
        let a: Vec<&str> = efforts(&doc, "modelswitcher-1-1")
            .iter()
            .map(|row| row["value"].as_str().unwrap())
            .collect();
        let b: Vec<&str> = efforts(&doc, "modelswitcher-2-2")
            .iter()
            .map(|row| row["value"].as_str().unwrap())
            .collect();
        assert_eq!(a, ["off", "low"]);
        assert_eq!(b, ["off", "medium"], "{text}");
    }

    #[test]
    fn harness_grok_off_only_native_and_invalid_fallback() {
        for mode in ["direct", "proxy"] {
            let dir = temp_home(&format!("fallback-{mode}"));
            let _guard = TempHomeGuard::set(&dir);
            let path = dir.join(".grok/config.toml");
            let (sub, _binding, plan) = manual_plan(mode, &["none"], &[("off", "none")]);
            let ctx = PlanCtx {
                plan: &plan,
                subscriptions: std::slice::from_ref(&sub),
            };
            GrokBuildAgent.setup(&ctx).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let doc: DocumentMut = text.parse().unwrap();
            let rows = efforts(&doc, "modelswitcher-1-1");
            assert_eq!(rows.len(), 1);
            let off = rows.get(0).unwrap();
            assert_eq!(off["id"].as_str(), Some("off"));
            assert_eq!(
                off["value"].as_str(),
                Some(if mode == "proxy" { "off" } else { "none" })
            );

            let (sub, _binding, plan) = manual_plan(mode, &["none", "high"], &[]);
            let ctx = PlanCtx {
                plan: &plan,
                subscriptions: std::slice::from_ref(&sub),
            };
            GrokBuildAgent.setup(&ctx).unwrap();
            let doc: DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            assert!(doc["model"]["modelswitcher-1-1"]
                .get("reasoning_efforts")
                .is_none());

            let (sub, _binding, plan) = manual_plan(mode, &["none", "high"], &[("off", "high")]);
            let ctx = PlanCtx {
                plan: &plan,
                subscriptions: std::slice::from_ref(&sub),
            };
            GrokBuildAgent.setup(&ctx).unwrap();
            let doc: DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            assert!(doc["model"]["modelswitcher-1-1"]
                .get("reasoning_efforts")
                .is_none());
        }
        assert_eq!(
            GrokBuildAgent.thinking_projection(),
            ThinkingProjection::TierValueMap
        );
    }
}
