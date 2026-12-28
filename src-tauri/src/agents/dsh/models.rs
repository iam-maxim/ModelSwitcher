//! Model & `@deepseek-ai/dsh-llm-pi-ai/provider` row builder for DSH.

use std::collections::{BTreeMap, HashMap, HashSet};
use yaml_edit::{Mapping, Sequence};

use super::credentials::{GATEWAY_API_KEY_ENV, MANAGED_CRED_PREFIX};
use super::patch::serialize_insert_block;
use crate::agents::config_io::{normalize_input_modalities, normalize_reasoning_levels};
use crate::agents::{
    anthropic_endpoint_for_sub, endpoint_for_sub, projection_plan_for_binding, ExposedBindingInfo,
    PlanCtx, ProjectionPlan, ThinkingProjection,
};
use crate::model::{AgentBinding, ModelSpec, SubscriptionAccount, WireProtocol};

pub(crate) struct BuiltModelsPlan {
    pub block_yaml: String,
    pub managed_creds: BTreeMap<String, String>,
    pub default_pair: Option<(String, String)>,
    pub default_supported_tiers: Option<HashSet<String>>,
}

fn projected_tier_ids(ctx: &PlanCtx<'_>, binding: &AgentBinding) -> HashSet<String> {
    let key = format!("{}::{}", binding.sub_id, binding.model_id);
    match projection_plan_for_binding(
        ctx.plan,
        ctx.subscriptions,
        &crate::agents::canonical_thinking_tiers(),
        &key,
        ThinkingProjection::TierValueMap,
    ) {
        Ok(ProjectionPlan::Map(entries)) => {
            entries.into_iter().map(|entry| entry.tier_id).collect()
        }
        Ok(ProjectionPlan::OffOnly) => HashSet::from(["off".to_string()]),
        Ok(ProjectionPlan::NativeFallback) | Ok(ProjectionPlan::Invalid(_)) | Err(_) => ctx
            .find_spec(&binding.sub_id, &binding.model_id)
            .map(|spec| {
                normalize_reasoning_levels(&spec.reasoning_levels)
                    .into_iter()
                    .map(|level| {
                        if level == "none" {
                            "off".to_string()
                        } else {
                            level
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn resolve_sub_protocol(sub: Option<&SubscriptionAccount>) -> WireProtocol {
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
}

fn filter_dsh_modalities(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = normalize_input_modalities(raw)
        .into_iter()
        .filter(|m| m == "text" || m == "image")
        .collect();
    if out.is_empty() {
        out.push("text".to_string());
    }
    out
}

fn sanitize_route_slug(raw: &str, used: &mut HashSet<String>) -> String {
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch);
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
    }
    while base.ends_with('-') {
        base.pop();
    }
    if base.is_empty() {
        base.push_str("sub");
    }
    if used.insert(base.clone()) {
        return base;
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{}-{}", base, idx);
        if used.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

fn route_slug_to_env_ref(slug: &str) -> String {
    format!(
        "{}{}_API_KEY",
        MANAGED_CRED_PREFIX,
        slug.replace('-', "_").to_ascii_uppercase()
    )
}

fn dsh_model_value(
    model_id: &str,
    label: &str,
    spec: Option<&ModelSpec>,
    effective_proto: WireProtocol,
    projection: ProjectionPlan,
    route_mode: &str,
) -> Mapping {
    let mut model = Mapping::new();
    model.set("id", model_id);
    if !label.trim().is_empty() {
        model.set("name", label);
    }
    if let Some(spec) = spec {
        if spec.context_limit_k > 0 {
            model.set("contextWindow", i64::from(spec.context_limit_k) * 1000);
        }
        if spec.max_output_tokens_k > 0 {
            model.set("maxTokens", i64::from(spec.max_output_tokens_k) * 1000);
        }
        let modalities = filter_dsh_modalities(&spec.input_modalities);
        let input_seq = Sequence::new();
        for m in &modalities {
            input_seq.push(m.as_str());
        }
        model.set("input", input_seq);

        match projection {
            ProjectionPlan::Map(entries) => {
                let efforts = Mapping::new();
                let mut has_non_off = false;
                for entry in entries {
                    if entry.tier_id != "off" {
                        has_non_off = true;
                    }
                    efforts.set(
                        entry.tier_id.as_str(),
                        dsh_wire(
                            &entry.tier_id,
                            &entry.option_id,
                            effective_proto,
                            route_mode,
                        ),
                    );
                }
                if has_non_off {
                    model.set("reasoningEfforts", efforts);
                    if effective_proto == WireProtocol::OpenAiChat {
                        let compat = Mapping::new();
                        compat.set("supportsReasoningEffort", true);
                        compat.set("thinkingFormat", "openai");
                        model.set("compat", compat);
                    }
                }
            }
            ProjectionPlan::OffOnly => {
                model.set("reasoningEfforts", false);
            }
            ProjectionPlan::NativeFallback => {
                write_native_dsh_efforts(&mut model, spec, effective_proto);
            }
            ProjectionPlan::Invalid(reason) => {
                crate::logger::warn(
                    "modelswitcher.agents.dsh",
                    &format!("思考档位投影回退到原生档位: {}", reason),
                );
                write_native_dsh_efforts(&mut model, spec, effective_proto);
            }
        }
    }
    model
}

fn dsh_wire(
    tier_id: &str,
    option_id: &str,
    protocol: WireProtocol,
    route_mode: &str,
) -> Option<String> {
    let native_off = tier_id == "off" && option_id == "none";
    if route_mode == "proxy" {
        if native_off && protocol != WireProtocol::OpenAiChat {
            None
        } else {
            Some(tier_id.to_string())
        }
    } else if native_off && protocol != WireProtocol::OpenAiChat {
        None
    } else {
        Some(option_id.to_string())
    }
}

fn write_native_dsh_efforts(model: &mut Mapping, spec: &ModelSpec, protocol: WireProtocol) {
    let levels = normalize_reasoning_levels(&spec.reasoning_levels);
    let has_non_off = levels.iter().any(|level| level != "none");
    if !has_non_off {
        model.set("reasoningEfforts", false);
        return;
    }
    let efforts = Mapping::new();
    for level in levels {
        if level == "none" {
            efforts.set("off", dsh_wire("off", "none", protocol, "direct"));
        } else {
            efforts.set(level.as_str(), level.as_str());
        }
    }
    model.set("reasoningEfforts", efforts);
    if protocol == WireProtocol::OpenAiChat {
        let compat = Mapping::new();
        compat.set("supportsReasoningEffort", true);
        compat.set("thinkingFormat", "openai");
        model.set("compat", compat);
    }
}

fn proxy_route_identity(
    proto: WireProtocol,
    multi_proto: bool,
) -> (&'static str, &'static str, &'static str) {
    if !multi_proto {
        return ("modelswitcher", "modelswitcher-llm-pi-ai", "ModelSwitcher");
    }
    match proto {
        WireProtocol::OpenAiChat => ("modelswitcher", "modelswitcher-llm-pi-ai", "ModelSwitcher"),
        WireProtocol::OpenAiResponses => (
            "modelswitcher-responses",
            "modelswitcher-llm-pi-ai-responses",
            "ModelSwitcher (Responses)",
        ),
        WireProtocol::Anthropic => (
            "modelswitcher-anthropic",
            "modelswitcher-llm-pi-ai-anthropic",
            "ModelSwitcher (Anthropic)",
        ),
    }
}

fn build_provider_row(
    row_id: &str,
    provider_key: &str,
    display_name: &str,
    api_key_env: Option<&str>,
    api: &str,
    base_url: &str,
    models: Vec<Mapping>,
) -> Mapping {
    let cfg = Mapping::new();
    cfg.set("provider", provider_key);
    cfg.set("displayName", display_name);
    if let Some(env_ref) = api_key_env.filter(|s| !s.is_empty()) {
        cfg.set("apiKeyEnv", env_ref);
    }
    cfg.set("api", api);
    cfg.set("baseURL", base_url);
    let models_seq = Sequence::new();
    for m in models {
        models_seq.push(m);
    }
    cfg.set("models", models_seq);

    let row = Mapping::new();
    row.set("id", row_id);
    row.set("name", "@deepseek-ai/dsh-llm-pi-ai/provider");
    row.set("config", cfg);
    row
}

fn build_dsh_models(
    ctx: &PlanCtx<'_>,
    bindings: &[AgentBinding],
    effective_proto: WireProtocol,
    exposed_map: &HashMap<(String, String), ExposedBindingInfo>,
) -> Vec<Mapping> {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for b in bindings {
        let info = exposed_map.get(&(b.sub_id.clone(), b.model_id.clone()));
        let exposed_id = info
            .map(|v| v.exposed_id.as_str())
            .unwrap_or(b.model_id.as_str());
        if !seen.insert(exposed_id.to_string()) {
            continue;
        }
        let spec = ctx.find_spec(&b.sub_id, &b.model_id);
        let label = info
            .map(|v| v.display_name.as_str())
            .unwrap_or_else(|| ctx.model_display_name(&b.sub_id, &b.model_id));
        let binding_key = format!("{}::{}", b.sub_id, b.model_id);
        let projection = projection_plan_for_binding(
            ctx.plan,
            ctx.subscriptions,
            &crate::agents::canonical_thinking_tiers(),
            &binding_key,
            ThinkingProjection::TierValueMap,
        )
        .unwrap_or_else(ProjectionPlan::Invalid);
        models.push(dsh_model_value(
            exposed_id,
            label,
            spec,
            effective_proto,
            projection,
            &ctx.plan.route_mode,
        ));
    }
    models
}

pub(crate) fn build_models_plan(ctx: &PlanCtx<'_>) -> BuiltModelsPlan {
    let plan = ctx.plan;
    let ordered: Vec<AgentBinding> = ctx
        .ordered()
        .into_iter()
        .filter(|b| !b.model_id.trim().is_empty())
        .collect();
    if ordered.is_empty() {
        return BuiltModelsPlan {
            block_yaml: String::new(),
            managed_creds: BTreeMap::new(),
            default_pair: None,
            default_supported_tiers: None,
        };
    }

    let exposed_map = ctx.exposed_model_map();
    let mut managed_creds = BTreeMap::new();
    let mut rows = Vec::new();

    if plan.route_mode == "proxy" {
        let mut proto_order: Vec<WireProtocol> = Vec::new();
        let mut grouped: HashMap<WireProtocol, Vec<AgentBinding>> = HashMap::new();
        for b in &ordered {
            let proto = resolve_sub_protocol(ctx.find_sub(&b.sub_id));
            if !grouped.contains_key(&proto) {
                proto_order.push(proto);
            }
            grouped.entry(proto).or_default().push(b.clone());
        }
        let multi_proto = proto_order.len() > 1;
        managed_creds.insert(
            GATEWAY_API_KEY_ENV.to_string(),
            crate::gateway_auth::agent_gateway_token(),
        );

        let mut default_pair = None;
        let def_binding = if !plan.default_binding.model_id.is_empty()
            && ordered.iter().any(|binding| {
                binding.sub_id == plan.default_binding.sub_id
                    && binding.model_id == plan.default_binding.model_id
            }) {
            &plan.default_binding
        } else {
            &ordered[0]
        };

        for proto in proto_order {
            let Some(bindings) = grouped.get(&proto) else {
                continue;
            };
            if bindings.is_empty() {
                continue;
            }
            let (provider_key, row_id, display_name) = proxy_route_identity(proto, multi_proto);
            let base_url = if proto == WireProtocol::Anthropic {
                format!("http://127.0.0.1:{}/route/dsh", plan.gateway_port)
            } else {
                format!("http://127.0.0.1:{}/route/dsh/v1", plan.gateway_port)
            };
            let models = build_dsh_models(ctx, bindings, proto, &exposed_map);
            if bindings
                .iter()
                .any(|b| b.sub_id == def_binding.sub_id && b.model_id == def_binding.model_id)
            {
                let def_exposed = exposed_map
                    .get(&(def_binding.sub_id.clone(), def_binding.model_id.clone()))
                    .map(|v| v.exposed_id.clone())
                    .unwrap_or_else(|| def_binding.model_id.clone());
                default_pair = Some((provider_key.to_string(), def_exposed));
            }
            rows.push(build_provider_row(
                row_id,
                provider_key,
                display_name,
                Some(GATEWAY_API_KEY_ENV),
                proto.config_key(),
                &base_url,
                models,
            ));
        }

        if default_pair.is_none() && !ordered.is_empty() {
            let first = &ordered[0];
            let first_proto = resolve_sub_protocol(ctx.find_sub(&first.sub_id));
            let (provider_key, _, _) = proxy_route_identity(first_proto, multi_proto);
            let first_exposed = exposed_map
                .get(&(first.sub_id.clone(), first.model_id.clone()))
                .map(|v| v.exposed_id.clone())
                .unwrap_or_else(|| first.model_id.clone());
            default_pair = Some((provider_key.to_string(), first_exposed));
        }

        return BuiltModelsPlan {
            block_yaml: serialize_insert_block(rows),
            managed_creds,
            default_pair,
            default_supported_tiers: Some(projected_tier_ids(ctx, def_binding)),
        };
    }

    // Direct mode: one provider row per subscription.
    let mut sub_order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, Vec<AgentBinding>> = HashMap::new();
    for b in &ordered {
        if !grouped.contains_key(&b.sub_id) {
            sub_order.push(b.sub_id.clone());
        }
        grouped.entry(b.sub_id.clone()).or_default().push(b.clone());
    }

    let mut used_slugs = HashSet::new();
    let mut sub_route_keys: HashMap<String, String> = HashMap::new();
    for sid in sub_order {
        let Some(sub) = ctx.find_sub(&sid) else {
            continue;
        };
        let Some(bindings) = grouped.get(&sid) else {
            continue;
        };
        if bindings.is_empty() {
            continue;
        }
        let slug = sanitize_route_slug(&sub.id, &mut used_slugs);
        let provider_key = format!("modelswitcher-{}", slug);
        let row_id = format!("modelswitcher-llm-pi-ai-{}", slug);
        sub_route_keys.insert(sub.id.clone(), provider_key.clone());

        let sub_proto = resolve_sub_protocol(Some(sub));
        let base_url = if sub_proto == WireProtocol::Anthropic {
            anthropic_endpoint_for_sub(Some(sub))
        } else {
            endpoint_for_sub(sub, sub_proto)
        };
        let display_name = if sub.name.trim().is_empty() {
            sub.id.as_str()
        } else {
            sub.name.trim()
        };
        let api_key_env = if !sub.api_key.trim().is_empty() {
            let env_ref = route_slug_to_env_ref(&slug);
            managed_creds.insert(env_ref.clone(), sub.api_key.clone());
            Some(env_ref)
        } else {
            None
        };
        let models = build_dsh_models(ctx, bindings, sub_proto, &exposed_map);

        rows.push(build_provider_row(
            &row_id,
            &provider_key,
            display_name,
            api_key_env.as_deref(),
            sub_proto.config_key(),
            &base_url,
            models,
        ));
    }

    let default_binding = if !plan.default_binding.model_id.is_empty() {
        Some(&plan.default_binding)
    } else {
        ordered.first()
    }
    .filter(|binding| sub_route_keys.contains_key(&binding.sub_id))
    .or_else(|| {
        ordered
            .iter()
            .find(|binding| sub_route_keys.contains_key(&binding.sub_id))
    });
    let default_pair = default_binding.and_then(|b| {
        sub_route_keys
            .get(&b.sub_id)
            .map(|route_key| (route_key.clone(), b.model_id.clone()))
    });

    BuiltModelsPlan {
        block_yaml: serialize_insert_block(rows),
        managed_creds,
        default_pair,
        default_supported_tiers: default_binding.map(|binding| projected_tier_ids(ctx, binding)),
    }
}
