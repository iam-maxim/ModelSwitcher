import { useEffect, useMemo, useRef, useState } from "react";
import {
  Alert,
  App as AntApp,
  Button,
  Divider,
  Dropdown,
  Empty,
  Flex,
  Modal,
  Segmented,
  Space,
  Switch,
  Tooltip,
  Typography,
  theme as antdTheme,
} from "antd";
import { DownOutlined, EyeOutlined, FileTextOutlined, FolderOpenOutlined, FolderOutlined, UndoOutlined } from "@ant-design/icons";
import { useSelection, useSnapshot } from "../store";
import { useI18n } from "../i18n";
import { BrandAvatar, Collapsible, CollapsibleSidebar, Pill, SurfaceCard } from "../components/ui";
import { SIDEBAR_DARK_BG, isDarkMode } from "../theme";
import { api, type BindingKey, type CurrentConfigView } from "../api";
import { AgentThinkingSection } from "../components/agents/AgentThinkingSection";
import { AgentSidebarList } from "../components/agents/AgentSidebarList";
import { ModelPickerPanel } from "../components/agents/ModelPickerPanel";
import { CallOrderPanel } from "../components/agents/CallOrderPanel";
import { sortAgentsForDisplay } from "../utils/agentOrder";
import {
  loadAgentSidebarCollapsedGroups,
  saveAgentSidebarCollapsedGroups,
} from "../utils/agentSidebarState";

const { Text, Title } = Typography;

function SidebarGroupDivider({ label, dark, accent, expanded, onToggle }: {
  label: string;
  dark: boolean;
  accent: string;
  expanded: boolean;
  onToggle: () => void;
}) {
  const { t } = useI18n();
  const FolderIcon = expanded ? FolderOpenOutlined : FolderOutlined;
  return (
    <div className="agents-sidebar-group" data-dark={dark}>
      <button
        type="button"
        className="agents-sidebar-group__toggle"
        aria-expanded={expanded}
        aria-label={t(expanded ? "agents.collapseGroup" : "agents.expandGroup", { label })}
        onClick={onToggle}
      >
        <span className="agents-sidebar-group__icon" aria-hidden="true">
          <FolderIcon className="agents-sidebar-group__folder" style={{ color: accent }} />
          <DownOutlined
            className="agents-sidebar-group__chevron"
            data-expanded={expanded}
          />
        </span>
        <Text style={{ fontSize: 13, lineHeight: 1.4, color: dark ? "rgba(255,255,255,0.88)" : "rgba(0,0,0,0.88)" }}>
          {label}
        </Text>
      </button>
    </div>
  );
}

export default function AgentsPage({
  sidebarOpen,
  onOpenPool,
}: {
  sidebarOpen: boolean;
  onOpenPool: () => void;
}) {
  const { settings, agents, subscriptions, run } = useSnapshot();
  const { selectedAgentId } = useSelection();
  const { t } = useI18n();
  const { modal } = AntApp.useApp();
  const { token } = antdTheme.useToken();
  const dark = isDarkMode(settings);
  const [collapsedGroups, setCollapsedGroups] = useState(loadAgentSidebarCollapsedGroups);
  useEffect(() => {
    saveAgentSidebarCollapsedGroups(collapsedGroups);
  }, [collapsedGroups]);
  const [previewTab, setPreviewTab] = useState<"current" | "generated">("generated");
  const [currentConfig, setCurrentConfig] = useState<CurrentConfigView | null>(null);
  const [generatedPreview, setGeneratedPreview] = useState("");
  const [previewLoading, setPreviewLoading] = useState(false);
  const [showPreview, setShowPreview] = useState(false);

  const sorted = useMemo(() => sortAgentsForDisplay(agents), [agents]);

  // Sidebar list split into 3 groups: 已启用 / 未启用 / 未安装 so items move
  // cleanly across dividers as agents are installed or toggled.
  const enabledAgents = useMemo(
    () => sorted.filter((a) => a.installed && a.enabled),
    [sorted]
  );
  const disabledAgents = useMemo(
    () => sorted.filter((a) => a.installed && !a.enabled),
    [sorted]
  );
  const uninstalledAgents = useMemo(
    () => sorted.filter((a) => !a.installed),
    [sorted]
  );

  // No fallback: with nothing selected the content pane shows the empty state.
  const agent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const [agentVersion, setAgentVersion] = useState<string | null>(null);
  useEffect(() => {
    let alive = true;
    setAgentVersion(null);
    if (agent?.installed) {
      void api.getAgentVersion(agent.id).then((version) => {
        if (alive) setAgentVersion(version);
      }).catch(() => {});
    }
    return () => {
      alive = false;
    };
  }, [agent?.id, agent?.installed]);
  const enabled = agent?.enabled ?? false;
  const hasOauthBinding = useMemo(() => {
    if (!agent) return false;
    return agent.bindings.some((b) => {
      const sub = subscriptions.find((s) => s.id === b.subId);
      return sub?.authType === "oauth" || sub?.providerId === "xai-oauth";
    });
  }, [agent, subscriptions]);
  const hasThinkingMapping = (agent?.thinkingTiers?.length ?? 0) > 0;
  const showFeaturesCard = !!agent && (agent.supportsAuxiliaryModelLock || hasThinkingMapping);

  const bindingIndexMap = useMemo(() => {
    const map = new Map<BindingKey, number>();
    (agent?.bindings ?? []).forEach((b, idx) => {
      map.set(`${b.subId}::${b.modelId}`, idx);
    });
    return map;
  }, [agent?.bindings]);

  const previewSeqRef = useRef(0);
  useEffect(() => {
    setShowPreview(false);
  }, [selectedAgentId]);

  const openPreview = async () => {
    if (!agent) return;
    const seq = ++previewSeqRef.current;
    const targetId = agent.id;
    const targetPath = agent.configPath;
    setPreviewTab("generated");
    setPreviewLoading(true);
    setShowPreview(true);
    try {
      const [curRes, genRes] = await Promise.allSettled([
        api.readAgentConfigFile(targetId),
        api.previewAgentConfig(targetId),
      ]);
      if (seq !== previewSeqRef.current) return;
      if (curRes.status === "fulfilled") {
        setCurrentConfig(curRes.value);
      } else {
        setCurrentConfig({
          path: targetPath,
          exists: false,
          content: String(curRes.reason?.message ?? curRes.reason),
        });
      }
      if (genRes.status === "fulfilled") {
        setGeneratedPreview(genRes.value);
      } else {
        setGeneratedPreview(String(genRes.reason?.message ?? genRes.reason));
      }
    } finally {
      if (seq === previewSeqRef.current) {
        setPreviewLoading(false);
      }
    }
  };

  const confirmResetToDefault = () => {
    if (!agent) return;
    const target = agent;
    modal.confirm({
      title: t("agents.resetTitle", { name: target.name }),
      content: t("agents.resetContent", {
        name: target.name,
        path: target.configPath ? t("agents.resetPathWrap", { path: target.configPath }) : "",
        extra: target.enabled ? t("agents.resetExtraDisable") : "",
      }),
      okText: t("agents.resetOk"),
      okButtonProps: { danger: true },
      cancelText: t("common.cancel"),
      onOk: () => run(() => api.resetAgentToDefault(target.id)),
    });
  };

  const previewText = previewLoading
    ? t("agents.previewLoading")
    : previewTab === "current"
    ? currentConfig?.exists
      ? currentConfig.content.length > 0
        ? currentConfig.content
        : t("agents.previewEmptyFile")
      : t("agents.previewNotCreated")
    : generatedPreview || t("agents.previewEmptyContent");

  return (
    <Flex style={{ height: "100%", width: "100%" }}>
      <CollapsibleSidebar open={sidebarOpen} width={236}>
        <div
          style={{
            width: 236,
            height: "100%",
            overflow: "auto",
            borderRight: `1px solid ${token.colorBorderSecondary}`,
            background: dark ? SIDEBAR_DARK_BG : token.colorBgElevated,
            padding: "8px 6px",
          }}
        >
          {enabledAgents.length === 0 &&
          disabledAgents.length === 0 &&
          uninstalledAgents.length === 0 ? (
            <Text type="secondary" style={{ fontSize: 12, padding: "8px 10px", display: "block" }}>
              {t("agents.empty")}
            </Text>
          ) : (
            <>
              {enabledAgents.length > 0 && (
                <>
                  <SidebarGroupDivider
                    label={t("agents.groupEnabled", { count: enabledAgents.length })}
                    dark={dark}
                    accent={token.colorPrimary}
                    expanded={!collapsedGroups.enabled}
                    onToggle={() => setCollapsedGroups((prev) => ({ ...prev, enabled: !prev.enabled }))}
                  />
                  <Collapsible open={!collapsedGroups.enabled}>
                    <AgentSidebarList agents={enabledAgents} />
                  </Collapsible>
                </>
              )}
              {disabledAgents.length > 0 && (
                <>
                  <SidebarGroupDivider
                    label={t("agents.groupDisabled", { count: disabledAgents.length })}
                    dark={dark}
                    accent={token.colorPrimary}
                    expanded={!collapsedGroups.disabled}
                    onToggle={() => setCollapsedGroups((prev) => ({ ...prev, disabled: !prev.disabled }))}
                  />
                  <Collapsible open={!collapsedGroups.disabled}>
                    <AgentSidebarList agents={disabledAgents} />
                  </Collapsible>
                </>
              )}
              {uninstalledAgents.length > 0 && (
                <>
                  <SidebarGroupDivider
                    label={t("agents.groupUninstalled", { count: uninstalledAgents.length })}
                    dark={dark}
                    accent={token.colorPrimary}
                    expanded={!collapsedGroups.uninstalled}
                    onToggle={() => setCollapsedGroups((prev) => ({ ...prev, uninstalled: !prev.uninstalled }))}
                  />
                  <Collapsible open={!collapsedGroups.uninstalled}>
                    <AgentSidebarList agents={uninstalledAgents} />
                  </Collapsible>
                </>
              )}
            </>
          )}
        </div>
      </CollapsibleSidebar>

      <div style={{ flex: 1, overflow: "auto", minWidth: 0 }}>
        <Flex
          key={agent?.id ?? "empty"}
          vertical
          gap={16}
          className="ui-page"
          style={{ padding: 16 }}
        >
          {!agent ? (
            <Empty />
          ) : (
            <>
              {/* Top agent header & mode bar */}
              <SurfaceCard styles={{ body: { padding: "14px 16px" } }}>
                <Flex align="center" gap={12} wrap>
                  <div
                    style={{
                      display: "inline-flex",
                      alignItems: "center",
                      justifyContent: "center",
                      padding: 5,
                      borderRadius: 10,
                      border: `1px solid ${token.colorBorderSecondary}`,
                      background: dark ? "rgba(255, 255, 255, 0.04)" : token.colorFillQuaternary,
                      flexShrink: 0,
                    }}
                  >
                    <BrandAvatar name={agent.id} glyph={agent.glyph} color="currentColor" size={34} />
                  </div>
                  <Flex vertical flex={1} gap={2} style={{ minWidth: 200 }}>
                    <Space size={6} wrap>
                      <Title level={5} style={{ margin: 0, lineHeight: "22px" }}>
                        {agent.name}
                      </Title>
                      {agent.installed && agentVersion && (
                        <Pill tone="neutral">
                          {agentVersion.startsWith("GUI ") || agentVersion.startsWith("CLI ")
                            ? agentVersion
                            : `v${agentVersion}`}
                        </Pill>
                      )}
                      {!agent.installed && <Pill tone="neutral">{t("common.notInstalled")}</Pill>}
                      <Pill tone={enabled ? "success" : "neutral"}>
                        {enabled ? t("agents.modelsCount", { count: agent.bindingCount }) : t("agents.restoredDefault")}
                      </Pill>
                    </Space>
                    <Tooltip title={agent.configPath}>
                      <Text
                        type="secondary"
                        ellipsis
                        style={{
                          fontSize: 11.5,
                          fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
                          maxWidth: 580,
                        }}
                      >
                        {agent.configPath}
                      </Text>
                    </Tooltip>
                  </Flex>
                  <Space size={10}>
                    <Space size={6}>
                      <Text type="secondary" style={{ fontSize: 12 }}>
                        {enabled ? t("common.enabled") : t("common.disabled")}
                      </Text>
                      <Switch
                        checked={enabled}
                        onChange={() => run(() => api.toggleAgentEnabled(agent.id))}
                      />
                    </Space>
                  </Space>
                </Flex>

                <Divider style={{ margin: "12px 0" }} />

                <Flex align="center" gap={12} wrap>
                  <Segmented
                    value={agent.routeMode === "proxy" ? "proxy" : "direct"}
                    onChange={(v) => run(() => api.setAgentRouteMode(agent.id, String(v)))}
                    options={[
                      { label: t("agents.routeDirect"), value: "direct" },
                      { label: t("agents.routeProxy"), value: "proxy" },
                    ]}
                  />
                  <Text
                    type={agent.routeMode === "proxy" && enabled ? undefined : "secondary"}
                    style={{ flex: 1, fontSize: 12 }}
                    ellipsis
                  >
                    {!enabled
                      ? agent.routeMode === "proxy"
                        ? t("agents.modeHintDisabledProxy")
                        : t("agents.modeHintDisabledDirect")
                      : agent.routeMode === "proxy"
                      ? t("agents.modeHintEnabledProxy")
                      : t("agents.modeHintEnabledDirect")}
                  </Text>
                  <Dropdown
                    trigger={["click"]}
                    placement="bottomLeft"
                    menu={{
                      items: [
                        { key: "preview", icon: <EyeOutlined />, label: t("agents.menuPreview") },
                        {
                          key: "reset",
                          icon: <UndoOutlined />,
                          label: t("agents.menuReset"),
                          danger: true,
                        },
                      ],
                      onClick: ({ key }) => {
                        if (key === "preview") void openPreview();
                        else confirmResetToDefault();
                      },
                    }}
                  >
                    <Button size="small" icon={<FileTextOutlined />} style={{ borderRadius: 6 }}>
                      {t("agents.configFileBtn")} <DownOutlined style={{ fontSize: 10 }} />
                    </Button>
                  </Dropdown>
                </Flex>
                {hasOauthBinding && agent.routeMode !== "proxy" && (
                  <Alert
                    style={{ marginTop: 12 }}
                    type="warning"
                    showIcon
                    message={t("agents.oauthDirectBlockedTitle")}
                    description={t("agents.oauthDirectBlockedDesc")}
                    action={
                      <Button
                        size="small"
                        type="primary"
                        onClick={() => run(() => api.setAgentRouteMode(agent.id, "proxy"))}
                      >
                        {t("agents.switchToProxyBtn")}
                      </Button>
                    }
                  />
                )}
                {hasOauthBinding && agent.routeMode === "proxy" && (
                  <Alert
                    style={{ marginTop: 12 }}
                    type="info"
                    showIcon
                    message={t("agents.oauthKeepRunningHint")}
                  />
                )}
              </SurfaceCard>

              {/* Main dual-column workspace: model picker (left) + call order (right) */}
              <div className="agents-workspace-grid">
                <ModelPickerPanel
                  agentId={agent.id}
                  subscriptions={subscriptions}
                  bindingIndexMap={bindingIndexMap}
                  onToggleModel={(subId, modelId) =>
                    run(() => api.toggleModelBinding(agent.id, subId, modelId))
                  }
                  onToggleAllForSub={(subId) =>
                    run(() => api.toggleAllModelsForSub(agent.id, subId))
                  }
                  onOpenPool={onOpenPool}
                />
                <CallOrderPanel
                  agentId={agent.id}
                  bindings={agent.bindings}
                  onMove={(from, to) => run(() => api.moveModelBinding(agent.id, from, to))}
                  onSetDefault={(subId, modelId) =>
                    run(() => api.setDefaultModel(agent.id, subId, modelId))
                  }
                  onRemove={(subId, modelId) =>
                    run(() => api.toggleModelBinding(agent.id, subId, modelId))
                  }
                />
              </div>

              {/* Agent-specific features (auxiliary model lock & thinking mapping) */}
              {showFeaturesCard && (
                <SurfaceCard title={t("agents.featuresTitle")}>
                  {agent.supportsAuxiliaryModelLock && (
                    <Flex justify="space-between" align="center" gap={16} style={{ padding: "12px 0" }}>
                      <Flex vertical style={{ minWidth: 0, flex: 1 }}>
                        <Text strong style={{ display: "block" }}>
                          {t("agents.lockAuxTitle")}
                        </Text>
                        <Text
                          type="secondary"
                          style={{ display: "block", marginTop: 4, fontSize: 12, lineHeight: 1.6 }}
                        >
                          {t("agents.lockAuxDesc")}
                        </Text>
                      </Flex>
                      <div style={{ flexShrink: 0 }}>
                        <Switch
                          checked={agent.lockAuxiliaryModel}
                          onChange={(checked) =>
                            run(() => api.setLockAuxiliaryModel(agent.id, checked))
                          }
                        />
                      </div>
                    </Flex>
                  )}
                  {agent.supportsAuxiliaryModelLock && hasThinkingMapping && (
                    <Divider style={{ margin: "12px 0" }} />
                  )}
                  {hasThinkingMapping && (
                    <AgentThinkingSection
                      agent={agent}
                      subscriptions={subscriptions}
                      onOpenPool={onOpenPool}
                    />
                  )}
                </SurfaceCard>
              )}
            </>
          )}
        </Flex>
      </div>

      <Modal
        open={showPreview}
        title={t("agents.previewTitle")}
        onCancel={() => setShowPreview(false)}
        footer={null}
        width={760}
      >
        <Flex vertical gap={12}>
          <Flex align="center" justify="space-between" gap={12} wrap>
            <Segmented
              value={previewTab}
              onChange={(v) => setPreviewTab(v as "current" | "generated")}
              options={[
                { label: enabled ? t("agents.previewGeneratedEnabled") : t("agents.previewGeneratedDisabled"), value: "generated" },
                { label: t("agents.previewCurrent"), value: "current" },
              ]}
            />
            <Tooltip title={currentConfig?.path || agent?.configPath}>
              <Text type="secondary" ellipsis style={{ fontSize: 12, maxWidth: 420 }}>
                {currentConfig?.path || agent?.configPath || "—"}
              </Text>
            </Tooltip>
          </Flex>
          {!previewLoading && previewTab === "current" && currentConfig && !currentConfig.exists && (
            <Alert
              type="info"
              showIcon
              message={t("agents.previewAlertNotCreated")}
            />
          )}
          {!previewLoading && previewTab === "generated" && !enabled && (
            <Alert
              type="info"
              showIcon
              message={t("agents.previewAlertPending")}
            />
          )}
          <pre
            style={{
              margin: 0,
              maxHeight: 460,
              overflow: "auto",
              whiteSpace: "pre-wrap",
              wordBreak: "break-all",
              fontFamily: "Menlo, monospace",
              fontSize: 12,
              lineHeight: 1.55,
              padding: 12,
              borderRadius: 8,
              background: token.colorFillTertiary,
            }}
          >
            {previewText}
          </pre>
        </Flex>
      </Modal>
    </Flex>
  );
}
