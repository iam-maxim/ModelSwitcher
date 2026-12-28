import { createContext, useContext, useEffect, useMemo, type ReactNode } from "react";
import type { Locale } from "antd/es/locale";
import antdZhCN from "antd/locale/zh_CN";
import antdZhTW from "antd/locale/zh_TW";
import antdEnUS from "antd/locale/en_US";
import antdJaJP from "antd/locale/ja_JP";
import antdKoKR from "antd/locale/ko_KR";
import antdFrFR from "antd/locale/fr_FR";
import antdDeDE from "antd/locale/de_DE";
import { DEFAULT_LOCALE, LOCALE_OPTIONS, normalizeLocale, type AppLocale } from "./types";
import { zhCN, type MessageKey, type Messages } from "./locales/zh-CN";
import { zhTW } from "./locales/zh-TW";
import { en } from "./locales/en";
import { ja } from "./locales/ja";
import { ko } from "./locales/ko";
import { fr } from "./locales/fr";
import { de } from "./locales/de";

export type { AppLocale, MessageKey, Messages };
export { DEFAULT_LOCALE, LOCALE_OPTIONS, normalizeLocale };

export type TranslateParams = Record<string, string | number>;
export type TranslateFn = (key: MessageKey, params?: TranslateParams) => string;

const DICTIONARIES: Record<AppLocale, Messages> = {
  "zh-CN": zhCN,
  "zh-TW": zhTW,
  en,
  ja,
  ko,
  fr,
  de,
};

const ANTD_LOCALES: Record<AppLocale, Locale> = {
  "zh-CN": antdZhCN,
  "zh-TW": antdZhTW,
  en: antdEnUS,
  ja: antdJaJP,
  ko: antdKoKR,
  fr: antdFrFR,
  de: antdDeDE,
};

let currentLocale: AppLocale = DEFAULT_LOCALE;

export function getAntdLocale(locale: AppLocale): Locale {
  return ANTD_LOCALES[locale] ?? antdZhCN;
}

export function translate(locale: AppLocale, key: MessageKey, params?: TranslateParams): string {
  const dict = DICTIONARIES[locale] ?? zhCN;
  let template: string = dict[key] ?? zhCN[key] ?? key;
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      template = template.split(`{{${k}}}`).join(String(v));
    }
  }
  return template;
}

export function translateCurrent(key: MessageKey, params?: TranslateParams): string {
  return translate(currentLocale, key, params);
}

export function getCurrentLocale(): AppLocale {
  return currentLocale;
}

type I18nCtxValue = {
  locale: AppLocale;
  t: TranslateFn;
};

const I18nCtx = createContext<I18nCtxValue>({
  locale: DEFAULT_LOCALE,
  t: (key, params) => translate(DEFAULT_LOCALE, key, params),
});

export function I18nProvider({
  locale,
  children,
}: {
  locale: AppLocale;
  children: ReactNode;
}) {
  currentLocale = locale;

  useEffect(() => {
    currentLocale = locale;
    if (typeof document !== "undefined") {
      document.documentElement.lang = locale;
    }
  }, [locale]);

  const value = useMemo<I18nCtxValue>(
    () => ({
      locale,
      t: (key, params) => translate(locale, key, params),
    }),
    [locale],
  );

  return <I18nCtx.Provider value={value}>{children}</I18nCtx.Provider>;
}

export function useI18n(): I18nCtxValue {
  return useContext(I18nCtx);
}
