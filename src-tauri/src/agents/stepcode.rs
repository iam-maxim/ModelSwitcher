//! Step Code（阶跃星辰）：`~/.stepcode/models.json` + `~/.stepcode/config.toml`。
//!
//! `models.json` 用 Pi 供应商格式（`providers.<id>{baseUrl, api, apiKey, models[]}`），
//! 官方支持 `openai-completions` / `openai-responses` / `anthropic-messages` 三种 `api`。
//! 默认模型与 `enabledModels` 范围在 `config.toml` 顶层；MCP 走 `[mcp_servers.<name>]`。
//! `STEPCODE_CONFIG_DIR` 可改配置根目录。
//!
//! `enabledModels` 是 glob 范围：启动时若范围非空且默认模型不匹配任一项，则取范围首项。
//! 因此托管时把每个绑定写成精确项 `<provider>/<model>`，并记录本次写入的项，还原时只删这些。
//!
//! 与 Smallstep 的 `step` 命令同名：安装检测以 `~/.stepcode/` 目录为准，仅命令存在不算。

use crate::agents::config_io::*;
use crate::agents::{
    anthropic_endpoint_for_sub, canonical_thinking_tiers, endpoint_for_sub,
    projection_plan_for_binding, protocol_for_sub, Agent, AgentDescriptor, PlanCtx, ProjectionPlan,
    ThinkingForwardMode, ThinkingProjection,
};
use crate::model::{AgentBinding, ModelSpec, WireProtocol};
use crate::paths::{backups_dir, expand_home};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table};

pub struct StepcodeAgent;

const AGENT_ID: &str = "stepcode";
const CONFIG_DIR_ENV: &str = "STEPCODE_CONFIG_DIR";
/// 外部 JSON 注入模式：Step Code 会把模型偏好写回该 JSON 而非 `models.json`，本适配器不处理。
const CONFIG_PATH_ENV: &str = "STEPCODE_CONFIG_PATH";
const PROXY_PROVIDER: &str = "modelswitcher";
const BACKUP_KEY_MODELS: &str = "stepcode";
const BACKUP_KEY_TOML: &str = "stepcode_toml";
const MANAGED_SCOPE_FILE: &str = "enabled_models.json";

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

/// Step Code 配置根目录：`STEPCODE_CONFIG_DIR` 优先，否则 `~/.stepcode`。
pub(crate) fn stepcode_dir() -> PathBuf {
    env_non_empty(CONFIG_DIR_ENV)
        .map(|raw| expand_home(&raw))
        .unwrap_or_else(|| expand_home("~/.stepcode"))
}

fn models_path_in(dir: &Path) -> PathBuf {
    dir.join("models.json")
}

fn toml_path_in(dir: &Path) -> PathBuf {
    dir.join("config.toml")
}

/// 供 `config_io` 备份 / 托管清单使用的路径模板。
/// 真实绝对路径经 `expand_home` 透传，保证写入、备份、还原三处指向同一文件。
fn models_path_template() -> String {
    models_path_in(&stepcode_dir())
        .to_string_lossy()
        .into_owned()
}

fn toml_path_template() -> String {
    toml_path_in(&stepcode_dir()).to_string_lossy().into_owned()
}

fn dir_display() -> String {
    if env_non_empty(CONFIG_DIR_ENV).is_some() {
        stepcode_dir().to_string_lossy().into_owned()
    } else {
        "~/.stepcode".into()
    }
}

fn skills_dir() -> String {
    format!("{}/skills", dir_display())
}

fn active_bindings(ctx: &PlanCtx<'_>) -> Vec<AgentBinding> {
    ctx.ordered()
        .into_iter()
        .filter(|b| !b.sub_id.trim().is_empty() && !b.model_id.trim().is_empty())
        .collect()
}

// ---------- models.json（Pi 供应商格式） ----------

fn filter_input_modalities(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = normalize_input_modalities(raw)
        .into_iter()
        .filter(|m| m == "text" || m == "image")
        .collect();
    if out.is_empty() {
        out.push("text".to_string());
    }
    out
}

fn projection_for_binding(ctx: &PlanCtx<'_>, sub_id: &str, model_id: &str) -> ProjectionPlan {
    let binding_key = format!("{sub_id}::{model_id}");
    projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &canonical_thinking_tiers(),
        &binding_key,
        ThinkingProjection::TierValueMap,
    )
    .unwrap_or_else(ProjectionPlan::Invalid)
}

fn thinking_wire(
    tier_id: &str,
    option_id: &str,
    protocol: WireProtocol,
    route_mode: &str,
) -> Option<String> {
    let native_off = tier_id == "off" && option_id == "none";
    if route_mode == "proxy" {
        Some(tier_id.to_string())
    } else if native_off && protocol != WireProtocol::OpenAiChat {
        None
    } else {
        Some(option_id.to_string())
    }
}

fn apply_thinking_projection(
    obj: &mut Map<String, Value>,
    spec: Option<&ModelSpec>,
    effective_proto: WireProtocol,
    projection: ProjectionPlan,
    route_mode: &str,
) -> bool {
    let levels = spec
        .map(|spec| normalize_reasoning_levels(&spec.reasoning_levels))
        .unwrap_or_default();
    let has_non_off = levels.iter().any(|level| level != "none");
    let reasoning = match projection {
        ProjectionPlan::Map(entries) => {
            let mut level_map: Map<String, Value> = entries
                .iter()
                .filter_map(|entry| {
                    thinking_wire(
                        &entry.tier_id,
                        &entry.option_id,
                        effective_proto,
                        route_mode,
                    )
                    .map(|wire| (entry.tier_id.clone(), json!(wire)))
                })
                .collect();
            // Step Code inherits Pi's defaults: omitted off…high entries become visible levels.
            for tier in ["off", "minimal", "low", "medium", "high"] {
                level_map.entry(tier.to_string()).or_insert(Value::Null);
            }
            obj.insert("thinkingLevelMap".into(), Value::Object(level_map));
            true
        }
        ProjectionPlan::OffOnly => {
            obj.remove("thinkingLevelMap");
            false
        }
        ProjectionPlan::NativeFallback => {
            // Explicit omission preserves Pi's model-native level discovery.
            obj.remove("thinkingLevelMap");
            has_non_off
        }
        ProjectionPlan::Invalid(reason) => {
            crate::logger::warn(
                "modelswitcher.agents.stepcode",
                &format!("思考档位投影回退到原生档位: {reason}"),
            );
            obj.remove("thinkingLevelMap");
            has_non_off
        }
    };
    obj.insert("reasoning".into(), json!(reasoning));
    reasoning
}

/// Pi 格式的模型条目：`id` / `name` / `reasoning` / `input` / `contextWindow` / `maxTokens` / `cost` / `compat`。
fn model_entry(
    model_id: &str,
    label: &str,
    spec: Option<&ModelSpec>,
    effective_proto: WireProtocol,
    projection: ProjectionPlan,
    route_mode: &str,
) -> Value {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(model_id));
    obj.insert("name".into(), json!(label));
    let has_reasoning =
        apply_thinking_projection(&mut obj, spec, effective_proto, projection, route_mode);
    if let Some(spec) = spec {
        obj.insert(
            "input".into(),
            json!(filter_input_modalities(&spec.input_modalities)),
        );
        if spec.context_limit_k > 0 {
            obj.insert(
                "contextWindow".into(),
                json!(i64::from(spec.context_limit_k).saturating_mul(1000)),
            );
        }
        if spec.max_output_tokens_k > 0 {
            obj.insert(
                "maxTokens".into(),
                json!(i64::from(spec.max_output_tokens_k).saturating_mul(1000)),
            );
        }
        if spec.has_pricing {
            obj.insert(
                "cost".into(),
                json!({
                    "input": spec.input_cost_per_m,
                    "output": spec.output_cost_per_m,
                    "cacheRead": spec.cache_read_cost_per_m,
                    "cacheWrite": spec.cache_write_cost_per_m,
                }),
            );
        }
    }
    if has_reasoning && effective_proto == WireProtocol::OpenAiChat {
        obj.insert(
            "compat".into(),
            json!({ "supportsReasoningEffort": true, "thinkingFormat": "openai" }),
        );
    }
    Value::Object(obj)
}

struct ProviderPlan {
    key: String,
    base_url: String,
    api: &'static str,
    api_key: String,
    models: Vec<Value>,
    /// 本 provider 下每个绑定对应的 `provider/model` 精确项（供 `enabledModels`）。
    scope_items: Vec<String>,
}

/// 每个绑定解析出的 `(provider_key, model_id_for_scope, effective_proto)`。
struct ResolvedBinding {
    sub_id: String,
    model_id: String,
    scope_model: String,
    proto: WireProtocol,
}

fn resolve_bindings(ctx: &PlanCtx<'_>) -> Result<Vec<ResolvedBinding>, String> {
    let exposed = ctx.exposed_model_map();
    let mut out = Vec::new();
    for b in active_bindings(ctx) {
        let sub = ctx
            .find_sub(&b.sub_id)
            .ok_or_else(|| format!("找不到订阅 {}", b.sub_id))?;
        let proto = protocol_for_sub(Some(sub));
        let scope_model = if ctx.plan.route_mode == "proxy" {
            exposed
                .get(&(b.sub_id.clone(), b.model_id.clone()))
                .map(|v| v.exposed_id.clone())
                .unwrap_or_else(|| b.model_id.clone())
        } else {
            b.model_id.clone()
        };
        out.push(ResolvedBinding {
            sub_id: sub.id.clone(),
            model_id: b.model_id.clone(),
            scope_model,
            proto,
        });
    }
    if out.is_empty() {
        return Err("没有可写入 Step Code 的模型绑定".into());
    }
    Ok(out)
}

fn build_providers(ctx: &PlanCtx<'_>) -> Result<Vec<ProviderPlan>, String> {
    let resolved = resolve_bindings(ctx)?;
    let exposed = ctx.exposed_model_map();
    let mut plans: Vec<ProviderPlan> = Vec::new();

    if ctx.plan.route_mode == "proxy" {
        let mut models = Vec::new();
        let mut scope_items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for r in &resolved {
            if !seen.insert(r.scope_model.clone()) {
                continue;
            }
            let label = exposed
                .get(&(r.sub_id.clone(), r.model_id.clone()))
                .map(|v| v.display_name.clone())
                .unwrap_or_else(|| ctx.model_display_name(&r.sub_id, &r.model_id).to_string());
            models.push(model_entry(
                &r.scope_model,
                &label,
                ctx.find_spec(&r.sub_id, &r.model_id),
                WireProtocol::OpenAiChat,
                projection_for_binding(ctx, &r.sub_id, &r.model_id),
                &ctx.plan.route_mode,
            ));
            scope_items.push(format!("{PROXY_PROVIDER}/{}", r.scope_model));
        }
        plans.push(ProviderPlan {
            key: PROXY_PROVIDER.to_string(),
            base_url: format!(
                "http://127.0.0.1:{}/route/{}/v1",
                ctx.plan.gateway_port, AGENT_ID
            ),
            api: WireProtocol::OpenAiChat.config_key(),
            api_key: crate::gateway_auth::agent_gateway_token(),
            models,
            scope_items,
        });
        return Ok(plans);
    }

    for r in &resolved {
        let sub = ctx
            .find_sub(&r.sub_id)
            .ok_or_else(|| format!("找不到订阅 {}", r.sub_id))?;
        let label = exposed
            .get(&(r.sub_id.clone(), r.model_id.clone()))
            .map(|v| v.display_name.clone())
            .unwrap_or_else(|| ctx.model_display_name(&r.sub_id, &r.model_id).to_string());
        let entry = model_entry(
            &r.model_id,
            &label,
            ctx.find_spec(&r.sub_id, &r.model_id),
            r.proto,
            projection_for_binding(ctx, &r.sub_id, &r.model_id),
            &ctx.plan.route_mode,
        );
        if let Some(existing) = plans.iter_mut().find(|p| p.key == sub.id) {
            existing.models.push(entry);
            existing
                .scope_items
                .push(format!("{}/{}", sub.id, r.model_id));
            continue;
        }
        let base_url = if r.proto == WireProtocol::Anthropic {
            anthropic_endpoint_for_sub(Some(sub))
        } else {
            endpoint_for_sub(sub, r.proto)
        };
        plans.push(ProviderPlan {
            key: sub.id.clone(),
            base_url,
            api: r.proto.config_key(),
            api_key: if sub.api_key.is_empty() {
                "sk-••••".into()
            } else {
                sub.api_key.clone()
            },
            models: vec![entry],
            scope_items: vec![format!("{}/{}", sub.id, r.model_id)],
        });
    }
    Ok(plans)
}

/// 默认 `provider/model`；默认绑定为空时取首个有效绑定。
fn resolve_default(ctx: &PlanCtx<'_>) -> Result<(String, String), String> {
    let resolved = resolve_bindings(ctx)?;
    let pick = |r: &ResolvedBinding| -> (String, String) {
        if ctx.plan.route_mode == "proxy" {
            (PROXY_PROVIDER.to_string(), r.scope_model.clone())
        } else {
            (r.sub_id.clone(), r.model_id.clone())
        }
    };
    if !ctx.plan.default_binding.model_id.trim().is_empty() {
        for r in &resolved {
            if r.sub_id == ctx.plan.default_binding.sub_id
                && r.model_id == ctx.plan.default_binding.model_id
            {
                return Ok(pick(r));
            }
        }
    }
    resolved
        .first()
        .map(pick)
        .ok_or_else(|| "没有可写入 Step Code 的模型绑定".to_string())
}

fn apply_models_json(
    root: &jsonc_parser::cst::CstRootNode,
    plans: &[ProviderPlan],
    previous: &[String],
) {
    let obj = root.object_value_or_set();
    let providers = obj.object_value_or_set("providers");
    let current: std::collections::HashSet<&str> = plans.iter().map(|p| p.key.as_str()).collect();
    for plan in plans {
        let entry = json!({
            "baseUrl": plan.base_url,
            "api": plan.api,
            "apiKey": plan.api_key,
            "models": plan.models,
        });
        cst_set_prop(&providers, &plan.key, &entry);
    }
    for key in previous {
        if !current.contains(key.as_str()) {
            cst_remove_prop(&providers, key);
        }
    }
}

// ---------- enabledModels 托管清单 ----------

fn managed_scope_path() -> PathBuf {
    backups_dir().join(AGENT_ID).join(MANAGED_SCOPE_FILE)
}

fn read_managed_scope() -> Vec<String> {
    let path = managed_scope_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return vec![];
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

fn write_managed_scope(items: &[String]) {
    let path = managed_scope_path();
    if let Some(parent) = path.parent() {
        let _ = crate::util::ensure_private_dir(parent);
    }
    let body = serde_json::to_string_pretty(items).unwrap_or_else(|_| "[]".into());
    let _ = crate::util::write_atomic_private(&path, body.as_bytes());
}

fn clear_managed_scope() {
    let _ = fs::remove_file(managed_scope_path());
}

// ---------- config.toml ----------

fn parse_toml(existing: &str) -> Result<DocumentMut, String> {
    if existing.trim().is_empty() {
        return Ok(DocumentMut::new());
    }
    existing
        .parse::<DocumentMut>()
        .map_err(|e| format!("config.toml 解析失败：{}", e))
}

fn set_toml_string_array(root: &mut Table, key: &str, items: &[String]) {
    let arr = toml_edit::Array::from_iter(items.iter().map(|s| toml_edit::Value::from(s.as_str())));
    root.insert(key, Item::Value(toml_edit::Value::Array(arr)));
}

/// `enabledModels` 为 glob 范围。托管时：先删上次写入的精确项，再把本次精确项追加到末尾；
/// 若存在通配项（含 `*`），精确项仍在范围内，不冲突。
fn apply_toml(
    root: &mut Table,
    default: &(String, String),
    scope_items: &[String],
    previous_scope: &[String],
) {
    root.insert("defaultProvider", toml_edit::value(default.0.as_str()));
    root.insert("defaultModel", toml_edit::value(default.1.as_str()));

    let existing = toml_string_array_from(root, "enabledModels");
    let kept: Vec<String> = existing
        .into_iter()
        .filter(|item| !previous_scope.contains(item) && !scope_items.contains(item))
        .collect();
    let mut merged = kept;
    merged.extend(scope_items.iter().cloned());
    set_toml_string_array(root, "enabledModels", &merged);
}

fn toml_string_array_from(root: &Table, key: &str) -> Vec<String> {
    root.get(key)
        .and_then(|item| item.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
fn toml_string_array(doc: &DocumentMut, key: &str) -> Vec<String> {
    toml_string_array_from(doc.as_table(), key)
}

fn render(ctx: &PlanCtx<'_>, mcp_servers: &[Value]) -> Result<(String, String), String> {
    guard_external_config()?;
    let dir = stepcode_dir();
    let models_real = models_path_in(&dir);
    let models_root = read_jsonc_cst_strict(&models_real)
        .unwrap_or_else(|_| parse_jsonc_cst("{}\n").expect("empty jsonc"));
    let previous_models = read_managed_provider_keys(AGENT_ID);
    let plans = build_providers(ctx)?;
    apply_models_json(&models_root, &plans, &previous_models);
    let models_text = cst_to_string_trailing_nl(&models_root);

    let toml_real = toml_path_in(&dir);
    let existing_toml = match fs::read_to_string(&toml_real) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(format!(
                "读取 Step Code config.toml 失败：{} ({})",
                toml_real.display(),
                e
            ))
        }
    };
    let mut doc = parse_toml(&existing_toml)?;
    let default = resolve_default(ctx)?;
    let scope_items: Vec<String> = plans.iter().flat_map(|p| p.scope_items.clone()).collect();
    let previous_scope = read_managed_scope();
    apply_toml(doc.as_table_mut(), &default, &scope_items, &previous_scope);

    // 模型同步不能顺带删除已有 MCP：只有显式 MCP 同步/预览才合并托管条目。
    let toml_text = if mcp_servers.is_empty() {
        doc.to_string()
    } else {
        merge_mcp_servers_into_toml(
            AGENT_ID,
            &toml_path_template(),
            &doc.to_string(),
            mcp_servers,
        )?
        .text
    };
    Ok((models_text, toml_text))
}

fn guard_external_config() -> Result<(), String> {
    if env_non_empty(CONFIG_PATH_ENV).is_some() {
        return Err(format!(
            "检测到 `{CONFIG_PATH_ENV}`：Step Code 处于外部 JSON 注入模式，模型偏好会写回该 JSON 而非 `~/.stepcode/models.json`。请取消该环境变量后再由 ModelSwitcher 接管。"
        ));
    }
    Ok(())
}

/// 无备份时按托管规则剥离 TOML：删托管 `enabledModels` 项；默认模型指向托管 provider 时删两键。
fn strip_toml_managed(
    text: &str,
    managed_providers: &[String],
    previous_scope: &[String],
) -> String {
    let Ok(mut doc) = text.parse::<DocumentMut>() else {
        return text.to_string();
    };
    let root = doc.as_table_mut();
    let current = root
        .get("defaultProvider")
        .and_then(|item| item.as_str())
        .unwrap_or("");
    if managed_providers.iter().any(|k| k == current) {
        root.remove("defaultProvider");
        root.remove("defaultModel");
    }
    let existing = toml_string_array_from(root, "enabledModels");
    let kept: Vec<String> = existing
        .into_iter()
        .filter(|item| !previous_scope.contains(item))
        .collect();
    if kept.is_empty() {
        root.remove("enabledModels");
    } else {
        set_toml_string_array(root, "enabledModels", &kept);
    }
    doc.to_string()
}

fn reset_stepcode_in(dir: &Path, backup_root: &Path) -> Result<String, String> {
    let models = models_path_in(dir);
    if models.is_file() {
        atomic_replace(&models, "{\n  \"providers\": {}\n}\n")?;
    }
    // 先按托管清单清掉 MCP 条目与 owned 记录，再把文件重置为空。
    let toml = toml_path_in(dir);
    if toml.is_file() {
        let text = fs::read_to_string(&toml).unwrap_or_default();
        let _ = remove_owned_mcp_servers_from_toml(AGENT_ID, &toml_path_template(), &text);
        atomic_replace(&toml, "")?;
    } else {
        let _ = remove_owned_mcp_servers_from_toml(AGENT_ID, &toml_path_template(), "");
    }
    clear_managed_provider_keys_in(backup_root, AGENT_ID);
    clear_managed_scope();
    clear_agent_backups_in(backup_root, &[BACKUP_KEY_MODELS, BACKUP_KEY_TOML]);
    Ok("已重置 Step Code 的 ModelSwitcher 配置".into())
}

impl Agent for StepcodeAgent {
    fn id(&self) -> &str {
        AGENT_ID
    }

    fn icon_file(&self) -> &str {
        // Step Code 与 StepFun 同一厂商品牌，复用已注册的官方标志。
        "stepfun-color.svg"
    }

    fn is_installed(&self) -> bool {
        stepcode_dir().is_dir()
    }

    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor {
            id: AGENT_ID.into(),
            display_name: "Step Code".into(),
            icon_glyph: "⬢".into(),
            supports_multi_provider: true,
            primary_config_path: format!("{}/models.json", dir_display()),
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
        render(ctx, &[])
            .map(|(models, _)| models)
            .unwrap_or_else(|err| err)
    }

    fn preview_config_with_mcp(&self, ctx: &PlanCtx<'_>, mcp_servers: &[Value]) -> String {
        render(ctx, mcp_servers)
            .map(|(models, _)| models)
            .unwrap_or_else(|err| err)
    }

    fn setup(&self, ctx: &PlanCtx<'_>) -> Result<String, String> {
        let (models_text, toml_text) = render(ctx, &[])?;
        let managed_models = managed_provider_keys_for(ctx);
        let scope = scope_items_for(ctx);

        atomic_write_private(BACKUP_KEY_MODELS, &models_path_template(), &models_text)?;
        atomic_write_private(BACKUP_KEY_TOML, &toml_path_template(), &toml_text)?;
        record_managed_provider_keys(AGENT_ID, &managed_models);
        write_managed_scope(&scope);
        Ok(format!(
            "已写入 {} 与 {}",
            models_path_in(&stepcode_dir()).display(),
            toml_path_in(&stepcode_dir()).display()
        ))
    }

    fn restore(&self) -> Result<(), String> {
        let dir = stepcode_dir();
        let models_path = models_path_in(&dir);
        let toml_path = toml_path_in(&dir);
        let mut managed = read_managed_provider_keys(AGENT_ID);
        if !managed.iter().any(|k| k == PROXY_PROVIDER) {
            managed.push(PROXY_PROVIDER.to_string());
        }
        let previous_scope = read_managed_scope();

        if backup_file_path(BACKUP_KEY_TOML, &toml_path).exists() {
            restore_backup(BACKUP_KEY_TOML, &toml_path_template())?;
        } else if toml_path.exists() {
            let text = fs::read_to_string(&toml_path).map_err(|e| {
                format!(
                    "读取 Step Code config.toml 失败：{} ({})",
                    toml_path.display(),
                    e
                )
            })?;
            let cleaned =
                remove_owned_mcp_servers_from_toml(AGENT_ID, &toml_path_template(), &text);
            let cleaned = strip_toml_managed(&cleaned, &managed, &previous_scope);
            atomic_replace(&toml_path, &cleaned)?;
        }

        if backup_file_path(BACKUP_KEY_MODELS, &models_path).exists() {
            restore_backup(BACKUP_KEY_MODELS, &models_path_template())?;
        } else if models_path.exists() {
            let root = read_jsonc_cst_strict(&models_path)?;
            if let Some(providers) = root
                .object_value()
                .and_then(|o| o.object_value("providers"))
            {
                let mut removed = false;
                for key in &managed {
                    removed |= cst_remove_prop(&providers, key);
                }
                if removed {
                    atomic_replace(&models_path, &cst_to_string_trailing_nl(&root))?;
                }
            }
        }
        clear_managed_provider_keys(AGENT_ID);
        clear_managed_scope();
        Ok(())
    }

    fn sync_mcp(&self, servers: &[Value]) -> Result<(), String> {
        let toml_path = toml_path_in(&stepcode_dir());
        let existing = match fs::read_to_string(&toml_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                return Err(format!(
                    "读取 Step Code config.toml 失败：{} ({})",
                    toml_path.display(),
                    e
                ))
            }
        };
        let merged =
            merge_mcp_servers_into_toml(AGENT_ID, &toml_path_template(), &existing, servers)?;
        atomic_write_private(BACKUP_KEY_TOML, &toml_path_template(), &merged.text)?;
        record_mcp_owned_entries_in_file(AGENT_ID, &toml_path_template(), &merged.owned);
        Ok(())
    }

    fn scan_mcp(&self) -> Vec<Value> {
        let text = fs::read_to_string(toml_path_in(&stepcode_dir())).unwrap_or_default();
        scan_toml_mcp(&text)
    }

    fn reset_to_factory_default(&self) -> Result<String, String> {
        reset_stepcode_in(&stepcode_dir(), &backups_dir())
    }
}

fn managed_provider_keys_for(ctx: &PlanCtx<'_>) -> Vec<String> {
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

fn scope_items_for(ctx: &PlanCtx<'_>) -> Vec<String> {
    build_providers(ctx)
        .map(|plans| plans.iter().flat_map(|p| p.scope_items.clone()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentConfigPlan, SubscriptionAccount};
    use crate::tests::{PlanCtxHelper, TempHomeGuard};

    fn temp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "modelswitcher-stepcode-{name}-{}-{}",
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

    fn sub_with_levels(id: &str, protocol: &str, levels: &[&str]) -> SubscriptionAccount {
        let mut sub = sub(id, protocol, "https://one.example/v1", "sk-one", "m-one");
        sub.models[0].reasoning_levels = levels.iter().map(|level| level.to_string()).collect();
        sub
    }

    fn single_binding_plan(mode: &str) -> AgentConfigPlan {
        let binding = AgentBinding {
            sub_id: "one".into(),
            model_id: "m-one".into(),
        };
        plan(mode, vec![binding.clone()], binding)
    }

    fn render_single_model(plan: &AgentConfigPlan, subs: &[SubscriptionAccount]) -> Value {
        let ctx = PlanCtx {
            plan,
            subscriptions: subs,
        };
        build_providers(&ctx).unwrap()[0].models[0].clone()
    }

    #[test]
    fn thinking_projection_is_tier_value_map() {
        assert_eq!(
            StepcodeAgent.thinking_projection(),
            ThinkingProjection::TierValueMap
        );
    }

    #[test]
    fn thinking_projection_one_to_one_has_explicit_nulls_and_omitted_extras() {
        let subs = vec![sub_with_levels(
            "one",
            "openai-completions",
            &["none", "low", "high", "max"],
        )];
        let plan = single_binding_plan("direct");
        let model = render_single_model(&plan, &subs);

        assert_eq!(model["reasoning"], true);
        assert_eq!(
            model["thinkingLevelMap"],
            json!({
                "off": "none",
                "minimal": null,
                "low": "low",
                "medium": null,
                "high": "high",
                "max": "max"
            })
        );
        assert!(model["thinkingLevelMap"].get("xhigh").is_none());
    }

    #[test]
    fn thinking_projection_partial_mapping_nulls_every_unconnected_default_tier() {
        let subs = vec![sub_with_levels(
            "one",
            "openai-completions",
            &["none", "low", "high", "max"],
        )];
        let mut plan = single_binding_plan("direct");
        plan.thinking_auto_map = false;
        plan.thinking_level_mappings.insert(
            "one::m-one".into(),
            [("high".into(), "max".into())].into_iter().collect(),
        );
        let model = render_single_model(&plan, &subs);

        assert_eq!(
            model["thinkingLevelMap"],
            json!({
                "off": null,
                "minimal": null,
                "low": null,
                "medium": null,
                "high": "max"
            })
        );
        assert!(model["thinkingLevelMap"].get("xhigh").is_none());
        assert!(model["thinkingLevelMap"].get("max").is_none());
    }

    #[test]
    fn thinking_projection_off_only_disables_reasoning_and_map() {
        for levels in [vec![], vec!["none"]] {
            let subs = vec![sub_with_levels("one", "openai-completions", &levels)];
            let mut plan = single_binding_plan("direct");
            plan.thinking_auto_map = false;
            let model = render_single_model(&plan, &subs);

            assert_eq!(model["reasoning"], false);
            assert!(model.get("thinkingLevelMap").is_none());
            assert!(model.get("compat").is_none());
        }
    }

    #[test]
    fn thinking_projection_native_fallback_preserves_native_levels() {
        let subs = vec![sub_with_levels(
            "one",
            "openai-completions",
            &["low", "high"],
        )];
        let mut plan = single_binding_plan("direct");
        plan.thinking_auto_map = false;
        let model = render_single_model(&plan, &subs);

        assert_eq!(model["reasoning"], true);
        assert!(model.get("thinkingLevelMap").is_none());
        assert_eq!(model["compat"]["supportsReasoningEffort"], true);

        let no_reasoning = ModelSpec::new("plain", 100, 10, &["text"], &["none"]);
        let model = model_entry(
            "plain",
            "Plain",
            Some(&no_reasoning),
            WireProtocol::OpenAiChat,
            ProjectionPlan::NativeFallback,
            "direct",
        );
        assert_eq!(model["reasoning"], false);
        assert!(model.get("thinkingLevelMap").is_none());
        assert!(model.get("compat").is_none());
    }

    #[test]
    fn thinking_projection_invalid_mapping_falls_back_to_native() {
        let subs = vec![sub_with_levels(
            "one",
            "openai-completions",
            &["low", "high"],
        )];
        let mut plan = single_binding_plan("direct");
        plan.thinking_auto_map = false;
        plan.thinking_level_mappings.insert(
            "one::m-one".into(),
            [("off".into(), "low".into())].into_iter().collect(),
        );
        let model = render_single_model(&plan, &subs);

        assert_eq!(model["reasoning"], true);
        assert!(model.get("thinkingLevelMap").is_none());
        assert_eq!(model["compat"]["supportsReasoningEffort"], true);
    }

    #[test]
    fn thinking_projection_proxy_writes_tier_identity() {
        let subs = vec![sub_with_levels(
            "one",
            "openai-completions",
            &["none", "low", "high", "max"],
        )];
        let mut plan = single_binding_plan("proxy");
        plan.thinking_auto_map = false;
        plan.thinking_level_mappings.insert(
            "one::m-one".into(),
            [
                ("off".into(), "none".into()),
                ("low".into(), "max".into()),
                ("high".into(), "none".into()),
            ]
            .into_iter()
            .collect(),
        );
        let model = render_single_model(&plan, &subs);

        assert_eq!(
            model["thinkingLevelMap"],
            json!({
                "off": "off",
                "minimal": null,
                "low": "low",
                "medium": null,
                "high": "high"
            })
        );
    }

    #[test]
    fn thinking_projection_none_close_follows_protocol_and_non_off_none_stays_string() {
        for (protocol, expected_off) in [
            ("openai-completions", json!("none")),
            ("openai-responses", Value::Null),
            ("anthropic", Value::Null),
        ] {
            let subs = vec![sub_with_levels("one", protocol, &["none", "high"])];
            let mut plan = single_binding_plan("direct");
            plan.thinking_auto_map = false;
            plan.thinking_level_mappings.insert(
                "one::m-one".into(),
                [
                    ("off".into(), "none".into()),
                    ("high".into(), "none".into()),
                ]
                .into_iter()
                .collect(),
            );
            let model = render_single_model(&plan, &subs);

            assert_eq!(model["thinkingLevelMap"]["off"], expected_off);
            assert_eq!(model["thinkingLevelMap"]["high"], "none");
        }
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

    fn setup_env(name: &str) -> (PathBuf, TempHomeGuard, EnvGuard) {
        let home = temp_home(name);
        let dir = home.join(".stepcode");
        std::fs::create_dir_all(&dir).unwrap();
        let home_guard = TempHomeGuard::set(&home);
        let env = EnvGuard::remove(CONFIG_DIR_ENV);
        (dir, home_guard, env)
    }

    #[test]
    fn harness_stepcode_proxy_writes_both_files_and_scope() {
        let (_dir, _home, _env) = setup_env("proxy");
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
        StepcodeAgent.setup(&ctx).unwrap();

        let models: Value =
            serde_json::from_str(&fs::read_to_string(models_path_in(&stepcode_dir())).unwrap())
                .unwrap();
        let provider = &models["providers"]["modelswitcher"];
        assert_eq!(
            provider["baseUrl"],
            "http://127.0.0.1:18080/route/stepcode/v1"
        );
        assert_eq!(provider["api"], "openai-completions");
        assert_eq!(
            provider["apiKey"],
            crate::gateway_auth::agent_gateway_token()
        );
        assert_eq!(provider["models"][0]["id"], "m-one");
        assert_eq!(provider["models"][0]["reasoning"], true);
        assert_eq!(provider["models"][0]["contextWindow"], 128_000);
        assert_eq!(provider["models"][0]["thinkingLevelMap"]["low"], "low");
        assert!(provider["models"][0]["thinkingLevelMap"]["medium"].is_null());
        assert!(provider["models"][0]["thinkingLevelMap"]
            .get("xhigh")
            .is_none());

        let toml = fs::read_to_string(toml_path_in(&stepcode_dir())).unwrap();
        let doc: DocumentMut = toml.parse().unwrap();
        assert_eq!(
            doc.get("defaultProvider").and_then(|i| i.as_str()),
            Some("modelswitcher")
        );
        assert_eq!(
            doc.get("defaultModel").and_then(|i| i.as_str()),
            Some("m-one")
        );
        let scope = toml_string_array(&doc, "enabledModels");
        assert_eq!(scope, vec!["modelswitcher/m-one".to_string()]);
        assert!(StepcodeAgent.is_installed());
    }

    #[test]
    fn harness_stepcode_direct_writes_per_subscription_and_keeps_user_toml() {
        let (dir, _home, _env) = setup_env("direct");
        fs::write(
            toml_path_in(&dir),
            "# user comment\ntheme = \"step-blue\"\npermissionPreset = \"ask\"\nenabledModels = [\"claude-*\", \"user/model\"]\n",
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
        StepcodeAgent.setup(&ctx).unwrap();

        let models: Value =
            serde_json::from_str(&fs::read_to_string(models_path_in(&dir)).unwrap()).unwrap();
        assert_eq!(models["providers"]["chat"]["api"], "openai-completions");
        assert_eq!(models["providers"]["chat"]["apiKey"], "sk-chat");
        assert_eq!(models["providers"]["anth"]["api"], "anthropic-messages");
        assert_eq!(
            models["providers"]["anth"]["baseUrl"],
            "https://anth.example"
        );
        assert!(models["providers"].get("modelswitcher").is_none());
        assert!(models["providers"]["anth"]["models"][0]["thinkingLevelMap"]["off"].is_null());

        let toml = fs::read_to_string(toml_path_in(&dir)).unwrap();
        assert!(toml.starts_with("# user comment"), "comment preserved");
        let doc: DocumentMut = toml.parse().unwrap();
        assert_eq!(doc.get("theme").and_then(|i| i.as_str()), Some("step-blue"));
        assert_eq!(
            doc.get("permissionPreset").and_then(|i| i.as_str()),
            Some("ask")
        );
        assert_eq!(
            doc.get("defaultProvider").and_then(|i| i.as_str()),
            Some("anth")
        );
        assert_eq!(
            doc.get("defaultModel").and_then(|i| i.as_str()),
            Some("claude-a")
        );
        let scope = toml_string_array(&doc, "enabledModels");
        assert_eq!(
            scope,
            vec![
                "claude-*".to_string(),
                "user/model".to_string(),
                "chat/gpt-a".to_string(),
                "anth/claude-a".to_string(),
            ]
        );

        StepcodeAgent.restore().unwrap();
        let restored_toml = fs::read_to_string(toml_path_in(&dir)).unwrap();
        let doc: DocumentMut = restored_toml.parse().unwrap();
        assert!(doc.get("defaultProvider").is_none());
        assert_eq!(
            toml_string_array(&doc, "enabledModels"),
            vec!["claude-*".to_string(), "user/model".to_string()]
        );
        let restored_models: Value =
            serde_json::from_str(&fs::read_to_string(models_path_in(&dir)).unwrap()).unwrap();
        assert!(restored_models["providers"].get("chat").is_none());
        assert!(restored_models["providers"].get("anth").is_none());
    }

    #[test]
    fn harness_stepcode_mcp_round_trips_in_toml() {
        let (dir, _home, _env) = setup_env("mcp");
        fs::write(
            toml_path_in(&dir),
            "[mcp_servers.mine]\ncommand = \"user-mcp\"\nargs = []\n",
        )
        .unwrap();
        StepcodeAgent
            .sync_mcp(&[
                json!({"name": "remote", "transport": "https://mcp.example/rpc", "headers": {"Authorization": "Bearer t"}}),
                json!({"name": "local", "transport": "uvx tool", "env": {"FOO": "bar"}}),
            ])
            .unwrap();
        let toml = fs::read_to_string(toml_path_in(&dir)).unwrap();
        let doc: DocumentMut = toml.parse().unwrap();
        assert_eq!(
            doc.get("mcp_servers")
                .and_then(|m| m.get("mine"))
                .and_then(|m| m.get("command"))
                .and_then(|i| i.as_str()),
            Some("user-mcp")
        );
        assert_eq!(
            doc.get("mcp_servers")
                .and_then(|m| m.get("local"))
                .and_then(|m| m.get("command"))
                .and_then(|i| i.as_str()),
            Some("uvx")
        );
        assert_eq!(
            doc.get("mcp_servers")
                .and_then(|m| m.get("remote"))
                .and_then(|m| m.get("url"))
                .and_then(|i| i.as_str()),
            Some("https://mcp.example/rpc")
        );
        let names: Vec<String> = StepcodeAgent
            .scan_mcp()
            .iter()
            .filter_map(|s| s["name"].as_str().map(|s| s.to_string()))
            .collect();
        assert!(names.contains(&"mine".to_string()));
        assert!(names.contains(&"remote".to_string()));
        assert!(names.contains(&"local".to_string()));

        StepcodeAgent.sync_mcp(&[]).unwrap();
        let toml = fs::read_to_string(toml_path_in(&dir)).unwrap();
        let doc: DocumentMut = toml.parse().unwrap();
        assert!(doc
            .get("mcp_servers")
            .and_then(|m| m.get("remote"))
            .is_none());
        assert!(doc
            .get("mcp_servers")
            .and_then(|m| m.get("local"))
            .is_none());
        assert!(doc.get("mcp_servers").and_then(|m| m.get("mine")).is_some());
    }

    #[test]
    fn harness_stepcode_external_config_guard() {
        let (_dir, _home, _env) = setup_env("guard");
        let _path_env = EnvGuard::set(CONFIG_PATH_ENV, std::path::Path::new("/tmp/external.json"));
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
        let err = StepcodeAgent.setup(&ctx).unwrap_err();
        assert!(err.contains(CONFIG_PATH_ENV));
    }

    #[test]
    fn harness_stepcode_model_setup_preserves_managed_mcp() {
        let (dir, _home, _env) = setup_env("preserve-mcp");
        StepcodeAgent
            .sync_mcp(&[json!({
                "name": "keep",
                "transport": "uvx keep-mcp",
                "env": {"FOO": "bar"}
            })])
            .unwrap();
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
        StepcodeAgent.setup(&ctx).unwrap();

        let toml = fs::read_to_string(toml_path_in(&dir)).unwrap();
        let doc: DocumentMut = toml.parse().unwrap();
        assert_eq!(
            doc.get("mcp_servers")
                .and_then(|m| m.get("keep"))
                .and_then(|m| m.get("command"))
                .and_then(|i| i.as_str()),
            Some("uvx")
        );
    }

    #[test]
    fn harness_stepcode_installed_requires_directory() {
        let (dir, _home, _env) = setup_env("install");
        assert!(StepcodeAgent.is_installed());
        // 同一 HOME 下移除目录即判未安装；`TempHomeGuard` 持全局锁，不能在同一测试里二次 set。
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!StepcodeAgent.is_installed());
    }
}
