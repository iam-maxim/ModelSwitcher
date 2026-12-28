use super::TempHomeGuard;
use crate::model::{AgentBinding, AgentConfigPlan, AuthMode, ModelSpec, SubscriptionAccount};
use crate::state::{AppInner, AppState};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn remove(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn temp_home(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "modelswitcher-snapshot-{label}-{}",
        uuid::Uuid::new_v4()
    ))
}

fn model(id: &str, display_name: &str) -> ModelSpec {
    let mut spec = ModelSpec::new(id, 128, 32, &["text"], &[]);
    spec.display_name = display_name.into();
    spec
}

fn subscription(id: &str, models: Vec<ModelSpec>) -> SubscriptionAccount {
    SubscriptionAccount {
        id: id.into(),
        provider_id: "custom".into(),
        name: id.into(),
        endpoint: "https://example.com/v1".into(),
        models,
        ..Default::default()
    }
}

fn binding(sub_id: &str, model_id: &str) -> AgentBinding {
    AgentBinding {
        sub_id: sub_id.into(),
        model_id: model_id.into(),
    }
}

fn plan(agent_id: &str, enabled: bool, bindings: Vec<AgentBinding>) -> AgentConfigPlan {
    AgentConfigPlan {
        agent_id: agent_id.into(),
        enabled,
        route_mode: "proxy".into(),
        gateway_port: 18080,
        default_binding: bindings.first().cloned().unwrap_or_default(),
        bindings,
        lock_auxiliary_model: false,
        env: Default::default(),
        thinking_auto_map: true,
        thinking_level_mappings: Default::default(),
    }
}

fn install_fake_cli(home: &Path, command: &str) {
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    #[cfg(windows)]
    let path = bin.join(format!("{command}.exe"));
    #[cfg(not(windows))]
    let path = bin.join(command);
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn used_by(app: &AppState, sub_id: &str) -> Vec<Value> {
    crate::snapshot::subscriptions_model(app)
        .into_iter()
        .find(|sub| sub["id"] == sub_id)
        .map(|sub| sub["usedByAgents"].as_array().cloned().unwrap_or_default())
        .unwrap_or_default()
}

fn raw_plan(app: &AppState, agent_id: &str) -> AgentConfigPlan {
    app.db
        .lock()
        .unwrap()
        .load_agent_plans()
        .unwrap()
        .into_iter()
        .find(|plan| plan.agent_id == agent_id)
        .unwrap_or_else(|| panic!("missing persisted plan for {agent_id}"))
}

fn assert_ids(used: &[Value], expected: &[&str]) {
    let actual: BTreeSet<String> = used
        .iter()
        .map(|entry| entry["agentId"].as_str().unwrap().to_string())
        .collect();
    let expected: BTreeSet<String> = expected.iter().map(|id| (*id).to_string()).collect();
    assert_eq!(actual, expected, "unexpected usedByAgents: {used:?}");
    assert_eq!(
        used.len(),
        expected.len(),
        "usedByAgents must not contain duplicate agents: {used:?}"
    );
}

fn assert_visible_agents_match_agent_snapshot(app: &AppState, used: &[Value]) {
    let agents = crate::snapshot::agents_model(app);
    for entry in used {
        let id = entry["agentId"].as_str().unwrap();
        let agent = agents
            .iter()
            .find(|agent| agent["id"] == id)
            .unwrap_or_else(|| panic!("usedByAgents entry {id} is absent from agents snapshot"));
        assert_eq!(agent["installed"].as_bool(), Some(true), "agent={agent:?}");
        assert_eq!(agent["enabled"].as_bool(), Some(true), "agent={agent:?}");
        assert_eq!(agent["name"], entry["agentName"], "agent={agent:?}");
        assert!(
            agent["glyph"]
                .as_str()
                .is_some_and(|glyph| !glyph.is_empty()),
            "visible agent must have an icon glyph: {agent:?}"
        );
        assert!(
            entry["models"]
                .as_str()
                .is_some_and(|models| !models.is_empty()),
            "visible agent must have model text: {entry:?}"
        );
    }
}

#[test]
fn used_by_filters_installation_enablement_registry_and_bindings() {
    let home = temp_home("visibility");
    let _home = TempHomeGuard::set(&home);
    let _env = EnvGuard::remove("STEPCODE_CONFIG_DIR");
    fs::create_dir_all(home.join(".stepcode")).unwrap();
    install_fake_cli(&home, "grok");
    install_fake_cli(&home, "opencode");
    install_fake_cli(&home, "codex");

    let sub = subscription("sub-one", vec![model("m-one", "Friendly One")]);
    let app = AppInner::new_in_memory(
        vec![sub],
        vec![
            plan("stepcode", true, vec![binding("sub-one", "m-one")]),
            plan("grok-build", true, vec![binding("sub-one", "m-one")]),
            plan("opencode", false, vec![binding("sub-one", "m-one")]),
            plan("codex", true, vec![]),
            plan("grok-build-gui", true, vec![binding("sub-one", "m-one")]),
        ],
    );

    let used = used_by(&app, "sub-one");
    assert_ids(&used, &["grok-build", "stepcode"]);
    assert!(used.iter().all(|entry| entry["models"] == "Friendly One"));
    assert_visible_agents_match_agent_snapshot(&app, &used);

    fs::remove_dir_all(home.join(".stepcode")).unwrap();
    let used = used_by(&app, "sub-one");
    assert_ids(&used, &["grok-build"]);
    assert_visible_agents_match_agent_snapshot(&app, &used);
    let retained = app.find_plan("stepcode").unwrap();
    assert!(retained.enabled, "uninstall must not mutate the plan");
    assert_eq!(retained.bindings, vec![binding("sub-one", "m-one")]);

    fs::create_dir_all(home.join(".stepcode")).unwrap();
    let used = used_by(&app, "sub-one");
    assert_ids(&used, &["grok-build", "stepcode"]);
    assert_visible_agents_match_agent_snapshot(&app, &used);

    crate::ops::common::edit_and_save_plan(&app, "grok-build", false, |_subs, plan| {
        plan.enabled = false;
        Ok(Some(()))
    })
    .unwrap();
    let used = used_by(&app, "sub-one");
    assert_ids(&used, &["stepcode"]);
    assert_visible_agents_match_agent_snapshot(&app, &used);

    drop(app);
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn used_by_keeps_multi_subscription_bindings_and_display_names_separate() {
    let home = temp_home("multi-sub");
    let _home = TempHomeGuard::set(&home);
    let _env = EnvGuard::remove("STEPCODE_CONFIG_DIR");
    fs::create_dir_all(home.join(".stepcode")).unwrap();
    install_fake_cli(&home, "opencode");

    let sub_a = subscription(
        "sub-a",
        vec![
            model("a-only", "A Only"),
            model("shared", "A Shared"),
            model("raw-id", ""),
        ],
    );
    let sub_b = subscription("sub-b", vec![model("shared", "B Shared")]);
    let app = AppInner::new_in_memory(
        vec![sub_a, sub_b],
        vec![
            plan(
                "stepcode",
                true,
                vec![
                    binding("sub-a", "a-only"),
                    binding("sub-b", "shared"),
                    binding("sub-a", "shared"),
                    binding("sub-a", "raw-id"),
                ],
            ),
            plan("opencode", true, vec![binding("sub-b", "shared")]),
        ],
    );

    let used_a = used_by(&app, "sub-a");
    assert_ids(&used_a, &["stepcode"]);
    assert_eq!(used_a[0]["models"], "A Only, A Shared, raw-id");
    assert_visible_agents_match_agent_snapshot(&app, &used_a);

    let used_b = used_by(&app, "sub-b");
    assert_ids(&used_b, &["opencode", "stepcode"]);
    assert!(used_b.iter().all(|entry| entry["models"] == "B Shared"));
    assert_visible_agents_match_agent_snapshot(&app, &used_b);

    drop(app);
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn used_by_reload_and_restart_keep_plans_but_follow_installation() {
    let home = temp_home("restart");
    let _home = TempHomeGuard::set(&home);
    let _env = EnvGuard::remove("STEPCODE_CONFIG_DIR");
    fs::create_dir_all(home.join(".stepcode")).unwrap();
    let path = home.join("data.db");
    let sub = subscription("sub-one", vec![model("m-one", "Friendly One")]);

    let app = AppInner::new_at_path(&path);
    {
        let db = app.db.lock().unwrap();
        db.save_subscription(&sub).unwrap();
        db.save_agent_plan(&plan("stepcode", true, vec![binding("sub-one", "m-one")]))
            .unwrap();
        db.save_agent_plan(&plan(
            "grok-build-gui",
            true,
            vec![binding("sub-one", "m-one")],
        ))
        .unwrap();
    }
    drop(app);

    let reopened = AppInner::new_at_path(&path);
    let used = used_by(&reopened, "sub-one");
    assert_ids(&used, &["stepcode"]);
    assert_visible_agents_match_agent_snapshot(&reopened, &used);
    assert!(raw_plan(&reopened, "grok-build-gui").enabled);

    fs::remove_dir_all(home.join(".stepcode")).unwrap();
    reopened.reload_from_db();
    assert!(used_by(&reopened, "sub-one").is_empty());
    assert!(reopened.find_plan("stepcode").unwrap().enabled);
    drop(reopened);

    let restarted = AppInner::new_at_path(&path);
    assert!(used_by(&restarted, "sub-one").is_empty());
    let retained = raw_plan(&restarted, "stepcode");
    assert!(retained.enabled);
    assert_eq!(retained.bindings, vec![binding("sub-one", "m-one")]);

    fs::create_dir_all(home.join(".stepcode")).unwrap();
    restarted.reload_from_db();
    let used = used_by(&restarted, "sub-one");
    assert_ids(&used, &["stepcode"]);
    assert_visible_agents_match_agent_snapshot(&restarted, &used);
    drop(restarted);

    let restarted_again = AppInner::new_at_path(&path);
    let used = used_by(&restarted_again, "sub-one");
    assert_ids(&used, &["stepcode"]);
    drop(restarted_again);
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn used_by_after_cloud_sync_respects_installation_and_oauth_warning_input() {
    use crate::cloud_sync::apply::apply_remote_payload_with_dirs;
    use crate::cloud_sync::payload::CloudSyncPayload;
    use std::collections::BTreeMap;

    let home = temp_home("cloud-sync");
    let _home = TempHomeGuard::set(&home);
    let _env = EnvGuard::remove("STEPCODE_CONFIG_DIR");
    fs::create_dir_all(home.join(".stepcode")).unwrap();
    let skills = home.join("skills");
    let plugins = home.join("plugins");
    fs::create_dir_all(&skills).unwrap();
    fs::create_dir_all(&plugins).unwrap();

    let dst = AppInner::new_at_path(&home.join("data.db"));
    {
        let db = dst.db.lock().unwrap();
        db.save_agent_plan(&plan("stepcode", true, vec![])).unwrap();
    }
    dst.reload_from_db();

    let mut sub = subscription("sub-oauth", vec![model("m-one", "Friendly One")]);
    sub.auth_type = AuthMode::OAuth;
    let mut remote_stepcode = plan("stepcode", true, vec![binding("sub-oauth", "m-one")]);
    remote_stepcode.route_mode = "direct".into();
    let payload = CloudSyncPayload {
        format_version: 1,
        device_id: "legacy-device".into(),
        exported_at_ms: 1,
        subscriptions: vec![sub],
        agent_plans: vec![
            remote_stepcode,
            plan("grok-build-gui", true, vec![binding("sub-oauth", "m-one")]),
        ],
        mcp_servers: vec![],
        skills: vec![],
        settings: BTreeMap::new(),
        skills_archive_gzip_base64: String::new(),
        provider_plugins: BTreeMap::new(),
    };
    apply_remote_payload_with_dirs(
        &dst,
        &payload,
        &skills,
        &plugins,
        &home.join("rollback"),
        false,
    )
    .unwrap();

    let used = used_by(&dst, "sub-oauth");
    assert_ids(&used, &["stepcode"]);
    assert_eq!(used[0]["routeMode"], "direct");
    assert!(used.iter().any(|entry| entry["routeMode"]
        .as_str()
        .is_some_and(|mode| mode != "proxy")));
    assert_visible_agents_match_agent_snapshot(&dst, &used);
    assert!(dst
        .db
        .lock()
        .unwrap()
        .load_agent_plans()
        .unwrap()
        .iter()
        .all(|plan| plan.agent_id != "grok-build-gui"));

    fs::remove_dir_all(home.join(".stepcode")).unwrap();
    dst.reload_from_db();
    let used = used_by(&dst, "sub-oauth");
    assert!(used.is_empty());
    assert!(!used.iter().any(|entry| entry["routeMode"]
        .as_str()
        .is_some_and(|mode| mode != "proxy")));
    let retained = raw_plan(&dst, "stepcode");
    assert!(retained.enabled);
    assert_eq!(retained.bindings, vec![binding("sub-oauth", "m-one")]);

    fs::create_dir_all(home.join(".stepcode")).unwrap();
    dst.reload_from_db();
    let used = used_by(&dst, "sub-oauth");
    assert_ids(&used, &["stepcode"]);
    assert_eq!(used[0]["routeMode"], "direct");

    drop(dst);
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn used_by_concurrent_plan_updates_remain_consistent_and_persist() {
    let home = temp_home("concurrent");
    let _home = TempHomeGuard::set(&home);
    let _env = EnvGuard::remove("STEPCODE_CONFIG_DIR");
    fs::create_dir_all(home.join(".stepcode")).unwrap();
    install_fake_cli(&home, "grok");
    let path = home.join("data.db");
    let sub = subscription("sub-one", vec![model("m-one", "Friendly One")]);

    let app = AppInner::new_at_path(&path);
    {
        let db = app.db.lock().unwrap();
        db.save_subscription(&sub).unwrap();
        db.save_agent_plan(&plan("stepcode", true, vec![binding("sub-one", "m-one")]))
            .unwrap();
        db.save_agent_plan(&plan("grok-build", true, vec![binding("sub-one", "m-one")]))
            .unwrap();
    }
    app.reload_from_db();

    let barrier = Arc::new(Barrier::new(3));
    let toggle_app = app.clone();
    let toggle_barrier = barrier.clone();
    let toggle = std::thread::spawn(move || {
        toggle_barrier.wait();
        for _ in 0..100 {
            crate::ops::common::edit_and_save_plan(
                &toggle_app,
                "stepcode",
                false,
                |_subs, plan| {
                    plan.enabled = !plan.enabled;
                    Ok(Some(()))
                },
            )
            .unwrap();
        }
    });
    let binding_app = app.clone();
    let binding_barrier = barrier.clone();
    let toggle_binding = std::thread::spawn(move || {
        binding_barrier.wait();
        for _ in 0..100 {
            crate::ops::common::edit_and_save_plan(
                &binding_app,
                "stepcode",
                false,
                |_subs, plan| {
                    if plan.bindings.iter().any(|item| item.model_id == "m-one") {
                        plan.bindings.clear();
                    } else {
                        plan.bindings.push(binding("sub-one", "m-one"));
                    }
                    plan.default_binding = plan.bindings.first().cloned().unwrap_or_default();
                    Ok(Some(()))
                },
            )
            .unwrap();
        }
    });
    let read_app = app.clone();
    let read_barrier = barrier;
    let read = std::thread::spawn(move || {
        read_barrier.wait();
        for _ in 0..200 {
            let used = used_by(&read_app, "sub-one");
            assert!(used.len() <= 2, "unexpected concurrent snapshot: {used:?}");
            let ids: BTreeSet<&str> = used
                .iter()
                .map(|entry| entry["agentId"].as_str().unwrap())
                .collect();
            assert_eq!(
                ids.len(),
                used.len(),
                "duplicate concurrent entries: {used:?}"
            );
            assert!(
                ids.iter()
                    .all(|id| matches!(*id, "grok-build" | "stepcode")),
                "unknown concurrent entry: {used:?}"
            );
            assert!(used.iter().all(|entry| {
                entry["models"]
                    .as_str()
                    .is_some_and(|models| !models.is_empty())
            }));
        }
    });
    toggle.join().unwrap();
    toggle_binding.join().unwrap();
    read.join().unwrap();

    let final_plan = app.find_plan("stepcode").unwrap();
    let persisted = raw_plan(&app, "stepcode");
    assert_eq!(persisted.enabled, final_plan.enabled);
    assert_eq!(persisted.bindings, final_plan.bindings);
    assert_eq!(persisted.default_binding, final_plan.default_binding);

    app.reload_from_db();
    let used = used_by(&app, "sub-one");
    let mut expected = vec!["grok-build"];
    if final_plan.enabled && !final_plan.bindings.is_empty() {
        expected.push("stepcode");
    }
    assert_ids(&used, &expected);

    drop(app);
    fs::remove_dir_all(&home).unwrap();
}
