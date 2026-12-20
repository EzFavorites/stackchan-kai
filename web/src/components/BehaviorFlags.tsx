import { For, Show, createSignal, onMount } from "solid-js";
import { authedFetch } from "../auth";
import { locale, t } from "../i18n";
import { showToast } from "../store";
import type { Settings as SettingsType } from "../types";

// Field vocabulary mirrors `BehaviorFlagUpdate` in
// `crates/stackchan-net/src/http_command.rs` — the four booleans
// POST /behavior accepts. Reboot-only fields (wake_word_*) stay
// behind PUT /settings on the System page.
const FLAGS = [
  { field: "soliloquy_enabled", key: "flags.soliloquy" },
  { field: "hourly_chime_enabled", key: "flags.hourly_chime" },
  { field: "battery_icon_enabled", key: "flags.battery_icon" },
  { field: "toast_overlay_enabled", key: "flags.toast_overlay" },
] as const;

type FlagField = (typeof FLAGS)[number]["field"];
type FlagState = Record<FlagField, boolean>;

export function BehaviorFlags() {
  const [flags, setFlags] = createSignal<FlagState | null>(null);
  const [loadFailed, setLoadFailed] = createSignal(false);

  const load = async () => {
    setLoadFailed(false);
    try {
      const res = await fetch("/settings");
      if (!res.ok) {
        setLoadFailed(true);
        if (res.status === 503) {
          showToast(t("toast.flags.unavailable"), true);
        } else {
          showToast(t("toast.get_settings", { status: res.status }), true);
        }
        return;
      }
      const c = (await res.json()) as SettingsType;
      setFlags({
        soliloquy_enabled: c.behavior.soliloquy_enabled,
        hourly_chime_enabled: c.behavior.hourly_chime_enabled,
        battery_icon_enabled: c.behavior.battery_icon_enabled,
        toast_overlay_enabled: c.behavior.toast_overlay_enabled,
      });
    } catch (e) {
      setLoadFailed(true);
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  onMount(load);

  const toggle = async (flag: (typeof FLAGS)[number], value: boolean): Promise<boolean> => {
    try {
      const res = await authedFetch("/behavior", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ field: flag.field, value }),
      });
      if (!res.ok) {
        const text = await res.text().catch(() => "");
        throw new Error(`${res.status}: ${text || res.statusText}`);
      }
      setFlags((curr) => (curr ? { ...curr, [flag.field]: value } : curr));
      const reply = (await res.json().catch(() => ({}))) as { reboot_required?: boolean };
      // English keeps the raw field id (as before); zh substitutes the
      // translated row label so the toast stays fully localized.
      const fieldLabel = locale() === "en" ? flag.field : t(flag.key);
      showToast(
        reply.reboot_required
          ? t(value ? "toast.flag.on-reboot" : "toast.flag.off-reboot", { field: fieldLabel })
          : t(value ? "toast.flag.on" : "toast.flag.off", { field: fieldLabel }),
      );
      return true;
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
      return false;
    }
  };

  return (
    <section>
      <h2>{t("flags.title")}</h2>
      <Show
        when={flags()}
        fallback={
          <Show when={loadFailed()} fallback={<small>{t("flags.loading")}</small>}>
            <small>
              {t("flags.unavailable")}{" "}
              <button type="button" onClick={() => void load()}>
                {t("flags.retry")}
              </button>
            </small>
          </Show>
        }
      >
        {(f) => (
          <div class="btn-row">
            <For each={FLAGS}>
              {(flag) => (
                <label>
                  <input
                    type="checkbox"
                    checked={f()[flag.field]}
                    onChange={(e) => {
                      const el = e.currentTarget;
                      void toggle(flag, el.checked).then((ok) => {
                        if (!ok) el.checked = f()[flag.field];
                      });
                    }}
                  />
                  {t(flag.key)}
                </label>
              )}
            </For>
          </div>
        )}
      </Show>
      <small>
        {t("flags.hint.a")}
        <code>STACKCHAN.RON</code>
        {t("flags.hint.b")}
        <code>reboot_required</code>
        {t("flags.hint.c")}
      </small>
    </section>
  );
}
