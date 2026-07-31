/**
 * Translation, shared by both shells.
 *
 * It lives in `core` rather than in either shell for the same reason the
 * formatting does: two front ends that each own their own strings drift, and
 * the Decky panel is the one nobody notices has drifted until it is packaged.
 *
 * The lookup follows the same shape as the other modules in this workspace —
 * dotted keys, `{name}` interpolation, English as the fallback — so someone who
 * has worked on one of them already knows this one.
 */

import enUS from "./locales/en-US.json" with { type: "json" };
import zhCN from "./locales/zh-CN.json" with { type: "json" };

export type Locale = "en-US" | "zh-CN";
type Messages = typeof enUS;

const messages: Record<Locale, Messages> = {
  "en-US": enUS,
  "zh-CN": zhCN as Messages,
};

/**
 * Steam reports its own language and does not go through `navigator`, so the
 * Decky panel has to be asked for it separately; everywhere else the browser
 * answer is the right one. Steam spells Simplified Chinese "schinese".
 */
declare global {
  interface Window {
    LocalizationManager?: { m_rgLocalesToUse?: string[] };
  }
}

export function detectLocale(): Locale {
  const steam =
    typeof window !== "undefined"
      ? (window.LocalizationManager?.m_rgLocalesToUse?.[0]?.toLowerCase() ?? "")
      : "";
  const browser =
    typeof navigator !== "undefined" ? (navigator.language?.toLowerCase() ?? "") : "";
  const language = steam || browser;
  return language === "schinese" || language.startsWith("zh") ? "zh-CN" : "en-US";
}

let locale: Locale = detectLocale();

export function getLocale(): Locale {
  return locale;
}

/** Set the language explicitly. Used by tests and by any future selector. */
export function setLocale(next: Locale): void {
  locale = next;
}

function lookup(source: unknown, path: string): string | undefined {
  const value = path.split(".").reduce<unknown>((current, segment) => {
    if (typeof current !== "object" || current === null) return undefined;
    return (current as Record<string, unknown>)[segment];
  }, source);
  return typeof value === "string" ? value : undefined;
}

/**
 * Translate a key, falling back to English and then to the key itself.
 *
 * A missing key returns the key rather than an empty string: a panel showing
 * `state.label.bridged` is obviously broken, whereas a blank space looks like a
 * value that happens to be empty and can survive for months.
 */
export function tOptional(
  key: string,
  values?: Record<string, string | number>,
): string | undefined {
  const value = lookup(messages[locale], key) ?? lookup(messages["en-US"], key);
  if (value === undefined) return undefined;
  return values
    ? value.replace(/\{(\w+)\}/g, (_, name: string) =>
        String(values[name] ?? `{${name}}`),
      )
    : value;
}

function translate(
  key: string,
  values?: Record<string, string | number>,
): string {
  const value = tOptional(key, values);
  if (value === undefined) {
    console.error(`[ds5bridge] missing translation key: ${key}`);
    return key;
  }
  return value;
}

export const t = translate;
