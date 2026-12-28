import { describe, expect, test } from "bun:test";
import type { SubscriptionSignal } from "../src/api";
import { signalColor, signalPath } from "../src/components/pool/SignalIcon";

function signal(latencyMs: number): SubscriptionSignal {
  return { subId: "sub", ok: true, message: "", latencyMs };
}

describe("signalColor", () => {
  const bands: Array<[number, string]> = [
    [0, "#22C55E"],
    [100, "#22C55E"],
    [101, "#3B82F6"],
    [200, "#3B82F6"],
    [201, "#F97316"],
    [400, "#F97316"],
    [401, "#EF4444"],
  ];

  test.each(bands)("%d ms uses %s", (latencyMs, color) => {
    expect(signalColor(signal(latencyMs), false, false)).toBe(color);
  });

  const selectedBands: Array<[number, string]> = [
    [100, "#BBF7D0"],
    [101, "#BFDBFE"],
    [200, "#BFDBFE"],
    [201, "#FDBA74"],
    [400, "#FDBA74"],
    [401, "#FECACA"],
  ];

  test.each(selectedBands)("selected row at %d ms uses %s", (latencyMs, color) => {
    expect(signalColor(signal(latencyMs), true, false)).toBe(color);
  });

  test("checking and failed signals keep their status colors", () => {
    expect(signalColor(undefined, false, false)).toBe("rgba(0,0,0,0.28)");
    expect(signalColor(undefined, false, true)).toBe("rgba(255,255,255,0.35)");
    expect(signalColor(undefined, true, false)).toBe("rgba(255,255,255,0.55)");
    expect(signalColor({ ...signal(50), ok: false }, false, false)).toBe("#991B1B");
    expect(signalColor({ ...signal(50), ok: false }, true, false)).toBe("#991B1B");
  });

  test("failed signals use the disconnected icon", () => {
    const connectedPath = signalPath(signal(50));
    expect(signalPath({ ...signal(0), ok: false })).not.toBe(connectedPath);
    expect(signalPath(undefined)).toBe(connectedPath);
  });
});
