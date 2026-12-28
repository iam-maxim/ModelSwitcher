import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { getVersion } from "@tauri-apps/api/app";
import {
  App as AntApp,
  Button,
  Checkbox,
  ColorPicker,
  Flex,
  InputNumber,
  Layout,
  List,
  Menu,
  Segmented,
  Select,
  Space,
  Switch,
  Tag,
  Typography,
  theme,
} from "antd";
import { HolderOutlined } from "@ant-design/icons";
import { useSnapshot, useToast, useUpdater } from "../store";
import { LOCALE_OPTIONS, useI18n } from "../i18n";
import { api } from "../api";
import { openReleasePage } from "../utils/openRelease";
import { accentPalette, notifyThemeChanged } from "../theme";
import { CollapsibleSidebar, SurfaceCard } from "../components/ui";
import CloudSyncSection from "../components/CloudSyncSection";
import {
  VERSION_REVEAL_MS,
  initialVersionClickState,
  nextVersionClicks,
} from "../versionReveal";

const { Sider, Content } = Layout;
const { Text, Title, Paragraph } = Typography;

function SettingRow({
  label,
  description,
  last = false,
  children,
}: {
  label: string;
  description?: ReactNode;
  last?: boolean;
  children: ReactNode;
}) {
  const { token } = theme.useToken();
  return (
    <Flex
      justify="space-between"
      align="center"
      gap={16}
      style={{
        padding: "12px 0",
        borderBottom: last ? "none" : `1px solid ${token.colorBorderSecondary}`,
      }}
    >
      <Flex vertical gap={2} style={{ minWidth: 0, flex: 1 }}>
        <Text>{label}</Text>
        {description && (
          <Text type="secondary" style={{ fontSize: 12, wordBreak: "break-all" }}>
            {description}
          </Text>
        )}
      </Flex>
      <div style={{ flexShrink: 0 }}>{children}</div>
    </Flex>
  );
}

export default function SettingsPage({ sidebarOpen }: { sidebarOpen: boolean }) {
  const { modal } = AntApp.useApp();
  const { settings, agents, subscriptions, run, reload } = useSnapshot();
  const { locale, t } = useI18n();
  const toast = useToast();
  const categories = useMemo(
    () => [
      { key: "0", label: t("settings.cat.general") },
      { key: "1", label: t("settings.cat.appearance") },
      { key: "2", label: t("settings.cat.gateway") },
      { key: "3", label: t("settings.cat.security") },
      { key: "4", label: t("settings.cat.widget") },
      { key: "5", label: t("settings.cat.about") },
    ],
    [t],
  );
  const { updateInfo, setUpdateInfo } = useUpdater();
  const { token } = theme.useToken();
  const [category, setCategory] = useState("0");
  const [port, setPort] = useState<number | null>(settings.gatewayPort ?? 18080);
  const [appVersion, setAppVersion] = useState("");
  const [showBuildTime, setShowBuildTime] = useState(false);
  const versionClicks = useRef(initialVersionClickState);
  const [checkingUpdate, setCheckingUpdate] = useState(false);

  const onVersionClick = () => {
    const next = nextVersionClicks(versionClicks.current, Date.now());
    versionClicks.current = next;
    if (next.revealed) setShowBuildTime(true);
  };

  useEffect(() => {
    if (!showBuildTime) return;
    const timer = window.setTimeout(() => {
      versionClicks.current = initialVersionClickState;
      setShowBuildTime(false);
    }, VERSION_REVEAL_MS);
    return () => window.clearTimeout(timer);
  }, [showBuildTime]);

  useEffect(() => {
    let alive = true;
    getVersion()
      .then((v) => {
        if (alive) setAppVersion(v);
      })
      .catch(() => {
        if (alive) setAppVersion("");
      });
    return () => {
      alive = false;
    };
  }, []);


  const gatewayRunning = settings.gatewayRunning ?? settings.gatewayAutoStart;
  const activeGatewayPort = settings.gatewayActivePort ?? settings.gatewayPort;

  useEffect(() => {
    if (gatewayRunning && activeGatewayPort !== undefined) {
      setPort(activeGatewayPort);
    } else if (settings.gatewayPort !== undefined) {
      setPort(settings.gatewayPort);
    }
  }, [gatewayRunning, activeGatewayPort, settings.gatewayPort]);

  // Drag-and-drop reorder state for widget subscription order (mirrors AgentsPage).
  const [draggingIdx, setDraggingIdx] = useState(-1);
  const [dragOverIdx, setDragOverIdx] = useState(-1);
  const dragFrom = useRef(-1);
  const dragOver = useRef(-1);
  const rowRefs = useRef<(HTMLDivElement | null)[]>([]);
  const dragCleanup = useRef<(() => void) | null>(null);

  const [optimisticOrder, setOptimisticOrder] = useState<string[] | null>(null);

  useEffect(() => () => dragCleanup.current?.(), []);

  useEffect(() => {
    setOptimisticOrder(null);
  }, [settings.widgetSubOrder]);

  // 小组件订阅勾选状态：widgetSubSelected 保存被取消勾选（排除）的 id 列表，空数组 = 全部选中
  const [optimisticExcluded, setOptimisticExcluded] = useState<string[] | null>(null);
  const pendingExcludedRef = useRef<Set<string> | null>(null);

  useEffect(() => {
    if (!pendingExcludedRef.current) {
      setOptimisticExcluded(null);
    }
  }, [settings.widgetSubSelected]);

  const excludedSubs = useMemo(
    () => new Set(optimisticExcluded ?? settings.widgetSubSelected ?? []),
    [optimisticExcluded, settings.widgetSubSelected]
  );

  const widgetWriteChainRef = useRef<Promise<unknown>>(Promise.resolve());
  const toggleWidgetSubSelected = async (id: string, checked: boolean) => {
    const current = new Set(pendingExcludedRef.current ?? settings.widgetSubSelected ?? []);
    if (checked) current.delete(id);
    else current.add(id);
    pendingExcludedRef.current = current;
    const nextIds = [...current];
    setOptimisticExcluded(nextIds);
    const runSave = widgetWriteChainRef.current.then(() =>
      saveSetting("widgetSubSelected", JSON.stringify(nextIds))
    );
    widgetWriteChainRef.current = runSave.catch(() => false);
    const ok = await runSave;
    if (pendingExcludedRef.current === current) {
      pendingExcludedRef.current = null;
      if (!ok) {
        setOptimisticExcluded(null);
      }
    }
  };

  const orderedWidgetSubs = useMemo(() => {
    // 不查询额度（quotaMode=none）的供应商不会出现在小组件中，列表里也不展示以免误会
    const visible = subscriptions.filter((s) => s.showInFloating !== false && s.quotaMode !== "none");
    const order = optimisticOrder ?? settings.widgetSubOrder ?? [];
    if (order.length === 0) return visible;
    const orderMap = new Map(order.map((id, i) => [id, i]));
    return [...visible].sort(
      (a, b) => (orderMap.get(a.id) ?? Number.MAX_SAFE_INTEGER) - (orderMap.get(b.id) ?? Number.MAX_SAFE_INTEGER)
    );
  }, [subscriptions, settings.widgetSubOrder, optimisticOrder]);

  const moveWidgetSub = async (from: number, to: number) => {
    const next = [...orderedWidgetSubs];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    const visibleIds = next.map((s) => s.id);
    const visibleSet = new Set(visibleIds);
    const prevAll = optimisticOrder ?? settings.widgetSubOrder ?? [];
    const hiddenIds = prevAll.filter((id) => !visibleSet.has(id));
    const nextIds = [...visibleIds, ...hiddenIds];
    setOptimisticOrder(nextIds);
    const runSave = widgetWriteChainRef.current.then(() =>
      saveSetting("widgetSubOrder", JSON.stringify(nextIds))
    );
    widgetWriteChainRef.current = runSave.catch(() => false);
    const ok = await runSave;
    if (!ok) {
      setOptimisticOrder(null);
    }
  };

  const saveSetting = async (key: string, value: string, successMsg?: string): Promise<boolean> => {
    try {
      const msg = await api.setSetting(key, value);
      toast(msg || successMsg || t("settings.saved"));
      await reload();
      if (
        key === "language" ||
        key.startsWith("theme") ||
        key.includes("Preset") ||
        key === "highContrast" ||
        key === "customAccent" ||
        key === "uiAnimations"
      ) {
        notifyThemeChanged();
      }
      return !msg || !msg.startsWith("⚠");
    } catch (e) {
      toast(t("settings.saveFailed", { error: String(e) }));
      return false;
    }
  };

  const body = () => {
    switch (category) {
      case "0":
        return (
          <>
            <Title level={4} style={{ marginTop: 0 }}>{t("settings.general.title")}</Title>
            <Paragraph type="secondary">{t("settings.general.desc")}</Paragraph>
            <SettingRow
              label={t("settings.general.language")}
              description={t("settings.general.languageDesc")}
            >
              <Select
                style={{ width: 160 }}
                value={locale}
                options={LOCALE_OPTIONS}
                onChange={(v) => void saveSetting("language", v)}
              />
            </SettingRow>
            <SettingRow
              label={t("settings.general.launchAtLogin")}
              description={t("settings.general.launchAtLoginDesc")}
            >
              <Switch
                checked={settings.launchAtLogin}
                onChange={(v) => saveSetting("launchAtLogin", String(v))}
              />
            </SettingRow>
            <SettingRow
              label={t("settings.general.silentStart")}
              description={t("settings.general.silentStartDesc")}
            >
              <Switch
                checked={settings.silentStart}
                onChange={(v) => saveSetting("silentStart", String(v))}
              />
            </SettingRow>
            <SettingRow
              label={t("settings.general.quotaDisplayMode")}
              description={t("settings.general.quotaDisplayModeDesc")}
              last
            >
              <Segmented
                value={settings.quotaDisplayMode}
                onChange={(v) => saveSetting("quotaDisplayMode", String(v))}
                options={[
                  { label: t("settings.general.quotaUsed"), value: "used" },
                  { label: t("settings.general.quotaRemaining"), value: "remaining" },
                ]}
              />
            </SettingRow>
          </>
        );
      case "1":
        return (
          <>
            <Title level={4} style={{ marginTop: 0 }}>{t("settings.appearance.title")}</Title>
            <Paragraph type="secondary">{t("settings.appearance.desc")}</Paragraph>
            <SettingRow
              label={t("settings.appearance.animations")}
              description={t("settings.appearance.animationsDesc")}
            >
              <Switch
                checked={settings.uiAnimations !== false}
                onChange={(v) => saveSetting("uiAnimations", String(v))}
              />
            </SettingRow>
            <SettingRow label={t("settings.appearance.themeMode")}>
              <Segmented
                value={settings.themeMode}
                onChange={(v) => saveSetting("themeMode", String(v))}
                options={[
                  { label: t("settings.appearance.themeSystem"), value: "system" },
                  { label: t("settings.appearance.themeLight"), value: "light" },
                  { label: t("settings.appearance.themeDark"), value: "dark" },
                ]}
              />
            </SettingRow>
            <SettingRow label={t("settings.appearance.contrast")}>
              <Segmented
                value={settings.highContrast ? "hc" : "normal"}
                onChange={(v) => saveSetting("highContrast", String(v === "hc"))}
                options={[
                  { label: t("settings.appearance.contrastNormal"), value: "normal" },
                  { label: t("settings.appearance.contrastHigh"), value: "hc" },
                ]}
              />
            </SettingRow>
            <SettingRow label={t("settings.appearance.accent")}>
              <Space>
                {accentPalette().map((c) => {
                  const active = (settings.customAccent || "").toLowerCase() === c.toLowerCase();
                  return (
                    <button
                      key={c}
                      type="button"
                      aria-label={t("settings.appearance.accentAria", { color: c })}
                      onClick={() => saveSetting("customAccent", c)}
                      style={{
                        width: 22,
                        height: 22,
                        borderRadius: 6,
                        background: c,
                        border: active ? `2px solid ${token.colorText}` : `1px solid ${token.colorBorder}`,
                        cursor: "pointer",
                        padding: 0,
                        boxShadow: active ? `0 0 0 2px ${token.colorBgContainer} inset` : undefined,
                      }}
                    />
                  );
                })}
                <ColorPicker
                  value={settings.customAccent || undefined}
                  onChangeComplete={(c) => saveSetting("customAccent", c.toHexString())}
                />
              </Space>
            </SettingRow>
            <SettingRow label={t("settings.appearance.lightPreset")}>
              <Segmented
                value={settings.lightPreset}
                onChange={(v) => saveSetting("lightPreset", String(v))}
                options={[
                  { label: t("settings.appearance.lightDefault"), value: "default" },
                  { label: t("settings.appearance.lightWarm"), value: "warm" },
                  { label: t("settings.appearance.lightPure"), value: "pure" },
                ]}
              />
            </SettingRow>
            <SettingRow label={t("settings.appearance.darkPreset")} last>
              <Segmented
                value={settings.darkPreset}
                onChange={(v) => saveSetting("darkPreset", String(v))}
                options={[
                  { label: t("settings.appearance.darkDefault"), value: "default" },
                  { label: t("settings.appearance.darkOled"), value: "oled" },
                  { label: t("settings.appearance.darkMidnight"), value: "midnight" },
                ]}
              />
            </SettingRow>
          </>
        );
      case "2":
        return (
          <>
            <Title level={4} style={{ marginTop: 0 }}>{t("settings.gateway.title")}</Title>
            <Paragraph type="secondary">{t("settings.gateway.desc")}</Paragraph>
            <SettingRow
              label={t("settings.gateway.port")}
              description={gatewayRunning ? t("settings.gateway.portLockedHint") : t("settings.gateway.portDesc")}
            >
              <Space>
                <InputNumber
                  min={1024}
                  max={65535}
                  precision={0}
                  disabled={gatewayRunning}
                  value={port}
                  onChange={(v) => setPort(typeof v === "number" && Number.isFinite(v) ? v : null)}
                />
                <Button
                  disabled={gatewayRunning}
                  onClick={() => {
                    if (gatewayRunning) {
                      toast(t("settings.gateway.portLockedHint"));
                      return;
                    }
                    if (port === null || !Number.isInteger(port) || port < 1024 || port > 65535) {
                      toast(t("settings.gateway.portInvalid"));
                      return;
                    }
                    run(() => api.setGatewayPort(port));
                  }}
                >
                  {t("settings.gateway.savePort")}
                </Button>
              </Space>
            </SettingRow>
            <SettingRow label={t("settings.gateway.enable")}>
              <Switch
                checked={settings.gatewayAutoStart}
                onChange={(v) => saveSetting("gatewayAutoStart", String(v))}
              />
            </SettingRow>
            <SettingRow label={t("settings.gateway.status")} last>
              <Text type={gatewayRunning ? "success" : "secondary"}>
                {gatewayRunning
                  ? t("settings.gateway.statusRunning", { port: activeGatewayPort })
                  : t("settings.gateway.statusStopped")}
              </Text>
            </SettingRow>
          </>
        );
      case "3":
        return (
          <>
            <Title level={4} style={{ marginTop: 0 }}>{t("settings.security.title")}</Title>
            <Paragraph type="secondary">{t("settings.security.desc")}</Paragraph>
            <SettingRow label={t("settings.security.encryption")}>
              <Text type="success">{t("settings.security.encryptionValue")}</Text>
            </SettingRow>
            <SettingRow
              label={t("settings.security.backupDir")}
              description={<Text code>{settings.backupDir}</Text>}
            >
              <Button
                size="small"
                onClick={() => {
                  api
                    .openBackupDir()
                    .catch((e) => toast(t("settings.security.openBackupDirFailed", { error: String(e) })));
                }}
              >
                {t("settings.security.openBackupDir")}
              </Button>
            </SettingRow>
            <SettingRow
              label={t("settings.security.logFile")}
              description={<Text code>{settings.logFile}</Text>}
              last
            >
              <Button
                size="small"
                onClick={() => {
                  api
                    .openLogDir()
                    .catch((e) => toast(t("settings.security.openLogDirFailed", { error: String(e) })));
                }}
              >
                {t("settings.security.openLogDir")}
              </Button>
            </SettingRow>
            <CloudSyncSection />
          </>
        );
      case "4":
        return (
          <>
            <Title level={4} style={{ marginTop: 0 }}>{t("settings.widget.title")}</Title>
            <Paragraph type="secondary">{t("settings.widget.desc")}</Paragraph>
            <SettingRow
              label={t("settings.widget.barWidth")}
              description={t("settings.widget.barWidthDesc")}
              last
            >
              <Segmented
                value={settings.widgetBarWidthStyle}
                onChange={(v) =>
                  saveSetting(
                    "widgetBarWidthStyle",
                    String(v),
                    v === "halfWidth"
                      ? t("settings.widget.barWidthHalfMsg")
                      : t("settings.widget.barWidthFullMsg")
                  )
                }
                options={[
                  { label: t("settings.widget.barWidthFull"), value: "fullWidth" },
                  { label: t("settings.widget.barWidthHalf"), value: "halfWidth" },
                ]}
              />
            </SettingRow>
            <SurfaceCard
              title={t("settings.widget.orderTitle")}
              size="small"
              style={{ marginTop: 12 }}
              extra={
                <Text type="secondary" style={{ fontSize: 12 }}>
                  {t("settings.widget.orderHint")}
                </Text>
              }
              styles={orderedWidgetSubs.length > 0 ? { body: { padding: "4px 16px" } } : undefined}
            >
              {orderedWidgetSubs.length === 0 ? (
                <Text type="secondary">{t("settings.widget.orderEmpty")}</Text>
              ) : (
                <List
                  size="small"
                  dataSource={orderedWidgetSubs}
                  renderItem={(s, index) => {
                    const isDragging = draggingIdx === index;
                    const isDropTarget = dragOverIdx === index && draggingIdx !== -1 && draggingIdx !== index;
                    const showTopLine = isDropTarget && draggingIdx > index;
                    const showBottomLine = isDropTarget && draggingIdx < index;
                    return (
                      <div
                        key={s.id}
                        ref={(el) => {
                          rowRefs.current[index] = el;
                        }}
                        onMouseDown={(e) => {
                          if (e.button !== 0 || orderedWidgetSubs.length < 2) return;
                          e.preventDefault();
                          dragCleanup.current?.();
                          const startY = e.clientY;
                          let active = false;
                          const count = orderedWidgetSubs.length;

                          const findTargetIndex = (clientY: number) => {
                            for (let i = 0; i < count; i++) {
                              const el = rowRefs.current[i];
                              if (!el) continue;
                              const rect = el.getBoundingClientRect();
                              if (clientY <= rect.bottom) {
                                return i;
                              }
                            }
                            return count - 1;
                          };

                          const onMove = (ev: MouseEvent) => {
                            if (!active) {
                              if (Math.abs(ev.clientY - startY) <= 4) return;
                              active = true;
                              dragFrom.current = index;
                              dragOver.current = index;
                              setDraggingIdx(index);
                              setDragOverIdx(index);
                            }
                            const nextIdx = findTargetIndex(ev.clientY);
                            if (dragOver.current !== nextIdx) {
                              dragOver.current = nextIdx;
                              setDragOverIdx(nextIdx);
                            }
                          };

                          const teardown = (commit: boolean) => {
                            window.removeEventListener("mousemove", onMove);
                            window.removeEventListener("mouseup", onUp);
                            dragCleanup.current = null;
                            if (active) {
                              const from = dragFrom.current;
                              const to = dragOver.current;
                              setDraggingIdx(-1);
                              setDragOverIdx(-1);
                              dragFrom.current = -1;
                              dragOver.current = -1;
                              if (commit && from >= 0 && to >= 0 && from !== to) {
                                void moveWidgetSub(from, to);
                              }
                            }
                          };
                          const onUp = () => teardown(true);

                          dragCleanup.current = () => teardown(false);
                          window.addEventListener("mousemove", onMove);
                          window.addEventListener("mouseup", onUp);
                        }}
                        style={{
                          cursor: draggingIdx >= 0 ? "grabbing" : "grab",
                          userSelect: "none",
                          WebkitUserSelect: "none",
                          opacity: excludedSubs.has(s.id) ? 0.5 : isDragging ? 0.45 : 1,
                          boxShadow: showTopLine
                            ? `inset 0 2px 0 0 ${token.colorPrimary}`
                            : showBottomLine
                            ? `inset 0 -2px 0 0 ${token.colorPrimary}`
                            : undefined,
                          transition: "opacity 0.12s ease",
                        }}
                      >
                        <List.Item
                          style={{ padding: "6px 0" }}
                          extra={
                            <Text type="secondary" style={{ fontSize: 12 }}>
                              #{index + 1}
                            </Text>
                          }
                        >
                          <Space size={8}>
                            <span onMouseDown={(e) => e.stopPropagation()}>
                              <Checkbox
                                checked={!excludedSubs.has(s.id)}
                                onChange={(e) => void toggleWidgetSubSelected(s.id, e.target.checked)}
                              />
                            </span>
                            <HolderOutlined style={{ color: "rgba(128,128,128,0.7)", fontSize: 12 }} />
                            <Text>{s.name}</Text>
                            <Tag style={{ marginInlineEnd: 0 }}>{s.providerId}</Tag>
                            <Tag color="default" style={{ marginInlineEnd: 0 }}>
                              {s.quotaMode === "balance"
                                ? t("settings.widget.modeBalance")
                                : s.quotaMode === "none"
                                ? t("settings.widget.modeNone")
                                : t("settings.widget.modeWindow")}
                            </Tag>
                          </Space>
                        </List.Item>
                      </div>
                    );
                  }}
                />
              )}
              <Text type="secondary" style={{ fontSize: 12, display: "block", marginTop: 8 }}>
                {t("settings.widget.orderTip")}
              </Text>
            </SurfaceCard>
          </>
        );
      default:
        return (
          <>
            <Title level={4} style={{ marginTop: 0 }}>{t("settings.about.title")}</Title>
            <Paragraph type="secondary">{t("settings.about.desc")}</Paragraph>
            <SettingRow label={t("settings.about.version")}>
              <Space>
                <Text
                  type="secondary"
                  onClick={onVersionClick}
                  style={{ cursor: showBuildTime ? "default" : "pointer", userSelect: "none" }}
                >
                  {showBuildTime ? __APP_BUILD_TIME__ : appVersion ? `v${appVersion}` : ""}
                </Text>
                <Button
                  size="small"
                  loading={checkingUpdate}
                  onClick={() => {
                    if (updateInfo?.hasUpdate) {
                      void openReleasePage(updateInfo);
                      return;
                    }
                    void (async () => {
                      setCheckingUpdate(true);
                      try {
                        const info = await api.checkForUpdates();
                        if (info.hasUpdate) {
                          setUpdateInfo(info);
                          toast(
                            t("settings.about.newVersionToast", {
                              latest: info.latestVersion,
                              current: info.currentVersion,
                            }),
                          );
                          modal.confirm({
                            title: t("settings.about.newVersionTitle"),
                            content: t("settings.about.newVersionContent", {
                              latest: info.latestVersion,
                              current: info.currentVersion,
                            }),
                            okText: t("settings.about.goDownload"),
                            cancelText: t("common.cancel"),
                            onOk: () => openReleasePage(info, modal),
                          });
                        } else {
                          setUpdateInfo(null);
                          toast(t("settings.about.upToDate"));
                        }
                      } catch {
                        toast(t("settings.about.checkFailed"));
                      } finally {
                        setCheckingUpdate(false);
                      }
                    })();
                  }}
                >
                  {updateInfo?.hasUpdate
                    ? t("settings.about.downloadUpdate")
                    : t("settings.about.checkUpdate")}
                </Button>
              </Space>
            </SettingRow>
            <SettingRow label={t("settings.about.providerDir")}>
              <Text code>~/.modelswitcher/plugins/providers/</Text>
            </SettingRow>
            <SettingRow label={t("settings.about.skillsDir")}>
              <Text code>{settings.centralSkillsDir}</Text>
            </SettingRow>
            <SettingRow label={t("settings.about.loadedStats")} last>
              <Text type="secondary">
                {t("settings.about.loadedStatsValue", {
                  agents: agents.length,
                  subs: subscriptions.length,
                })}
              </Text>
            </SettingRow>
          </>
        );
    }
  };

  return (
    <Layout style={{ height: "100%", width: "100%", background: "transparent" }}>
      <CollapsibleSidebar open={sidebarOpen} width={210}>
        <Sider width={210} style={{ height: "100%", background: "transparent", borderRight: "1px solid rgba(128,128,128,0.18)" }}>
          <div style={{ padding: "14px 16px 6px" }}>
            <Text type="secondary" style={{ fontSize: 12 }}>{t("settings.title")}</Text>
          </div>
          <Menu
            mode="inline"
            selectedKeys={[category]}
            onClick={({ key }) => {
              setCategory(key);
            }}
            items={categories}
            style={{ borderInlineEnd: "none", background: "transparent" }}
          />
        </Sider>
      </CollapsibleSidebar>
      <Content style={{ overflow: "auto", padding: "20px 28px" }}>
        <div key={category} className="ui-page">{body()}</div>
      </Content>
    </Layout>
  );
}
