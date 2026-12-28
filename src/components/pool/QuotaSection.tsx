import { Alert, Button, Flex, Progress, Space, Typography } from "antd";
import { ReloadOutlined, LoginOutlined } from "@ant-design/icons";
import { useQuotaView } from "../../store";
import { useI18n } from "../../i18n";
import { formatResetCountdown } from "../../utils/format";
import type { Subscription } from "../../api";
import { useMacSurface } from "./surface";

const { Text } = Typography;

export function isOAuthSub(sub: Subscription): boolean {
  return sub.authType === "oauth" || sub.providerId === "xai-oauth";
}

function formatOAuthAccount(sub: Subscription): string {
  const info = sub.oauthInfo;
  if (!info) return "";
  return info.accountEmail || info.accountName || info.accountSub || "";
}

function formatMsTime(ms: number): string {
  if (!ms || ms <= 0) return "—";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return "—";
  }
}

export function quotaColor(percent: number, remaining: boolean) {
  return remaining
    ? percent >= 60 ? "#30D158" : percent >= 25 ? "#FF9F0A" : "#FF453A"
    : percent <= 60 ? "#30D158" : percent <= 75 ? "#FF9F0A" : "#FF453A";
}

export function SubSummary({ sub, selected }: { sub: Subscription; selected: boolean }) {
  const { display, label, remaining } = useQuotaView();
  const { t } = useI18n();

  if (isOAuthSub(sub)) {
    const info = sub.oauthInfo;
    if (info?.status === "unavailable") {
      return <>{t("pool.oauth.statusUnavailable")}</>;
    }
    if (info?.status === "quarantined") {
      return <>{t("pool.oauth.statusRelogin")}</>;
    }
    if (info?.authenticated) {
      const acct = formatOAuthAccount(sub);
      return <>{acct ? t("pool.oauth.summaryAuthedWithAccount", { account: acct }) : t("pool.oauth.summaryAuthed")}</>;
    }
    return <>{t("pool.oauth.statusUnauthed")}</>;
  }

  const validWindows = sub.windows.filter((w) => w.remainingPercent >= 0);
  const isFiveHour = (w: (typeof validWindows)[number]) =>
    w.period === "5h" || /5\s*(?:小时|h)/i.test(w.label);
  const isMonthly = (w: (typeof validWindows)[number]) =>
    w.period === "monthly" || /月/.test(w.label);
  const isWeekly = (w: (typeof validWindows)[number]) =>
    w.period === "weekly" || /周/.test(w.label);
  // 默认按 5 小时、月度、周度回退；归零项仍是有效额度数据。
  const primaryWindow =
    validWindows.find(isFiveHour) ??
    validWindows.find(isMonthly) ??
    validWindows.find(isWeekly) ??
    validWindows[0];
  const percentMetric = sub.cardMetrics.find((m) => m.kind === "percent" && m.remainingPercent >= 0);
  const percent = primaryWindow?.remainingPercent ?? percentMetric?.remainingPercent;

  if (percent !== undefined) {
    const shownPercent = display(percent);
    const metricLabel = primaryWindow?.label ?? percentMetric?.label ?? t("pool.quota.defaultLabel");
    const percentColor = selected ? "#FFFFFF" : quotaColor(shownPercent, remaining);
    return (
      <Flex align="center" gap={6} style={{ minWidth: 0 }}>
        <span style={{ flexShrink: 0, whiteSpace: "nowrap" }}>{metricLabel} {label}</span>
        <Progress
          percent={shownPercent}
          showInfo={false}
          size="small"
          strokeColor={percentColor}
          railColor={selected ? "rgba(255,255,255,0.28)" : "rgba(127,127,127,0.2)"}
          style={{ flex: 1, minWidth: 24, margin: 0 }}
        />
        <span style={{ flexShrink: 0, minWidth: 32, textAlign: "right", color: percentColor, fontVariantNumeric: "tabular-nums" }}>
          {shownPercent}%
        </span>
      </Flex>
    );
  }

  if (sub.cardMetrics?.[0]?.value) return <>{sub.cardMetrics[0].value}</>;
  return <>{sub.balanceText || t("pool.quota.pendingQuery")}</>;
}

export function QuotaSection({
  sub,
  onRefreshOauth,
  onReloginOauth,
}: {
  sub: Subscription;
  onRefreshOauth?: () => void;
  onReloginOauth?: () => void;
}) {
  const { display, label, remaining } = useQuotaView();
  const { t } = useI18n();
  const { token, borderColor, groupStyle, pillBg } = useMacSurface();

  if (isOAuthSub(sub)) {
    const info = sub.oauthInfo;
    const statusText =
      info?.status === "authenticated"
        ? t("pool.oauth.statusAuthed")
        : info?.status === "quarantined"
          ? t("pool.oauth.statusRelogin")
          : info?.status === "unavailable"
            ? t("pool.oauth.statusUnavailable")
            : t("pool.oauth.statusUnauthed");
    const acct = formatOAuthAccount(sub) || "—";
    return (
      <div style={{ ...groupStyle, padding: "14px 16px" }}>
        <Flex vertical gap={12}>
          <Flex justify="space-between" align="center" wrap gap={8}>
            <Text strong style={{ fontSize: 13 }}>{t("pool.oauth.cardTitle")}</Text>
            <Space size={8}>
              {onRefreshOauth && info?.authenticated && (
                <Button size="small" icon={<ReloadOutlined />} onClick={onRefreshOauth}>
                  {t("pool.oauth.refreshTokenBtn")}
                </Button>
              )}
              {onReloginOauth && (
                <Button size="small" type="primary" icon={<LoginOutlined />} onClick={onReloginOauth}>
                  {t("pool.oauth.reauthBtn")}
                </Button>
              )}
            </Space>
          </Flex>
          <Flex gap={24} wrap>
            <Flex vertical gap={2}>
              <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldAuthType")}</Text>
              <Text strong style={{ fontSize: 13 }}>xAI OAuth 2.0 (PKCE)</Text>
            </Flex>
            <Flex vertical gap={2}>
              <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldAccount")}</Text>
              <Text strong style={{ fontSize: 13 }}>{acct}</Text>
            </Flex>
            <Flex vertical gap={2}>
              <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldStatus")}</Text>
              <Text strong style={{ fontSize: 13 }}>{statusText}</Text>
            </Flex>
            <Flex vertical gap={2}>
              <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldExpires")}</Text>
              <Text strong style={{ fontSize: 13 }}>{formatMsTime(info?.expiresAtMs ?? 0)}</Text>
            </Flex>
            <Flex vertical gap={2}>
              <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldLastRefresh")}</Text>
              <Text strong style={{ fontSize: 13 }}>{formatMsTime(info?.lastRefreshAtMs ?? 0)}</Text>
            </Flex>
            {info?.subscriptionTier ? (
              <Flex vertical gap={2}>
                <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldTier")}</Text>
                <Text strong style={{ fontSize: 13 }}>{info.subscriptionTier}</Text>
              </Flex>
            ) : null}
            {info?.lastRateLimitedAtMs && info.lastRateLimitedAtMs > 0 ? (
              <Flex vertical gap={2}>
                <Text type="secondary" style={{ fontSize: 11 }}>{t("pool.oauth.fieldLastRateLimited")}</Text>
                <Text strong style={{ fontSize: 13, color: "#FF9F0A" }}>{formatMsTime(info.lastRateLimitedAtMs)}</Text>
              </Flex>
            ) : null}
          </Flex>
          {info?.lastError ? (
            <Alert type="warning" showIcon message={info.lastError} />
          ) : null}
        </Flex>
      </div>
    );
  }

  if (sub.isNoQuota) {
    return (
      <div style={{ ...groupStyle, padding: "12px 16px" }}>
        <Flex align="center" justify="space-between">
          <Text type="secondary" style={{ fontSize: 13 }}>{t("pool.quota.billingMode")}</Text>
          <Text style={{ fontSize: 13 }}>{t("pool.quota.customNoQuota")}</Text>
        </Flex>
      </div>
    );
  }

  const hasBalanceData = Boolean(sub.balanceText);
  const windows = sub.windows.length
    ? sub.windows
    : sub.isWindowMode && !hasBalanceData
    ? [
        { label: t("pool.quota.win5h"), remainingPercent: -1, resetText: t("pool.quota.winHint") },
        { label: t("pool.quota.winWeekMonth"), remainingPercent: -1, resetText: t("pool.quota.winHint") },
      ]
    : [];

  const showBalance = hasBalanceData && (!sub.isWindowMode || sub.windows.length === 0);
  const mergeBalanceWithMetrics = windows.length === 0 && showBalance;

  return (
    <>
      {mergeBalanceWithMetrics ? (
        <div style={{ ...groupStyle, overflow: "hidden" }}>
          <div
            style={{
              padding: "12px 16px",
              borderBottom: sub.statusMetrics.length > 0 ? `1px solid ${borderColor}` : "none",
            }}
          >
            <Flex vertical gap={2}>
              <Text type="secondary" style={{ fontSize: 12 }}>{t("pool.quota.availableBalance")}</Text>
              <Text strong style={{ fontSize: 20, lineHeight: "28px" }}>
                {sub.balanceText}
              </Text>
            </Flex>
          </div>
          {sub.statusMetrics.length > 0 && (
            <div style={{ padding: "12px 16px" }}>
              <Flex gap={28} wrap>
                {sub.statusMetrics.map((m, i) => (
                  <Flex key={i} vertical gap={2}>
                    <Text type="secondary" style={{ fontSize: 11 }}>{m.label}</Text>
                    <Text strong style={{ fontSize: 13 }}>{m.value}</Text>
                  </Flex>
                ))}
              </Flex>
            </div>
          )}
        </div>
      ) : (
        <>
          {(windows.length > 0 || showBalance) && (
            <div
              style={{
                display: "grid",
                gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))",
                gap: 12,
              }}
            >
              {windows.map((w, i) => {
                const has = w.remainingPercent >= 0;
                const p = has ? Math.max(0, Math.min(100, display(w.remainingPercent))) : 0;
                return (
                  <div key={i} style={{ ...groupStyle, padding: "12px 16px" }}>
                    <Flex justify="space-between" align="center">
                      <Text type="secondary" style={{ fontSize: 12 }}>{w.label}</Text>
                      <Text strong style={{ fontSize: 13, color: has ? quotaColor(p, remaining) : token.colorTextTertiary }}>
                        {has ? `${label} ${p}%` : t("pool.quota.pendingRefresh")}
                      </Text>
                    </Flex>
                    <Progress
                      percent={has ? p : 0}
                      showInfo={false}
                      size={["100%", 6]}
                      strokeColor={has ? quotaColor(p, remaining) : undefined}
                      railColor={pillBg}
                      status={has ? "normal" : "exception"}
                      style={{ margin: "8px 0 6px" }}
                    />
                    <Text type="secondary" style={{ fontSize: 11 }}>{w.resetText ? formatResetCountdown(w.resetText) : "—"}</Text>
                  </div>
                );
              })}
              {showBalance && (
                <div style={{ ...groupStyle, padding: "12px 16px" }}>
                  <Flex vertical justify="space-between" style={{ height: "100%" }}>
                    <Text type="secondary" style={{ fontSize: 12 }}>{t("pool.quota.availableBalance")}</Text>
                    <Text strong style={{ fontSize: 20, lineHeight: "28px", marginTop: 4 }}>
                      {sub.balanceText}
                    </Text>
                  </Flex>
                </div>
              )}
            </div>
          )}

          {sub.statusMetrics.length > 0 && (
            <div style={{ ...groupStyle, padding: "12px 16px" }}>
              <Flex gap={28} wrap>
                {sub.statusMetrics.map((m, i) => (
                  <Flex key={i} vertical gap={2}>
                    <Text type="secondary" style={{ fontSize: 11 }}>{m.label}</Text>
                    <Text strong style={{ fontSize: 13 }}>{m.value}</Text>
                  </Flex>
                ))}
              </Flex>
            </div>
          )}
        </>
      )}
    </>
  );
}
