export type AppLocale = "zh-CN" | "zh-TW" | "en" | "ja" | "ko" | "fr" | "de";

export const DEFAULT_LOCALE: AppLocale = "zh-CN";

export const LOCALE_OPTIONS: { value: AppLocale; label: string }[] = [
  { value: "zh-CN", label: "简体中文" },
  { value: "zh-TW", label: "繁體中文" },
  { value: "en", label: "English" },
  { value: "ja", label: "日本語" },
  { value: "ko", label: "한국어" },
  { value: "fr", label: "Français" },
  { value: "de", label: "Deutsch" },
];

const SUPPORTED_SET = new Set<string>(LOCALE_OPTIONS.map((o) => o.value));

export function normalizeLocale(raw?: string | null): AppLocale {
  if (raw && SUPPORTED_SET.has(raw)) {
    return raw as AppLocale;
  }
  return DEFAULT_LOCALE;
}
