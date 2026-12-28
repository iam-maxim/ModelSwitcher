import { Tooltip } from "antd";
import type { SubscriptionSignal } from "../../api";
import { useI18n, type TranslateFn } from "../../i18n";

export function signalColor(signal: SubscriptionSignal | undefined, selected: boolean, dark: boolean): string {
  if (!signal) return selected ? "rgba(255,255,255,0.55)" : dark ? "rgba(255,255,255,0.35)" : "rgba(0,0,0,0.28)";
  if (!signal.ok) return "#991B1B";
  if (signal.latencyMs <= 100) return selected ? "#BBF7D0" : "#22C55E";
  if (signal.latencyMs <= 200) return selected ? "#BFDBFE" : "#3B82F6";
  if (signal.latencyMs <= 400) return selected ? "#FDBA74" : "#F97316";
  return selected ? "#FECACA" : "#EF4444";
}

function tooltipText(signal: SubscriptionSignal | undefined, t: TranslateFn): string {
  if (!signal) return t("pool.signal.checking");
  if (signal.ok) {
    return t("pool.signal.ok", { ms: signal.latencyMs });
  }
  return signal.message || t("pool.signal.fail");
}

// Material Symbols "nest_remote_comfort_sensor" and "sensors_off" (24dp fill),
// inlined so the status colors below apply via `fill`.
const SENSOR_PATH =
  "M9.18,19.83Q8,18.65 8,17t1.18-2.83T12,13t2.83,1.17T16,17t-1.17,2.82T12,21T9.18,19.83Zm4.24-1.41Q14,17.83 14,17t-0.59-1.41T12,15t-1.41,0.59T10,17t0.59,1.41T12,19t1.41-0.59ZM3.05,8.6L1.58,7.22q2.03-1.97 4.7-3.1T12,3t5.73,1.13t4.7,3.1L20.95,8.6Q19.18,6.93 16.9,5.96T12,5T7.1,5.96Q4.83,6.93 3.05,8.6ZM17.3,12.02q-1.05-0.95-2.4-1.49T12,10T9.11,10.54T6.7,12.02L5.23,10.65Q6.58,9.4 8.31,8.7T12,8t3.68,0.7t3.07,1.95L17.3,12.02ZM12,17Z";
const DISCONNECTED_PATH =
  "m19.775 22.625l-11.65-11.65q-.05.25-.088.5T8 12q0 .825.313 1.55t.862 1.275L7.75 16.25q-.8-.825-1.275-1.912T6 12q0-.7.15-1.35t.425-1.225L5.1 7.95q-.525.9-.812 1.913T4 12q0 1.675.625 3.125T6.35 17.65l-1.425 1.425q-1.35-1.375-2.137-3.187T2 12q0-1.55.438-2.925T3.65 6.5L1.375 4.225L2.8 2.8l18.4 18.4zm.575-5.125l-1.45-1.45q.525-.9.813-1.912T20 12q0-1.675-.625-3.125T17.65 6.35l1.425-1.425q1.35 1.35 2.138 3.163T22 12q0 1.525-.437 2.913T20.35 17.5m-2.925-2.925l-1.55-1.55q.05-.25.088-.5T16 12q0-.825-.312-1.55t-.863-1.275L16.25 7.75q.8.8 1.275 1.888T18 12q0 .7-.15 1.35t-.425 1.225";

export function signalPath(signal: SubscriptionSignal | undefined): string {
  return signal?.ok === false ? DISCONNECTED_PATH : SENSOR_PATH;
}

export function SignalIcon({
  signal,
  selected = false,
  dark = false,
}: {
  signal?: SubscriptionSignal;
  selected?: boolean;
  dark?: boolean;
}) {
  const { t } = useI18n();
  const color = signalColor(signal, selected, dark);
  const label = tooltipText(signal, t);

  return (
    <Tooltip title={label}>
      <span
        aria-label={label}
        style={{
          display: "inline-flex",
          flex: "0 0 auto",
        }}
      >
        <svg
          width={16}
          height={16}
          viewBox="0 0 24 24"
          fill={color}
          aria-hidden="true"
          style={{ display: "block" }}
        >
          <path d={signalPath(signal)} />
        </svg>
      </span>
    </Tooltip>
  );
}
