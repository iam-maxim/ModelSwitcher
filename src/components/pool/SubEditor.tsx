import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Alert, Button, Collapse, Flex, Form, Input, InputNumber, Modal, Popconfirm, Segmented, Select, Space, Switch, Typography } from "antd";
import { RightOutlined } from "@ant-design/icons";
import { useSnapshot, useToast } from "../../store";
import { useI18n } from "../../i18n";
import { api, type OAuthAccountSummary, type Subscription } from "../../api";
import { MacFormRow, useMacSurface } from "./surface";

const { Text } = Typography;

function protocolLabelToOption(protocol: string | undefined, providerDefault: string | undefined): string {
  const p = (protocol || "").trim();
  if (!p || p.includes("/") || (providerDefault && p === providerDefault)) {
    return "__default__";
  }
  const low = p.toLowerCase();
  if (low === "openai chat" || low === "openai-completions") return "openai-completions";
  if (low === "openai responses" || low === "openai-responses") return "openai-responses";
  if (low === "anthropic" || low === "anthropic-messages") return "anthropic-messages";
  return "__default__";
}

function formatExpiry(ms: number): string {
  if (!ms || ms <= 0) return "—";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return "—";
  }
}

export function SubEditor({
  open,
  sub,
  autoStartOauth,
  onClose,
  onSaved,
}: {
  open: boolean;
  sub: Subscription | null;
  autoStartOauth?: boolean;
  onClose: () => void;
  onSaved: (msg: string) => void;
}) {
  const { providers, reload } = useSnapshot();
  const toast = useToast();
  const { t } = useI18n();
  const { groupStyle, borderColor } = useMacSurface();
  const [form] = Form.useForm();
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; message: string } | null>(null);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const testSeqRef = useRef(0);
  const subIdKey = sub?.id ?? "";

  // OAuth login state (used only when provider authMode === "oauth")
  const [oauthPhase, setOauthPhase] = useState<"idle" | "starting" | "pending" | "completed" | "error">("idle");
  const [oauthSessionId, setOauthSessionId] = useState<string>("");
  const oauthSessionRef = useRef<string>("");
  const [oauthAuthUrl, setOauthAuthUrl] = useState<string>("");
  const [oauthExpiresAtMs, setOauthExpiresAtMs] = useState<number>(0);
  const [oauthRemainingSec, setOauthRemainingSec] = useState<number>(0);
  const [oauthWarning, setOauthWarning] = useState<string>("");
  const [oauthError, setOauthError] = useState<string>("");
  const [oauthSummary, setOauthSummary] = useState<OAuthAccountSummary | null>(null);
  const [manualInput, setManualInput] = useState<string>("");
  const [manualSubmitting, setManualSubmitting] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const oauthConsumedRef = useRef(false);

  const cancelPendingOauth = useCallback((sid?: string) => {
    const target = sid ?? oauthSessionRef.current;
    if (!target) return;
    if (oauthConsumedRef.current && target === oauthSessionRef.current) return;
    oauthSessionRef.current = "";
    setOauthSessionId("");
    void api.cancelXaiOauthLogin(target).catch(() => {});
  }, []);

  const resetOauthUi = useCallback(() => {
    setOauthPhase("idle");
    setOauthAuthUrl("");
    setOauthExpiresAtMs(0);
    setOauthRemainingSec(0);
    setOauthWarning("");
    setOauthError("");
    setOauthSummary(null);
    setManualInput("");
    setManualSubmitting(false);
  }, []);

  const startOauthLogin = useCallback(async () => {
    if (oauthPhase === "starting") return;
    oauthConsumedRef.current = false;
    if (oauthSessionRef.current) {
      cancelPendingOauth(oauthSessionRef.current);
    }
    setOauthPhase("starting");
    setOauthWarning("");
    setOauthError("");
    setTestResult(null);
    try {
      const res = await api.startXaiOauthLogin(sub?.id ?? null);
      if (!res.loopbackListening || !res.sessionId) {
        setOauthPhase("error");
        setOauthError(res.error || t("pool.oauth.startFailed"));
        return;
      }
      oauthSessionRef.current = res.sessionId;
      setOauthSessionId(res.sessionId);
      setOauthAuthUrl(res.authUrl);
      setOauthExpiresAtMs(res.expiresAtMs);
      setOauthRemainingSec(Math.max(0, Math.ceil((res.expiresAtMs - Date.now()) / 1000)));
      setOauthWarning(res.warning ?? "");
      setOauthPhase("pending");
    } catch (e: any) {
      setOauthPhase("error");
      setOauthError(String(e?.message ?? e));
    }
  }, [cancelPendingOauth, oauthPhase, sub?.id, t]);

  useEffect(() => {
    testSeqRef.current += 1;
    oauthConsumedRef.current = false;
    if (!open) {
      if (oauthSessionRef.current) {
        cancelPendingOauth(oauthSessionRef.current);
      }
      return;
    }
    setSaving(false);
    setTesting(false);
    setTestResult(null);
    setAdvancedOpen(false);
    resetOauthUi();
    if (sub) {
      const prov = providers.find((p) => p.id === sub.providerId);
      const provDefaultProto = prov?.protocols;
      form.setFieldsValue({
        providerId: sub.providerId,
        name: sub.name,
        endpoint: sub.endpoint,
        quotaEndpoint: sub.quotaEndpoint,
        apiKey: "",
        teamId: sub.teamId,
        projectId: sub.projectId,
        refreshMinutes: sub.refreshIntervalMinutes,
        quotaMode: sub.quotaMode,
        protocol: protocolLabelToOption(sub.protocol, provDefaultProto),
        showInFloating: sub.showInFloating,
      });
    } else {
      form.resetFields();
      const prov = providers[0];
      form.setFieldsValue({
        providerId: prov?.id ?? "deepseek",
        endpoint: prov?.endpoint ?? "",
        refreshMinutes: 15,
        quotaMode: prov?.defaultQuotaMode ?? "balance",
        protocol: "__default__",
        showInFloating: true,
      });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, subIdKey]);

  useEffect(() => {
    if (open && autoStartOauth && sub && (sub.authType === "oauth" || sub.providerId === "xai-oauth")) {
      void startOauthLogin();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, autoStartOauth, subIdKey]);

  useEffect(() => {
    return () => {
      if (oauthSessionRef.current && !oauthConsumedRef.current) {
        void api.cancelXaiOauthLogin(oauthSessionRef.current).catch(() => {});
        oauthSessionRef.current = "";
      }
    };
  }, []);

  // Poll + listen to backend event while waiting for browser OAuth callback.
  useEffect(() => {
    if (!open || oauthPhase !== "pending" || !oauthSessionId) return;
    let disposed = false;

    const applyPoll = (payload: { status: string; accountSummary?: OAuthAccountSummary; error?: string }) => {
      if (disposed) return;
      if (payload.status === "completed") {
        setOauthSummary(payload.accountSummary ?? null);
        setOauthPhase("completed");
        setOauthError("");
        setOauthWarning("");
      } else if (payload.status === "failed" || payload.status === "expired") {
        setOauthPhase("error");
        setOauthError(payload.error || t("pool.oauth.loginFailed"));
      } else if (payload.status === "cancelled") {
        setOauthPhase("idle");
      }
    };

    const pollTimer = window.setInterval(() => {
      void api.pollXaiOauthLogin(oauthSessionId).then(applyPoll).catch(() => {});
    }, 1500);

    const countdownTimer = window.setInterval(() => {
      if (oauthExpiresAtMs > 0) {
        setOauthRemainingSec(Math.max(0, Math.ceil((oauthExpiresAtMs - Date.now()) / 1000)));
      }
    }, 1000);

    let unlisten: (() => void) | undefined;
    listen<{ sessionId: string; status: string; accountSummary?: OAuthAccountSummary; error?: string }>(
      "xai-oauth-login-status",
      (ev) => {
        if (ev.payload?.sessionId === oauthSessionId) {
          applyPoll(ev.payload);
        }
      },
    )
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      window.clearInterval(pollTimer);
      window.clearInterval(countdownTimer);
      unlisten?.();
    };
  }, [open, oauthPhase, oauthSessionId, oauthExpiresAtMs, t]);

  const selectedProvider = Form.useWatch("providerId", form) ?? providers[0]?.id;
  const selectedQuotaMode = Form.useWatch("quotaMode", form) ?? "balance";
  const prov = providers.find((p) => p.id === selectedProvider);
  const isOAuth = prov?.authMode === "oauth" || selectedProvider === "xai-oauth";
  const isCustom = selectedProvider === "custom";
  const modeEndpointPlaceholder =
    prov?.endpointsByMode?.[selectedQuotaMode as "window" | "balance" | "none"] || prov?.endpoint;

  const existingOauthAuthed = Boolean(
    sub &&
      sub.providerId === selectedProvider &&
      (sub.authType === "oauth" || sub.providerId === "xai-oauth") &&
      sub.oauthInfo?.authenticated
  );
  const oauthReadyToSave = oauthPhase === "completed" || existingOauthAuthed;

  const handleClose = () => {
    cancelPendingOauth();
    onClose();
  };

  const handleCopyAuthUrl = async () => {
    if (!oauthAuthUrl) return;
    try {
      await navigator.clipboard.writeText(oauthAuthUrl);
      toast(t("common.copied"));
    } catch {
      toast(t("common.copyFailed"));
    }
  };

  const handleReopenBrowser = async () => {
    if (!oauthSessionId) return;
    try {
      await api.reopenXaiOauthLogin(oauthSessionId);
    } catch (e: any) {
      toast(`⚠ ${String(e?.message ?? e)}`);
    }
  };

  const handleManualSubmit = async () => {
    if (!oauthSessionId || !manualInput.trim() || manualSubmitting) return;
    setManualSubmitting(true);
    setOauthError("");
    try {
      const res = await api.submitXaiOauthManualCode(oauthSessionId, manualInput.trim());
      if (res.status === "completed") {
        setOauthSummary(res.accountSummary ?? null);
        setOauthPhase("completed");
        setOauthWarning("");
        setManualInput("");
      } else if (res.status === "pending" && res.error) {
        setOauthError(res.error);
      } else if (res.status === "failed" || res.status === "expired") {
        setOauthPhase("error");
        setOauthError(res.error || t("pool.oauth.loginFailed"));
      }
    } catch (e: any) {
      setOauthError(String(e?.message ?? e));
    } finally {
      setManualSubmitting(false);
    }
  };

  const handleLogoutExisting = async () => {
    if (!sub || loggingOut) return;
    setLoggingOut(true);
    try {
      const msg = await api.logoutXaiOauth(sub.id);
      toast(msg);
      resetOauthUi();
      await reload();
    } catch (e: any) {
      toast(`⚠ ${String(e?.message ?? e)}`);
    } finally {
      setLoggingOut(false);
    }
  };

  const submit = async () => {
    if (saving || testing) return;
    if (isOAuth && !oauthReadyToSave) {
      toast(`⚠ ${t("pool.oauth.mustLoginFirst")}`);
      return;
    }
    setSaving(true);
    try {
      const validated = await form.validateFields();
      const v = { ...form.getFieldsValue(true), ...validated };
      const sendSessionId = isOAuth && oauthPhase === "completed" ? oauthSessionId : undefined;
      const res = await api.saveSubscription({
        subId: sub?.id ?? "",
        providerId: v.providerId,
        name: v.name ?? "",
        endpoint: isOAuth ? "" : v.endpoint ?? "",
        quotaEndpoint: isOAuth ? "" : v.quotaEndpoint ?? "",
        apiKey: isOAuth ? "" : v.apiKey ?? "",
        teamId: isOAuth ? "" : v.teamId ?? "",
        projectId: isOAuth ? "" : v.projectId ?? "",
        refreshMinutes: Math.min(10080, Math.max(1, Math.round(Number(v.refreshMinutes ?? 15)))),
        quotaMode: isOAuth ? "none" : v.quotaMode ?? "balance",
        protocol: isOAuth ? "__default__" : v.protocol ?? "__default__",
        showInFloating: isOAuth ? false : v.showInFloating ?? true,
        oauthSessionId: sendSessionId,
      });
      if (!res?.id) {
        toast(`⚠ ${res?.toast || t("pool.editor.saveFailed")}`);
        return;
      }
      if (sendSessionId) {
        oauthConsumedRef.current = true;
        oauthSessionRef.current = "";
        setOauthSessionId("");
      }
      onSaved(res.toast);
    } catch (e: any) {
      if (e?.errorFields) return;
      toast(`⚠ ${t("pool.editor.saveError", { error: String(e?.message ?? e) })}`);
    } finally {
      setSaving(false);
    }
  };

  const testConnection = async () => {
    if (testing || saving) return;
    const seq = ++testSeqRef.current;
    setTesting(true);
    setTestResult(null);
    try {
      const v = await form.validateFields(["providerId"]);
      const values = { ...form.getFieldsValue(), ...v };
      const res = await api.testSubscriptionConnection({
        subId: sub?.id ?? "",
        providerId: values.providerId,
        endpoint: isOAuth ? "" : values.endpoint ?? "",
        apiKey: isOAuth ? "" : values.apiKey ?? "",
        quotaMode: isOAuth ? "none" : values.quotaMode ?? "balance",
        protocol: isOAuth ? "__default__" : values.protocol ?? "__default__",
        oauthSessionId: isOAuth && oauthPhase === "completed" ? oauthSessionId : undefined,
      });
      if (seq !== testSeqRef.current) return;
      setTestResult({ ok: res.ok, message: res.message });
    } catch (e: any) {
      if (seq !== testSeqRef.current) return;
      if (e?.errorFields) return;
      setTestResult({
        ok: false,
        message: t("pool.editor.testError", { error: String(e?.message ?? e) }),
      });
    } finally {
      if (seq === testSeqRef.current) {
        setTesting(false);
      }
    }
  };

  const displayAccount =
    oauthSummary?.displayAccount ||
    sub?.oauthInfo?.accountEmail ||
    sub?.oauthInfo?.accountName ||
    sub?.oauthInfo?.accountSub ||
    "—";
  const displayExpiresAt = oauthSummary?.expiresAtMs || sub?.oauthInfo?.expiresAtMs || 0;

  return (
    <Modal
      open={open}
      title={sub ? t("pool.editor.titleEdit") : t("pool.editor.titleAdd")}
      onCancel={handleClose}
      width={540}
      centered
      footer={
        <Flex justify="space-between" align="center">
          <Button
            onClick={() => void testConnection()}
            loading={testing}
            disabled={saving || (isOAuth && !oauthReadyToSave)}
          >
            {t("common.test")}
          </Button>
          <Flex gap={8}>
            <Button onClick={handleClose} disabled={saving || testing}>
              {t("common.cancel")}
            </Button>
            <Button
              type="primary"
              onClick={() => void submit()}
              loading={saving}
              disabled={testing || (isOAuth && !oauthReadyToSave)}
            >
              {t("common.save")}
            </Button>
          </Flex>
        </Flex>
      }
    >
      <Form
        form={form}
        style={{ marginTop: 12 }}
        onValuesChange={() => {
          if (testResult) setTestResult(null);
        }}
      >
        <Flex vertical gap={12}>
          <div style={{ ...groupStyle, overflow: "hidden" }}>
            <MacFormRow label={t("pool.editor.platform")}>
              <Form.Item name="providerId" rules={[{ required: true }]} style={{ marginBottom: 0 }}>
                <Select
                  size="small"
                  style={{ width: 220 }}
                  options={providers.map((p) => ({ label: p.name, value: p.id }))}
                  onChange={(id) => {
                    const np = providers.find((p) => p.id === id);
                    if (!np) return;
                    cancelPendingOauth();
                    resetOauthUi();
                    setAdvancedOpen(false);
                    const mode = np.defaultQuotaMode as "window" | "balance" | "none";
                    const ep = np.endpointsByMode?.[mode] ?? np.endpoint;
                    const switched = !!sub && sub.providerId !== id;
                    form.setFieldsValue({
                      endpoint: ep,
                      quotaMode: np.defaultQuotaMode,
                      quotaEndpoint: "",
                      protocol: "__default__",
                      teamId: "",
                      projectId: "",
                      ...(switched || np.authMode === "oauth" ? { apiKey: "" } : {}),
                    });
                  }}
                />
              </Form.Item>
            </MacFormRow>
            <MacFormRow label={t("pool.editor.displayName")} last={isOAuth}>
              <Form.Item name="name" style={{ marginBottom: 0 }}>
                <Input size="small" style={{ width: 220 }} placeholder={prov?.name} />
              </Form.Item>
            </MacFormRow>
            {!isOAuth && (
              <MacFormRow label={t("pool.editor.apiKey")} last>
                <Form.Item name="apiKey" style={{ marginBottom: 0 }}>
                  <Input.Password
                    size="small"
                    style={{ width: 280 }}
                    placeholder={
                      sub && selectedProvider === sub.providerId && sub.hasApiKey
                        ? t("pool.editor.apiKeySavedPlaceholder", { mask: sub.apiKeyMask || "••••" })
                        : sub && sub.hasApiKey
                          ? t("pool.editor.apiKeyResetPlaceholder")
                          : "sk-..."
                    }
                    autoComplete="off"
                  />
                </Form.Item>
              </MacFormRow>
            )}
          </div>

          {isOAuth && (
            <div style={{ ...groupStyle, padding: "12px 16px" }}>
              <Flex vertical gap={10}>
                <Text strong style={{ fontSize: 13 }}>{t("pool.oauth.sectionTitle")}</Text>

                {oauthPhase === "completed" || existingOauthAuthed ? (
                  <>
                    <Alert
                      type="success"
                      showIcon
                      message={t("pool.oauth.authedTitle", { account: displayAccount })}
                      description={t("pool.oauth.expiresAt", { time: formatExpiry(displayExpiresAt) })}
                    />
                    <Space size={8} wrap>
                      <Button size="small" onClick={() => void startOauthLogin()}>
                        {t("pool.oauth.reauthBtn")}
                      </Button>
                      {sub && existingOauthAuthed && (
                        <Popconfirm
                          title={t("pool.oauth.logoutConfirm")}
                          okText={t("common.confirm")}
                          cancelText={t("common.cancel")}
                          okButtonProps={{ danger: true }}
                          onConfirm={() => void handleLogoutExisting()}
                        >
                          <Button size="small" danger loading={loggingOut}>
                            {t("pool.oauth.logoutBtn")}
                          </Button>
                        </Popconfirm>
                      )}
                    </Space>
                  </>
                ) : oauthPhase === "pending" ? (
                  <>
                    <Alert
                      type="info"
                      showIcon
                      message={t("pool.oauth.waitingTitle", { seconds: oauthRemainingSec })}
                      description={oauthWarning || t("pool.oauth.waitingDesc")}
                    />
                    <Space size={8} wrap>
                      <Button size="small" onClick={() => void handleReopenBrowser()}>
                        {t("pool.oauth.reopenBtn")}
                      </Button>
                      <Button size="small" onClick={() => void handleCopyAuthUrl()}>
                        {t("pool.oauth.copyUrlBtn")}
                      </Button>
                      <Button
                        size="small"
                        onClick={() => {
                          cancelPendingOauth();
                          resetOauthUi();
                        }}
                      >
                        {t("common.cancel")}
                      </Button>
                    </Space>
                    {oauthError && <Alert type="error" showIcon message={oauthError} />}
                    <Collapse
                      size="small"
                      ghost
                      items={[
                        {
                          key: "manual",
                          label: t("pool.oauth.manualToggle"),
                          children: (
                            <Flex gap={8}>
                              <Input
                                size="small"
                                value={manualInput}
                                onChange={(e) => setManualInput(e.target.value)}
                                placeholder={t("pool.oauth.manualPlaceholder")}
                              />
                              <Button
                                size="small"
                                type="primary"
                                loading={manualSubmitting}
                                onClick={() => void handleManualSubmit()}
                              >
                                {t("pool.oauth.manualSubmit")}
                              </Button>
                            </Flex>
                          ),
                        },
                      ]}
                    />
                  </>
                ) : (
                  <>
                    <Alert
                      type="info"
                      showIcon
                      message={t("pool.oauth.noticeTitle")}
                      description={t("pool.oauth.noticeDesc")}
                    />
                    {oauthPhase === "error" && oauthError && (
                      <Alert type="error" showIcon message={oauthError} />
                    )}
                    <div>
                      <Button
                        type="primary"
                        loading={oauthPhase === "starting"}
                        onClick={() => void startOauthLogin()}
                      >
                        {t("pool.oauth.loginBtn")}
                      </Button>
                    </div>
                  </>
                )}
              </Flex>
            </div>
          )}

          {!isOAuth && isCustom && (
            <>
              <div style={{ ...groupStyle, overflow: "hidden" }}>
                <MacFormRow label={t("pool.editor.quotaMode")}>
                  <Form.Item name="quotaMode" style={{ marginBottom: 0 }}>
                    <Segmented
                      size="small"
                      options={[
                        { label: t("pool.editor.quotaWindow"), value: "window" },
                        { label: t("pool.editor.quotaBalance"), value: "balance" },
                        { label: t("pool.editor.quotaNone"), value: "none" },
                      ]}
                      onChange={(nextMode) => {
                        if (!prov?.endpointsByMode) return;
                        const cur = String(form.getFieldValue("endpoint") ?? "").trim();
                        const known = new Set(
                          [
                            "",
                            prov.endpoint,
                            prov.endpointsByMode.window,
                            prov.endpointsByMode.balance,
                            prov.endpointsByMode.none,
                          ].filter((v) => v !== undefined)
                        );
                        const nextEp = prov.endpointsByMode[nextMode as "window" | "balance" | "none"];
                        if (nextEp !== undefined && known.has(cur)) {
                          form.setFieldValue("endpoint", nextEp);
                        }
                      }}
                    />
                  </Form.Item>
                </MacFormRow>
                <MacFormRow label={t("pool.editor.protocol")}>
                  <Form.Item name="protocol" style={{ marginBottom: 0 }}>
                    <Segmented
                      size="small"
                      options={[
                        { label: t("common.default"), value: "__default__" },
                        { label: "Chat", value: "openai-completions" },
                        { label: "Responses", value: "openai-responses" },
                        { label: "Anthropic", value: "anthropic-messages" },
                      ]}
                    />
                  </Form.Item>
                </MacFormRow>
                <MacFormRow label={t("pool.editor.refreshInterval")}>
                  <Flex align="center" gap={6}>
                    <Form.Item name="refreshMinutes" style={{ marginBottom: 0 }}>
                      <InputNumber size="small" min={1} max={10080} precision={0} style={{ width: 72 }} />
                    </Form.Item>
                    <Text type="secondary" style={{ fontSize: 12 }}>{t("pool.editor.minutes")}</Text>
                  </Flex>
                </MacFormRow>
                <MacFormRow label={t("pool.editor.showInFloating")} last>
                  <Form.Item name="showInFloating" valuePropName="checked" style={{ marginBottom: 0 }}>
                    <Switch size="small" />
                  </Form.Item>
                </MacFormRow>
              </div>

              <div style={{ ...groupStyle, overflow: "hidden" }}>
                <MacFormRow label="API Base URL">
                  <Form.Item name="endpoint" style={{ marginBottom: 0 }}>
                    <Input size="small" style={{ width: 280 }} placeholder={modeEndpointPlaceholder} />
                  </Form.Item>
                </MacFormRow>
                <MacFormRow label={t("pool.editor.quotaUrl")}>
                  <Form.Item name="quotaEndpoint" style={{ marginBottom: 0 }}>
                    <Input size="small" style={{ width: 280 }} placeholder={t("pool.editor.quotaUrlPlaceholder")} />
                  </Form.Item>
                </MacFormRow>
                <MacFormRow label="Project / Team ID" last>
                  <Flex gap={8} style={{ width: 280 }}>
                    <Form.Item name="projectId" style={{ marginBottom: 0, flex: 1 }}>
                      <Input size="small" placeholder={t("pool.editor.projectIdPlaceholder")} />
                    </Form.Item>
                    <Form.Item name="teamId" style={{ marginBottom: 0, flex: 1 }}>
                      <Input size="small" placeholder={t("pool.editor.teamIdPlaceholder")} />
                    </Form.Item>
                  </Flex>
                </MacFormRow>
              </div>
            </>
          )}

          {!isOAuth && !isCustom && (
            <>
              <div style={{ ...groupStyle, overflow: "hidden" }}>
                <MacFormRow label={t("pool.editor.refreshInterval")}>
                  <Flex align="center" gap={6}>
                    <Form.Item name="refreshMinutes" style={{ marginBottom: 0 }}>
                      <InputNumber size="small" min={1} max={10080} precision={0} style={{ width: 72 }} />
                    </Form.Item>
                    <Text type="secondary" style={{ fontSize: 12 }}>{t("pool.editor.minutes")}</Text>
                  </Flex>
                </MacFormRow>
                <MacFormRow label={t("pool.editor.showInFloating")} last>
                  <Form.Item name="showInFloating" valuePropName="checked" style={{ marginBottom: 0 }}>
                    <Switch size="small" />
                  </Form.Item>
                </MacFormRow>
              </div>

              <div style={{ ...groupStyle, overflow: "hidden" }}>
                <button
                  type="button"
                  aria-expanded={advancedOpen}
                  onClick={() => setAdvancedOpen((prev) => !prev)}
                  style={{
                    width: "100%",
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    padding: "9px 14px",
                    border: "none",
                    borderBottom: advancedOpen ? `1px solid ${borderColor}` : "none",
                    background: "transparent",
                    cursor: "pointer",
                    color: "inherit",
                  }}
                >
                  <Text type="secondary" style={{ fontSize: 13 }}>
                    {t("pool.editor.advancedSettings")}
                  </Text>
                  <RightOutlined
                    style={{
                      fontSize: 11,
                      opacity: 0.6,
                      transform: advancedOpen ? "rotate(90deg)" : "rotate(0deg)",
                      transition: "transform 0.15s ease",
                    }}
                  />
                </button>
                <div style={{ display: advancedOpen ? "block" : "none" }}>
                  <MacFormRow label={t("pool.editor.quotaMode")}>
                    <Form.Item name="quotaMode" style={{ marginBottom: 0 }}>
                      <Segmented
                        size="small"
                        options={[
                          { label: t("pool.editor.quotaWindow"), value: "window" },
                          { label: t("pool.editor.quotaBalance"), value: "balance" },
                          { label: t("pool.editor.quotaNone"), value: "none" },
                        ]}
                        onChange={(nextMode) => {
                          if (!prov?.endpointsByMode) return;
                          const cur = String(form.getFieldValue("endpoint") ?? "").trim();
                          const known = new Set(
                            [
                              "",
                              prov.endpoint,
                              prov.endpointsByMode.window,
                              prov.endpointsByMode.balance,
                              prov.endpointsByMode.none,
                            ].filter((v) => v !== undefined)
                          );
                          const nextEp = prov.endpointsByMode[nextMode as "window" | "balance" | "none"];
                          if (nextEp !== undefined && known.has(cur)) {
                            form.setFieldValue("endpoint", nextEp);
                          }
                        }}
                      />
                    </Form.Item>
                  </MacFormRow>
                  <MacFormRow label={t("pool.editor.protocol")}>
                    <Form.Item name="protocol" style={{ marginBottom: 0 }}>
                      <Segmented
                        size="small"
                        options={[
                          { label: t("common.default"), value: "__default__" },
                          { label: "Chat", value: "openai-completions" },
                          { label: "Responses", value: "openai-responses" },
                          { label: "Anthropic", value: "anthropic-messages" },
                        ]}
                      />
                    </Form.Item>
                  </MacFormRow>
                  <MacFormRow label="API Base URL">
                    <Form.Item name="endpoint" style={{ marginBottom: 0 }}>
                      <Input size="small" style={{ width: 280 }} placeholder={modeEndpointPlaceholder} />
                    </Form.Item>
                  </MacFormRow>
                  <MacFormRow label={t("pool.editor.quotaUrl")}>
                    <Form.Item name="quotaEndpoint" style={{ marginBottom: 0 }}>
                      <Input size="small" style={{ width: 280 }} placeholder={t("pool.editor.quotaUrlPlaceholder")} />
                    </Form.Item>
                  </MacFormRow>
                  <MacFormRow label="Project / Team ID" last>
                    <Flex gap={8} style={{ width: 280 }}>
                      <Form.Item name="projectId" style={{ marginBottom: 0, flex: 1 }}>
                        <Input size="small" placeholder={t("pool.editor.projectIdPlaceholder")} />
                      </Form.Item>
                      <Form.Item name="teamId" style={{ marginBottom: 0, flex: 1 }}>
                        <Input size="small" placeholder={t("pool.editor.teamIdPlaceholder")} />
                      </Form.Item>
                    </Flex>
                  </MacFormRow>
                </div>
              </div>
            </>
          )}

          {testResult && (
            <Alert
              type={testResult.ok ? "success" : "error"}
              showIcon
              message={testResult.ok ? t("pool.editor.testOk") : t("pool.editor.testFail")}
              description={testResult.message}
            />
          )}
        </Flex>
      </Form>
    </Modal>
  );
}
