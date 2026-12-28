import type { ModelSpec } from "../../api";
import { translateCurrent, type TranslateFn } from "../../i18n";

/** 将模型上下文长度（单位 K）格式化为紧凑标签，例如 200K、1M。 */
export function formatContextLimit(contextLimitK: number): string {
  if (!Number.isFinite(contextLimitK) || contextLimitK <= 0) return "";
  if (contextLimitK >= 1000) {
    const m = contextLimitK / 1000;
    return `${Number.isInteger(m) ? m : +m.toFixed(1)}M`;
  }
  return `${contextLimitK}K`;
}

/** 提取用于模型选择卡片展示的紧凑能力标签。 */
export function getModelCapabilityTags(
  model: ModelSpec,
  t: TranslateFn = translateCurrent,
): {
  label: string;
  tooltip?: string;
}[] {
  const modalityLabels: Record<string, string> = {
    text: t("meta.text"),
    image: t("meta.image"),
    video: t("meta.video"),
    audio: t("meta.audio"),
    pdf: "PDF",
  };
  const tags: { label: string; tooltip?: string }[] = [];
  const mods = (model.inputModalities ?? []).map((m) => m.toLowerCase());
  const richMods = mods.filter((m) => m !== "text");

  if (richMods.length > 0) {
    for (const mod of richMods) {
      tags.push({ label: modalityLabels[mod] ?? mod });
    }
  } else if (mods.includes("text")) {
    tags.push({ label: modalityLabels.text });
  }

  const reasoning = (model.reasoningLevels ?? []).filter(
    (lv) => lv.toLowerCase() !== "none"
  );
  if (reasoning.length > 0) {
    tags.push({
      label: t("meta.thinking"),
      tooltip: t("meta.thinkingTooltip", { levels: reasoning.join(" / ") }),
    });
  }

  return tags;
}
