import { For } from "solid-js";
import { SECTIONS, section, goto } from "../nav";
import { conn, snapshot } from "../store";
import { chooseLocale, locale, t } from "../i18n";

const LOCALES = ["en", "zh"] as const;

/// Shown in both locales as endonyms — the standard convention for a
/// language picker, so a mis-picked dictionary can't hide the option.
const LOCALE_LABELS: Record<(typeof LOCALES)[number], string> = {
  en: "English",
  zh: "中文",
};

export function Sidebar(props: { onNavigate?: () => void }) {
  return (
    <aside class="sidebar">
      <div class="brand">
        <div class="brand-mark">SC</div>
        <div class="brand-text">
          <div class="brand-name">STACK-CHAN</div>
          <div class="brand-sub">{t("brand.sub")}</div>
        </div>
      </div>

      <nav class="nav" aria-label={t("nav.label")}>
        <For each={SECTIONS}>
          {(s) => {
            const name = () => t(`nav.${s.id}`);
            return (
              <button
                type="button"
                class="nav-item"
                classList={{ active: section() === s.id }}
                aria-current={section() === s.id ? "page" : undefined}
                aria-label={t("nav.aria", { label: name(), key: s.hotkey })}
                onClick={() => {
                  goto(s.id);
                  props.onNavigate?.();
                }}
              >
                <span class="nav-glyph" aria-hidden="true">
                  {s.glyph}
                </span>
                <span class="nav-label">{name()}</span>
                <span class="nav-key" aria-hidden="true">
                  g {s.hotkey}
                </span>
              </button>
            );
          }}
        </For>
      </nav>

      <div class="lang-switch" role="group" aria-label={t("lang.label")}>
        <For each={LOCALES}>
          {(code) => (
            <button
              type="button"
              class="lang-option"
              classList={{ active: locale() === code }}
              aria-pressed={locale() === code}
              onClick={() => chooseLocale(code)}
            >
              {LOCALE_LABELS[code]}
            </button>
          )}
        </For>
      </div>

      <div class="sidebar-foot">
        <div
          class="link-status"
          classList={{ ok: conn() === "ok", bad: conn() === "bad" }}
          role="status"
          aria-live="polite"
        >
          <span class="link-dot" aria-hidden="true" />
          <span class="link-label">
            {conn() === "ok"
              ? t("link.up")
              : conn() === "bad"
                ? t("link.bad")
                : t("link.connecting")}
          </span>
        </div>
        <div class="link-host" aria-label={t("link.host-aria")}>
          {snapshot()?.wifi.ip ?? "stackchan.local"}
        </div>
        <div class="link-hint">
          {t("link.hint.a")}
          <kbd>?</kbd>
          {t("link.hint.b")}
        </div>
      </div>
    </aside>
  );
}
