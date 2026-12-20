import { For, createSignal } from "solid-js";
import { postJson } from "../auth";
import { showToast } from "../store";
import { t, wireButton, wireLabel } from "../i18n";

const PHRASES = [
  "wake_chirp",
  "pickup_chirp",
  "startle_chirp",
  "low_battery_chirp",
  "camera_mode_entered_chirp",
  "camera_mode_exited_chirp",
  "greeting",
  "acknowledge_name",
  "battery_low",
] as const;

const LOCALES = ["en", "ja", "zh"] as const;

export function Speak() {
  const [phrase, setPhrase] = createSignal<(typeof PHRASES)[number]>("greeting");
  const [locale, setLocale] = createSignal<(typeof LOCALES)[number]>("en");
  const [busy, setBusy] = createSignal(false);

  const send = async () => {
    if (busy()) return;
    setBusy(true);
    try {
      await postJson("/speak", { phrase: phrase(), locale: locale() });
      showToast(
        t("toast.speak", { phrase: wireLabel("phrase", phrase()), locale: wireLabel("locale", locale()) }),
      );
    } catch (e) {
      showToast((e as Error).message, true);
    } finally {
      setBusy(false);
    }
  };

  return (
    <section>
      <h2>{t("speak.title")}</h2>
      <div class="grid grid-2">
        <label>
          {t("speak.phrase")}
          <select
            onChange={(e) => setPhrase(e.currentTarget.value as (typeof PHRASES)[number])}
          >
            <For each={PHRASES}>
              {(p) => (
                <option value={p} selected={p === phrase()}>
                  {wireButton("phrase", p)}
                </option>
              )}
            </For>
          </select>
        </label>
        <label>
          {t("speak.locale")}
          <select
            onChange={(e) => setLocale(e.currentTarget.value as (typeof LOCALES)[number])}
          >
            <For each={LOCALES}>
              {(l) => (
                <option value={l} selected={l === locale()}>
                  {wireLabel("locale", l)}
                </option>
              )}
            </For>
          </select>
        </label>
      </div>
      <div class="btn-row" style="margin-top:8px">
        <button
          type="button"
          class="btn-primary"
          classList={{ "is-loading": busy() }}
          aria-busy={busy()}
          aria-disabled={busy()}
          onClick={send}
        >
          {t("speak.button")}
        </button>
      </div>
      <small>{t("speak.hint")}</small>
    </section>
  );
}
