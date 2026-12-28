import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import {
  App as AntApp,
  Button,
  ConfigProvider,
  Layout,
  Segmented,
  Space,
  Tooltip,
  theme as antdTheme,
} from "antd";
import {
  I18nProvider,
  getAntdLocale,
  normalizeLocale,
  useI18n,
} from "./i18n";
import {
  MinusOutlined,
  BorderOutlined,
  CloseOutlined,
  SettingOutlined,
  ReloadOutlined,
  MenuUnfoldOutlined,
  MenuFoldOutlined,
} from "@ant-design/icons";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { AppProvider, useSnapshot, useToast, useUpdater } from "./store";
import { applyUiMotion, isDarkMode, uiMotionEnabled, useThemeSettings } from "./theme";
import { api } from "./api";
import { openReleasePage } from "./utils/openRelease";
import AgentsPage from "./pages/AgentsPage";
import PoolPage from "./pages/PoolPage";
import McpPage from "./pages/McpPage";
import SkillsPage from "./pages/SkillsPage";
import AnalyticsPage from "./pages/AnalyticsPage";
import SettingsPage from "./pages/SettingsPage";

const { Header, Content } = Layout;

function TitleBar({
  tab,
  onSelectTab,
  sidebarOpen,
  hasSidebar,
  onToggleSidebar,
  onToggleSettings,
}: {
  tab: string;
  onSelectTab: (tab: string) => void;
  sidebarOpen: boolean;
  hasSidebar: boolean;
  onToggleSidebar: () => void;
  onToggleSettings: () => void;
}) {
  const { modal } = AntApp.useApp();
  const { settings, reload } = useSnapshot();
  const { t } = useI18n();
  const toast = useToast();
  const { updateInfo } = useUpdater();
  const { token } = antdTheme.useToken();
  const navOptions = useMemo(
    () => [
      { value: "0", label: t("nav.agents") },
      { value: "1", label: t("nav.pool") },
      { value: "2", label: t("nav.mcp") },
      { value: "3", label: t("nav.skills") },
      { value: "4", label: t("nav.analytics") },
    ],
    [t],
  );
  const dark = isDarkMode(settings);
  const gatewayRunning = settings.gatewayRunning ?? settings.gatewayAutoStart;
  const [busy, setBusy] = useState(false);
  const [gatewayBusy, setGatewayBusy] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const win = useMemo(() => getCurrentWindow(), []);
  const isMacOS =
    typeof navigator !== "undefined" &&
    /Mac|iPod|iPhone|iPad/i.test(navigator.platform || navigator.userAgent);
  const windowControlStyle = {
    "--window-control-color": token.colorTextTertiary,
    "--window-control-hover-bg": dark ? "rgba(255, 255, 255, 0.10)" : "rgba(0, 0, 0, 0.06)",
    "--window-control-hover-color": token.colorText,
    "--window-control-pressed-bg": dark ? "rgba(255, 255, 255, 0.16)" : "rgba(0, 0, 0, 0.12)",
    "--window-control-focus": token.colorPrimary,
  } as CSSProperties;

  useEffect(() => {
    if (!isMacOS) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    const syncFullscreen = () => {
      win.isFullscreen().then((v) => {
        if (!disposed) setIsFullscreen(v);
      }).catch(() => {});
    };
    syncFullscreen();
    win.onResized(syncFullscreen).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    }).catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [isMacOS, win]);

  const refresh = async () => {
    setBusy(true);
    try {
      const msg = await api.refreshAllQuotas();
      if (msg) toast(msg);
      await reload();
    } catch (e) {
      toast(`⚠ ${t("app.quota.refreshFailed", { error: String(e) })}`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Header
      style={{
        display: "grid",
        gridTemplateColumns: "1fr auto 1fr",
        alignItems: "center",
        height: 46,
        lineHeight: "normal",
        borderBottom: `1px solid ${token.colorBorderSecondary}`,
        paddingInline: 0,
        paddingLeft: isMacOS && !isFullscreen ? 92 : 12,
        paddingRight: isMacOS ? 12 : 0,
        userSelect: "none",
        flex: "0 0 auto",
      }}
    >
      {/* Left: Sidebar toggle + drag spacer */}
      <div style={{ display: "flex", alignItems: "center", height: "100%", minWidth: 0 }}>
        <Tooltip
          title={
            hasSidebar
              ? sidebarOpen
                ? t("app.sidebar.collapse")
                : t("app.sidebar.expand")
              : t("app.sidebar.none")
          }
        >
          <Button
            size="small"
            type="text"
            icon={sidebarOpen ? <MenuFoldOutlined /> : <MenuUnfoldOutlined />}
            disabled={!hasSidebar}
            onClick={onToggleSidebar}
            style={{ opacity: hasSidebar ? 1 : 0.35 }}
          />
        </Tooltip>
        {updateInfo?.hasUpdate && (
          <Tooltip
            title={t("app.update.tooltip", {
              latest: updateInfo.latestVersion,
              current: updateInfo.currentVersion,
            })}
          >
            <Button
              size="small"
              type="text"
              onClick={() => openReleasePage(updateInfo, modal)}
              style={{
                display: "inline-flex",
                alignItems: "center",
                gap: 6,
                height: 24,
                padding: "0 10px",
                borderRadius: 999,
                fontSize: 12,
                fontWeight: 500,
                flex: "0 0 auto",
                background: dark ? "rgba(59, 130, 246, 0.14)" : "rgba(59, 130, 246, 0.10)",
                border: `1px solid ${
                  dark ? "rgba(96, 165, 250, 0.35)" : "rgba(37, 99, 235, 0.30)"
                }`,
                color: dark ? "#60A5FA" : "#1D4ED8",
              }}
            >
              <span
                className="ui-update-dot"
                style={{
                  width: 7,
                  height: 7,
                  borderRadius: "50%",
                  background: "#3B82F6",
                  boxShadow: "0 0 0 3px rgba(59, 130, 246, 0.22)",
                  flex: "0 0 auto",
                }}
              />
              <span>{t("app.update.badge")}</span>
            </Button>
          </Tooltip>
        )}
        <div data-tauri-drag-region style={{ flex: 1, height: "100%" }} />
      </div>

      {/* Center: Segmented Navigation */}
      <Segmented
        value={tab === "settings" ? "" : tab}
        onChange={(v) => onSelectTab(String(v))}
        options={navOptions}
      />

      {/* Right: Drag spacer + Action controls + Windows caption buttons */}
      <div style={{ display: "flex", alignItems: "center", justifyContent: "flex-end", height: "100%", minWidth: 0, gap: 6 }}>
        <div data-tauri-drag-region style={{ flex: 1, height: "100%" }} />

        <Space size={6} align="center">
          <Tooltip
            title={
              gatewayRunning
                ? t("app.gateway.runningTooltip", {
                    port: settings.gatewayActivePort || settings.gatewayPort,
                  })
                : t("app.gateway.stoppedTooltip")
            }
          >
            <Button
              size="small"
              type="text"
              loading={gatewayBusy}
              disabled={gatewayBusy}
              onClick={async () => {
                if (gatewayBusy) return;
                setGatewayBusy(true);
                try {
                  const msg = await api.setSetting("gatewayAutoStart", String(!gatewayRunning));
                  if (msg) toast(msg);
                  await reload();
                } catch (e) {
                  toast(`⚠ ${t("app.gateway.toggleFailed", { error: String(e) })}`);
                } finally {
                  setGatewayBusy(false);
                }
              }}
              style={{
                display: "inline-flex",
                alignItems: "center",
                gap: 6,
                height: 24,
                padding: "0 10px",
                borderRadius: 999,
                fontSize: 12,
                fontWeight: 500,
                background: gatewayRunning
                  ? dark
                    ? "rgba(34, 197, 94, 0.14)"
                    : "rgba(34, 197, 94, 0.10)"
                  : dark
                  ? "rgba(255, 255, 255, 0.06)"
                  : "rgba(0, 0, 0, 0.04)",
                border: `1px solid ${
                  gatewayRunning
                    ? dark
                      ? "rgba(74, 222, 128, 0.35)"
                      : "rgba(22, 163, 74, 0.30)"
                    : token.colorBorderSecondary
                }`,
                color: gatewayRunning
                  ? dark
                    ? "#4ADE80"
                    : "#15803D"
                  : token.colorTextSecondary,
              }}
            >
              <span
                style={{
                  width: 7,
                  height: 7,
                  borderRadius: "50%",
                  background: gatewayRunning ? "#22C55E" : token.colorTextQuaternary,
                  boxShadow: gatewayRunning ? "0 0 0 3px rgba(34, 197, 94, 0.22)" : "none",
                  flex: "0 0 auto",
                }}
              />
              <span>{gatewayRunning ? t("app.gateway.running") : t("app.gateway.stopped")}</span>
            </Button>
          </Tooltip>
          <Tooltip title={t("app.quota.refreshAll")}>
            <Button
              size="small"
              type="text"
              icon={<ReloadOutlined spin={busy} />}
              onClick={refresh}
            />
          </Tooltip>
          <Tooltip title={t("app.settings.tooltip")}>
            <Button
              size="small"
              type="text"
              icon={<SettingOutlined />}
              onClick={onToggleSettings}
              style={tab === "settings" ? { background: token.colorFillSecondary } : undefined}
            />
          </Tooltip>
        </Space>

        {!isMacOS && (
          <div
            className="window-controls"
            style={windowControlStyle}
            role="group"
            aria-label={t("app.window.controls")}
          >
            <Button
              className="window-control-button"
              type="text"
              aria-label={t("app.window.minimize")}
              icon={<MinusOutlined />}
              onClick={() => win.minimize()}
            />
            <Button
              className="window-control-button"
              type="text"
              aria-label={t("app.window.maximize")}
              icon={<BorderOutlined />}
              onClick={() => win.toggleMaximize()}
            />
            <Button
              className="window-control-button window-control-close"
              type="text"
              aria-label={t("app.window.close")}
              icon={<CloseOutlined />}
              onClick={() => win.close()}
            />
          </div>
        )}
      </div>
    </Header>
  );
}

function Shell() {
  const { settings } = useSnapshot();
  const [tab, setTab] = useState("0");
  const prevTabRef = useRef("0");
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const motion = uiMotionEnabled(settings);

  useEffect(() => {
    applyUiMotion(motion);
  }, [motion]);

  const hasSidebar = tab === "0" || tab === "1" || tab === "settings";

  const toggleSettings = useCallback(() => {
    setTab((cur) => {
      if (cur === "settings") return prevTabRef.current;
      prevTabRef.current = cur;
      return "settings";
    });
  }, []);

  // Preferences shortcut (⌘, / Ctrl+,), matching the reference app.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === ",") {
        e.preventDefault();
        toggleSettings();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [toggleSettings]);

  return (
    <Layout style={{ height: "100vh", overflow: "hidden" }}>
      <TitleBar
        tab={tab}
        onSelectTab={setTab}
        sidebarOpen={sidebarOpen}
        hasSidebar={hasSidebar}
        onToggleSidebar={() => setSidebarOpen((s) => !s)}
        onToggleSettings={toggleSettings}
      />
      <Content style={{ minHeight: 0, minWidth: 0, overflow: "hidden", display: "flex" }}>
        <div
          key={tab}
          className="ui-page"
          style={{ display: "flex", flex: 1, width: "100%", minWidth: 0, height: "100%" }}
        >
          {tab === "0" && (
            <AgentsPage
              sidebarOpen={sidebarOpen}
              onOpenPool={() => setTab("1")}
            />
          )}
          {tab === "1" && <PoolPage sidebarOpen={sidebarOpen} />}
          {tab === "2" && <McpPage />}
          {tab === "3" && <SkillsPage />}
          {tab === "4" && <AnalyticsPage />}
          {tab === "settings" && <SettingsPage sidebarOpen={sidebarOpen} />}
        </div>
      </Content>
    </Layout>
  );
}

export default function App() {
  const { settings, config } = useThemeSettings();
  const locale = normalizeLocale(settings?.language);
  return (
    <ConfigProvider locale={getAntdLocale(locale)} theme={config}>
      <I18nProvider locale={locale}>
        <AntApp message={{ top: 58 }}>
          <AppProvider>
            <Shell />
          </AppProvider>
        </AntApp>
      </I18nProvider>
    </ConfigProvider>
  );
}
