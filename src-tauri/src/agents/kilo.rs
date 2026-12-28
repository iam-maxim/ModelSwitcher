//! Kilo Code：`~/.config/kilo/kilo.jsonc`（VS Code / JetBrains / CLI 共用）。
//!
//! 模型走 OpenCode 风格的 `provider.<id>` 表：`npm` 选 AI SDK 包，`options.baseURL` /
//! `options.apiKey` 为端点与密钥，`models.<id>` 声明模型能力；顶层 `model` 形如
//! `provider/model`。MCP 与模型同文件，顶层 `mcp` 键，形状与 OpenCode 一致。
//! `KILO_CONFIG_DIR` 可改配置目录。

use crate::agents::config_io::*;
use crate::agents::{
    anthropic_endpoint_for_sub, command_exists, endpoint_for_sub, projection_plan_for_binding,
    protocol_for_sub, Agent, AgentDescriptor, CurrentConfigView, PlanCtx, ProjectionPlan,
    ThinkingForwardMode, ThinkingProjection,
};
use crate::model::{AgentBinding, ModelSpec, SubscriptionAccount, WireProtocol};
use crate::paths::{backups_dir, expand_home};
use jsonc_parser::cst::CstRootNode;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

pub struct KiloAgent;

const AGENT_ID: &str = "kilo";
const CONFIG_DIR_ENV: &str = "KILO_CONFIG_DIR";
const SCHEMA_URL: &str = "https://app.kilo.ai/config.json";
const PROXY_PROVIDER: &str = "modelswitcher";
const NPM_OPENAI: &str = "@ai-sdk/openai-compatible";
const NPM_ANTHROPIC: &str = "@ai-sdk/anthropic";

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var_os(key).and_then(|v| {
        let s = v.to_string_lossy();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

/// Kilo 配置目录：`KILO_CONFIG_DIR` 优先，否则按平台默认。
/// 官方文档在所有平台都使用 XDG 风格的 `~/.config/kilo`（Windows 为 `%APPDATA%\kilo`）。
pub(crate) fn kilo_config_dir() -> PathBuf {
    if let Some(raw) = env_non_empty(CONFIG_DIR_ENV) {
        return expand_home(&raw);
    }
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("AppData/Roaming"))
            .join("kilo")
    } else {
        // Kilo 官方在 macOS/Linux 均使用 XDG 风格 `~/.config/kilo`。
        // `dirs::config_dir()` 在 macOS 会返回 `~/Library/Application Support`，不能直接用。
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config"))
            .join("kilo")
    }
}

/// 配置文件名优先级：`kilo.jsonc` > `kilo.json` > `config.json`；都不存在时新建 `kilo.jsonc`。
fn config_path_in(dir: &std::path::Path) -> String {
    for name in ["kilo.jsonc", "kilo.json", "config.json"] {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    dir.join("kilo.jsonc").to_string_lossy().into_owned()
}

fn config_path() -> String {
    config_path_in(&kilo_config_dir())
}

fn display_path() -> String {
    if env_non_empty(CONFIG_DIR_ENV).is_some() {
        config_path()
    } else {
        let dir = if cfg!(windows) {
            "~/AppData/Roaming/kilo"
        } else {
            "~/.config/kilo"
        };
        for name in ["kilo.jsonc", "kilo.json", "config.json"] {
            let candidate = format!("{dir}/{name}");
            if expand_home(&candidate).is_file() {
                return candidate;
            }
        }
        format!("{dir}/kilo.jsonc")
    }
}

fn skills_dir() -> String {
    if let Some(raw) = env_non_empty(CONFIG_DIR_ENV) {
        return expand_home(&raw)
            .join("skills")
            .to_string_lossy()
            .into_owned();
    }
    "~/.kilo/skills".into()
}

/// Kilo Code 可作为 VS Code 扩展安装；CLI 不在 PATH 时也应识别为已安装。
fn extension_installed_in(home: &Path) -> bool {
    [
        ".vscode/extensions",
        ".vscode-insiders/extensions",
        ".vscode-oss/extensions",
    ]
    .iter()
    .any(|relative| {
        home.join(relative).read_dir().ok().is_some_and(|entries| {
            entries.flatten().any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("kilocode.kilo-code-")
            })
        })
    })
}

fn active_bindings(ctx: &PlanCtx<'_>) -> Vec<AgentBinding> {
    ctx.ordered()
        .into_iter()
        .filter(|b| !b.sub_id.trim().is_empty() && !b.model_id.trim().is_empty())
        .collect()
}

/// 模型条目：`name` / `tool_call` / `reasoning` / `limit.context` / `limit.output`。
fn model_entry(
    label: &str,
    spec: Option<&ModelSpec>,
    projection: ProjectionPlan,
    proxy: bool,
) -> Value {
    let mut obj = Map::new();
    obj.insert("name".into(), json!(label));
    obj.insert("tool_call".into(), json!(true));
    let has_reasoning = match &projection {
        ProjectionPlan::Map(_) => true,
        ProjectionPlan::OffOnly => false,
        ProjectionPlan::NativeFallback | ProjectionPlan::Invalid(_) => {
            spec.is_some_and(|spec| !spec.reasoning_levels.is_empty())
        }
    };
    if let Some(spec) = spec {
        obj.insert("reasoning".into(), json!(has_reasoning));
        let mut limit = Map::new();
        if spec.context_limit_k > 0 {
            limit.insert(
                "context".into(),
                json!(i64::from(spec.context_limit_k).saturating_mul(1000)),
            );
        }
        if spec.max_output_tokens_k > 0 {
            limit.insert(
                "output".into(),
                json!(i64::from(spec.max_output_tokens_k).saturating_mul(1000)),
            );
        }
        if !limit.is_empty() {
            obj.insert("limit".into(), Value::Object(limit));
        }
    }
    if let ProjectionPlan::Map(entries) = projection {
        let variants: Map<String, Value> = entries
            .into_iter()
            .map(|entry| {
                let wire = if proxy {
                    entry.tier_id.as_str()
                } else {
                    entry.option_id.as_str()
                };
                (entry.tier_id.clone(), json!({ "reasoningEffort": wire }))
            })
            .collect();
        obj.insert("variants".into(), Value::Object(variants));
    }
    Value::Object(obj)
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
        eprintln!(
            "[ModelSwitcher] Kilo Code 思考档位投影无效，回退原生档位（{binding_key}）：{error}"
        );
        ProjectionPlan::NativeFallback
    })
}

struct ProviderPlan {
    key: String,
    npm: &'static str,
    base_url: String,
    api_key: String,
    models: Map<String, Value>,
}

/// 解析订阅的线协议；优先走 Provider 注册表，与 Pi / Qwen 一致。
fn sub_protocol(sub: &SubscriptionAccount) -> WireProtocol {
    protocol_for_sub(Some(sub))
}

fn build_providers(ctx: &PlanCtx<'_>) -> Result<Vec<ProviderPlan>, String> {
    let ordered = active_bindings(ctx);
    if ordered.is_empty() {
        return Err("没有可写入 Kilo Code 的模型绑定".into());
    }
    let exposed = ctx.exposed_model_map();
    let mut plans: Vec<ProviderPlan> = Vec::new();

    if ctx.plan.route_mode == "proxy" {
        let mut models = Map::new();
        let mut seen = std::collections::HashSet::new();
        for b in &ordered {
            let info = exposed.get(&(b.sub_id.clone(), b.model_id.clone()));
            let exposed_id = info
                .map(|v| v.exposed_id.as_str())
                .unwrap_or(b.model_id.as_str());
            if !seen.insert(exposed_id.to_string()) {
                continue;
            }
            let label = info
                .map(|v| v.display_name.as_str())
                .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
            let projection = projection_for_binding(ctx, &format!("{}::{}", b.sub_id, b.model_id));
            models.insert(
                exposed_id.to_string(),
                model_entry(
                    label,
                    ctx.find_spec(&b.sub_id, &b.model_id),
                    projection,
                    true,
                ),
            );
        }
        plans.push(ProviderPlan {
            key: PROXY_PROVIDER.to_string(),
            npm: NPM_OPENAI,
            base_url: format!(
                "http://127.0.0.1:{}/route/{}/v1",
                ctx.plan.gateway_port, AGENT_ID
            ),
            api_key: crate::gateway_auth::agent_gateway_token(),
            models,
        });
        return Ok(plans);
    }

    for b in &ordered {
        let sub = ctx
            .find_sub(&b.sub_id)
            .ok_or_else(|| format!("找不到订阅 {}", b.sub_id))?;
        let proto = sub_protocol(sub);
        let label = exposed
            .get(&(b.sub_id.clone(), b.model_id.clone()))
            .map(|v| v.display_name.as_str())
            .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
        let projection = projection_for_binding(ctx, &format!("{}::{}", b.sub_id, b.model_id));
        let entry = model_entry(
            label,
            ctx.find_spec(&b.sub_id, &b.model_id),
            projection,
            false,
        );
        if let Some(existing) = plans.iter_mut().find(|p| p.key == sub.id) {
            existing.models.insert(b.model_id.clone(), entry);
            continue;
        }
        let base_url = if proto == WireProtocol::Anthropic {
            anthropic_endpoint_for_sub(Some(sub))
        } else {
            endpoint_for_sub(sub, proto)
        };
        plans.push(ProviderPlan {
            key: sub.id.clone(),
            npm: if proto == WireProtocol::Anthropic {
                NPM_ANTHROPIC
            } else {
                NPM_OPENAI
            },
            base_url,
            api_key: if sub.api_key.is_empty() {
                "sk-••••".into()
            } else {
                sub.api_key.clone()
            },
            models: Map::from_iter([(b.model_id.clone(), entry)]),
        });
    }
    Ok(plans)
}

/// 默认模型 `provider/model`；默认绑定为空时取首个有效绑定。
fn resolve_default(ctx: &PlanCtx<'_>) -> Option<(String, String)> {
    let exposed = ctx.exposed_model_map();
    let pick = |b: &AgentBinding| -> Option<(String, String)> {
        if b.model_id.trim().is_empty() {
            return None;
        }
        if ctx.plan.route_mode == "proxy" {
            let exposed_id = exposed
                .get(&(b.sub_id.clone(), b.model_id.clone()))
                .map(|v| v.exposed_id.clone())
                .unwrap_or_else(|| b.model_id.clone());
            Some((PROXY_PROVIDER.to_string(), exposed_id))
        } else {
            Some((b.sub_id.clone(), b.model_id.clone()))
        }
    };
    if !ctx.plan.default_binding.model_id.trim().is_empty() {
        pick(&ctx.plan.default_binding)
    } else {
        active_bindings(ctx).first().and_then(pick)
    }
}

fn provider_value(plan: &ProviderPlan) -> Value {
    let mut options = Map::new();
    options.insert("baseURL".into(), json!(plan.base_url));
    options.insert("apiKey".into(), json!(plan.api_key));
    json!({
        "npm": plan.npm,
        "name": if plan.key == PROXY_PROVIDER { "ModelSwitcher" } else { &plan.key },
        "options": Value::Object(options),
        "models": Value::Object(plan.models.clone()),
    })
}

fn managed_keys_for(ctx: &PlanCtx<'_>) -> Vec<String> {
    if ctx.plan.route_mode == "proxy" {
        return vec![PROXY_PROVIDER.to_string()];
    }
    let mut keys = Vec::new();
    for b in active_bindings(ctx) {
        if let Some(sub) = ctx.find_sub(&b.sub_id) {
            if !keys.contains(&sub.id) {
                keys.push(sub.id.clone());
            }
        }
    }
    keys
}

fn apply(root: &CstRootNode, ctx: &PlanCtx<'_>, previous_managed: &[String]) -> Result<(), String> {
    let plans = build_providers(ctx)?;
    let obj = root.object_value_or_set();
    if obj.get("$schema").is_none() {
        cst_set_prop(&obj, "$schema", &json!(SCHEMA_URL));
    }
    let provider = obj.object_value_or_set("provider");
    let current_keys: std::collections::HashSet<String> =
        plans.iter().map(|p| p.key.clone()).collect();
    for plan in &plans {
        cst_set_prop(&provider, &plan.key, &provider_value(plan));
    }
    for key in previous_managed {
        if !current_keys.contains(key) {
            cst_remove_prop(&provider, key);
        }
    }
    if let Some((p, m)) = resolve_default(ctx) {
        cst_set_prop(&obj, "model", &json!(format!("{p}/{m}")));
    }
    Ok(())
}

fn render(ctx: &PlanCtx<'_>) -> Result<String, String> {
    let real = expand_home(&config_path());
    let root = read_jsonc_cst_strict(&real)
        .unwrap_or_else(|_| parse_jsonc_cst("{}\n").expect("empty jsonc"));
    let previous = read_managed_provider_keys(AGENT_ID);
    apply(&root, ctx, &previous)?;
    Ok(cst_to_string_trailing_nl(&root))
}

/// 无备份时按托管规则剥离：删托管 provider、`model` 指向托管 provider 时删除该键。
fn strip_managed_in(path: &std::path::Path, managed: &[String]) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let root = read_jsonc_cst_strict(path)?;
    let Some(obj) = root.object_value() else {
        return Ok(());
    };
    if let Some(provider) = obj.object_value("provider") {
        for key in managed {
            cst_remove_prop(&provider, key);
        }
    }
    let points_to_managed = obj
        .get("model")
        .and_then(|p| p.value())
        .and_then(|v| v.to_serde_value())
        .is_some_and(|v| {
            v.as_str()
                .is_some_and(|s| managed.iter().any(|k| s.starts_with(&format!("{k}/"))))
        });
    if points_to_managed {
        cst_remove_prop(&obj, "model");
    }
    atomic_replace(path, &cst_to_string_trailing_nl(&root))
}

fn reset_kilo_in(dir: &std::path::Path, backup_root: &std::path::Path) -> Result<String, String> {
    let real = expand_home(&config_path_in(dir));
    if real.is_file() {
        atomic_replace(&real, &format!("{{\n  \"$schema\": \"{SCHEMA_URL}\"\n}}\n"))?;
    }
    remove_owned_mcp_entries(AGENT_ID, &config_path_in(dir), "mcp")?;
    clear_managed_provider_keys_in(backup_root, AGENT_ID);
    clear_agent_backups_in(backup_root, &[AGENT_ID]);
    Ok("已重置 Kilo Code 的 ModelSwitcher 配置".into())
}

impl Agent for KiloAgent {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn icon_file(&self) -> &str {
        "kilo.svg"
    }

    fn is_installed(&self) -> bool {
        command_exists("kilo")
            || command_exists("kilocode")
            || dirs::home_dir().is_some_and(|home| extension_installed_in(&home))
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: AGENT_ID.into(),
            display_name: "Kilo Code".into(),
            icon_glyph: "⌨".into(),
            supports_multi_provider: true,
            primary_config_path: display_path(),
            skills_dir: skills_dir(),
        }
    }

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
        render(ctx).unwrap_or_else(|err| err)
    }

    fn preview_config_with_mcp(&self, ctx: &PlanCtx<'_>, mcp_servers: &[Value]) -> String {
        let base = self.preview_config(ctx);
        if mcp_servers.is_empty() {
            return base;
        }
        let Ok(root) = parse_jsonc_cst(&base) else {
            return base;
        };
        if merge_json_mcp_into_cst_preserving(
            AGENT_ID,
            &config_path(),
            &root,
            "mcp",
            mcp_servers,
            JsonMcpFormat::OpenCode,
            None,
        )
        .is_err()
        {
            return base;
        }
        cst_to_string_trailing_nl(&root)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let path = config_path();
        let text = render(ctx)?;
        atomic_write_private(AGENT_ID, &path, &text)?;
        record_managed_provider_keys(AGENT_ID, &managed_keys_for(ctx));
        Ok(format!("已写入 {}", expand_home(&path).display()))
    }

    fn restore(&self) -> Result<(), String> {
        let path = config_path();
        let real = expand_home(&path);
        let mut managed = read_managed_provider_keys(AGENT_ID);
        if !managed.iter().any(|k| k == PROXY_PROVIDER) {
            managed.push(PROXY_PROVIDER.to_string());
        }
        if backup_file_path(AGENT_ID, &real).exists() {
            restore_backup(AGENT_ID, &path)?;
        } else {
            remove_owned_mcp_entries(AGENT_ID, &path, "mcp")?;
            strip_managed_in(&real, &managed)?;
        }
        clear_managed_provider_keys(AGENT_ID);
        Ok(())
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        merge_json_mcp_and_write_preserving(
            AGENT_ID,
            &config_path(),
            "mcp",
            servers,
            JsonMcpFormat::OpenCode,
            None,
        )
    }

    fn scan_mcp(&self) -> Vec<Value> {
        read_json_mcp(&config_path(), "mcp")
    }

    fn read_current_config(&self) -> Result<CurrentConfigView, String> {
        let raw_path = config_path();
        let real = expand_home(&raw_path);
        if !real.is_file() {
            return Ok(CurrentConfigView {
                path: crate::paths::display_path(std::path::Path::new(&raw_path)),
                exists: false,
                content: String::new(),
            });
        }
        let content = std::fs::read_to_string(&real)
            .map_err(|e| format!("无法读取配置文件 {}：{}", real.display(), e))?;
        Ok(CurrentConfigView {
            path: crate::paths::display_path(std::path::Path::new(&raw_path)),
            exists: true,
            content,
        })
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        reset_kilo_in(&kilo_config_dir(), &backups_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::thinking::ProjectedTier;
    use crate::model::{AgentConfigPlan, ModelSpec, SubscriptionAccount};
    use crate::tests::{PlanCtxHelper, TempHomeGuard};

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

    #[test]
    fn kilo_direct_projects_only_connected_tiers_and_mapped_options() {
        assert_eq!(
            KiloAgent.thinking_projection(),
            ThinkingProjection::TierValueMap
        );
        let model = model_entry("Demo", Some(&full_spec()), partial_projection(), false);
        assert_eq!(model["reasoning"], true);
        assert_eq!(
            model["variants"],
            json!({
                "off": { "reasoningEffort": "none" },
                "low": { "reasoningEffort": "max" },
                "high": { "reasoningEffort": "minimal" },
                "xhigh": { "reasoningEffort": "none" },
            })
        );
    }

    #[test]
    fn kilo_proxy_variants_send_tier_identity() {
        let model = model_entry("Demo", Some(&full_spec()), partial_projection(), true);
        assert_eq!(
            model["variants"],
            json!({
                "off": { "reasoningEffort": "off" },
                "low": { "reasoningEffort": "low" },
                "high": { "reasoningEffort": "high" },
                "xhigh": { "reasoningEffort": "xhigh" },
            })
        );
    }

    #[test]
    fn kilo_off_only_disables_reasoning_and_omits_variants() {
        let model = model_entry("Demo", Some(&full_spec()), ProjectionPlan::OffOnly, false);
        assert_eq!(model["reasoning"], false);
        assert!(model.get("variants").is_none());
    }

    #[test]
    fn kilo_native_fallback_keeps_current_reasoning_boolean() {
        let reasoning = model_entry(
            "Demo",
            Some(&full_spec()),
            ProjectionPlan::NativeFallback,
            false,
        );
        assert_eq!(reasoning["reasoning"], true);
        assert!(reasoning.get("variants").is_none());

        let plain = ModelSpec::new("plain", 128, 16, &["text"], &[]);
        let model = model_entry("Plain", Some(&plain), ProjectionPlan::NativeFallback, false);
        assert_eq!(model["reasoning"], false);
        assert!(model.get("variants").is_none());
    }

    #[test]
    fn kilo_invalid_projection_logs_and_falls_back_to_native() {
        let bindings = vec![AgentBinding {
            sub_id: "one".into(),
            model_id: "m-one".into(),
        }];
        let mut p = plan("direct", bindings.clone(), bindings[0].clone());
        p.thinking_auto_map = false;
        p.thinking_level_mappings.insert(
            "one::m-one".into(),
            std::collections::BTreeMap::from([("off".into(), "high".into())]),
        );
        let subs = vec![sub(
            "one",
            "openai-completions",
            "https://one.example/v1",
            "sk-one",
            "m-one",
        )];
        let ctx = p.pipe_ctx(&subs);
        assert_eq!(
            projection_for_binding(&ctx, "one::m-one"),
            ProjectionPlan::NativeFallback
        );
    }

    fn temp_home(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-kilo-{name}-{}-{}",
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
            models: vec![ModelSpec::new(model, 128, 16, &["text"], &["low", "high"])],
            ..Default::default()
        }
    }

    fn plan(mode: &str, bindings: Vec<AgentBinding>, default: AgentBinding) -> AgentConfigPlan {
        AgentConfigPlan {
            agent_id: AGENT_ID.into(),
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

    fn config_file(dir: &std::path::Path) -> std::path::PathBuf {
        // 测试通过 KILO_CONFIG_DIR 重定向，避免依赖平台默认目录。
        dir.join("kilo").join("kilo.jsonc")
    }

    struct EnvGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, prev }
        }

        fn remove(key: &'static str) -> Self {
            let prev = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn harness_kilo_proxy_writes_gateway_provider_and_default_model() {
        let home = temp_home("proxy");
        let _home = TempHomeGuard::set(&home);
        let cfg_dir = home.join("kilo");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let _env = EnvGuard::set(CONFIG_DIR_ENV, &cfg_dir);

        let subs = vec![sub(
            "one",
            "openai-completions",
            "https://one.example/v1",
            "sk-one",
            "m-one",
        )];
        let bindings = vec![AgentBinding {
            sub_id: "one".into(),
            model_id: "m-one".into(),
        }];
        let p = plan("proxy", bindings.clone(), bindings[0].clone());
        let ctx = p.pipe_ctx(&subs);
        KiloAgent.setup(&ctx).unwrap();

        let path = config_file(&home);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["$schema"], SCHEMA_URL);
        assert_eq!(value["model"], "modelswitcher/m-one");
        let provider = &value["provider"]["modelswitcher"];
        assert_eq!(provider["npm"], NPM_OPENAI);
        assert_eq!(
            provider["options"]["baseURL"],
            "http://127.0.0.1:18080/route/kilo/v1"
        );
        assert_eq!(
            provider["options"]["apiKey"],
            crate::gateway_auth::agent_gateway_token()
        );
        let model = &provider["models"]["m-one"];
        assert_eq!(model["name"], "m-one");
        assert_eq!(model["tool_call"], true);
        assert_eq!(model["reasoning"], true);
        assert_eq!(
            model["variants"],
            json!({
                "low": { "reasoningEffort": "low" },
                "high": { "reasoningEffort": "high" },
            })
        );
        assert_eq!(model["limit"]["context"], 128_000);
        assert_eq!(model["limit"]["output"], 16_000);
        assert!(value.get("provider").unwrap().get("one").is_none());
    }

    #[test]
    fn harness_kilo_direct_keeps_each_subscription_and_user_providers() {
        let home = temp_home("direct");
        let _home = TempHomeGuard::set(&home);
        let cfg_dir = home.join("kilo");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let _env = EnvGuard::set(CONFIG_DIR_ENV, &cfg_dir);

        let path = config_file(&home);
        let original = "// user comment\n{\n  \"provider\": {\"mine\": {\"npm\": \"@ai-sdk/openai-compatible\"}},\n  \"model\": \"mine/keep\"\n}\n";
        std::fs::write(&path, original).unwrap();

        let subs = vec![
            sub(
                "chat",
                "openai-completions",
                "https://chat.example/v1",
                "sk-chat",
                "gpt-a",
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
                sub_id: "anth".into(),
                model_id: "claude-a".into(),
            },
        ];
        let p = plan("direct", bindings.clone(), bindings[1].clone());
        let ctx = p.pipe_ctx(&subs);
        KiloAgent.setup(&ctx).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("// user comment"), "comment preserved");
        // 文件保留 JSONC 注释，须用 JSONC 解析器读取。
        let value = read_jsonc_strict(&path).unwrap();
        assert_eq!(value["provider"]["mine"]["npm"], NPM_OPENAI);
        assert_eq!(value["model"], "anth/claude-a");
        assert_eq!(value["provider"]["chat"]["npm"], NPM_OPENAI);
        assert_eq!(
            value["provider"]["chat"]["options"]["baseURL"],
            "https://chat.example/v1"
        );
        assert_eq!(value["provider"]["chat"]["options"]["apiKey"], "sk-chat");
        assert_eq!(value["provider"]["anth"]["npm"], NPM_ANTHROPIC);
        assert_eq!(
            value["provider"]["anth"]["options"]["baseURL"],
            "https://anth.example"
        );
        assert!(value["provider"].get("modelswitcher").is_none());

        KiloAgent.restore().unwrap();
        let restored = read_jsonc_strict(&path).unwrap();
        assert_eq!(restored["provider"]["mine"]["npm"], NPM_OPENAI);
        assert_eq!(restored["model"], "mine/keep");
        assert!(restored["provider"].get("chat").is_none());
        assert!(restored["provider"].get("anth").is_none());
    }

    #[test]
    fn harness_kilo_restore_without_backup_keeps_user_model_pointing_elsewhere() {
        let home = temp_home("strip");
        let _home = TempHomeGuard::set(&home);
        let cfg_dir = home.join("kilo");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let _env = EnvGuard::set(CONFIG_DIR_ENV, &cfg_dir);

        let path = config_file(&home);
        std::fs::write(
            &path,
            r#"{"provider":{"modelswitcher":{"npm":"@ai-sdk/openai-compatible"}},"model":"modelswitcher/stale"}"#,
        )
        .unwrap();
        KiloAgent.restore().unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value["provider"].get("modelswitcher").is_none());
        assert!(value.get("model").is_none());
    }

    #[test]
    fn harness_kilo_mcp_round_trips_in_opencode_shape() {
        let home = temp_home("mcp");
        let _home = TempHomeGuard::set(&home);
        let cfg_dir = home.join("kilo");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let _env = EnvGuard::set(CONFIG_DIR_ENV, &cfg_dir);

        let path = config_file(&home);
        std::fs::write(
            &path,
            r#"{"mcp":{"mine":{"type":"local","command":["user-mcp"]}}}"#,
        )
        .unwrap();
        KiloAgent
            .sync_mcp(&[
                json!({"name": "remote", "transport": "https://mcp.example/rpc", "headers": {"Authorization": "Bearer t"}}),
                json!({"name": "local", "transport": "uvx tool", "env": {"FOO": "bar"}}),
            ])
            .unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["mcp"]["mine"]["command"][0], "user-mcp");
        assert_eq!(value["mcp"]["remote"]["type"], "remote");
        assert_eq!(value["mcp"]["remote"]["url"], "https://mcp.example/rpc");
        assert_eq!(value["mcp"]["remote"]["enabled"], true);
        assert_eq!(value["mcp"]["local"]["type"], "local");
        assert_eq!(value["mcp"]["local"]["command"], json!(["uvx", "tool"]));
        assert_eq!(value["mcp"]["local"]["environment"]["FOO"], "bar");

        let scanned = KiloAgent.scan_mcp();
        let names: Vec<&str> = scanned.iter().filter_map(|s| s["name"].as_str()).collect();
        assert!(names.contains(&"remote"));
        assert!(names.contains(&"local"));
        assert!(names.contains(&"mine"));

        KiloAgent.sync_mcp(&[]).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value["mcp"].get("remote").is_none());
        assert!(value["mcp"].get("local").is_none());
        assert_eq!(value["mcp"]["mine"]["command"][0], "user-mcp");
    }

    #[test]
    fn harness_kilo_descriptor_paths() {
        let d = KiloAgent.descriptor();
        assert_eq!(d.id, "kilo");
        assert_eq!(d.display_name, "Kilo Code");
        assert!(d.supports_multi_provider);
        assert!(d.skills_dir.ends_with("skills"));
        assert!(d.primary_config_path.contains("kilo.jsonc"));
    }

    #[cfg(not(windows))]
    #[test]
    fn harness_kilo_default_config_dir_uses_xdg_path() {
        let home = temp_home("xdg");
        let _home = TempHomeGuard::set(&home);
        let _env = EnvGuard::remove(CONFIG_DIR_ENV);
        assert_eq!(kilo_config_dir(), home.join(".config/kilo"));
    }

    #[test]
    fn harness_kilo_detects_vscode_extension_without_cli() {
        let home = temp_home("extension");
        let extension = home.join(".vscode/extensions/kilocode.kilo-code-7.2.49");
        std::fs::create_dir_all(&extension).unwrap();
        assert!(extension_installed_in(&home));
        std::fs::remove_dir_all(extension).unwrap();
        assert!(!extension_installed_in(&home));
    }
}
