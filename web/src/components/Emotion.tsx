import { For, createSignal } from "solid-js";
import { postJson } from "../auth";
import { resetEmotion } from "../actions";
import { showToast } from "../store";
import { t, wireLabel, wireButton } from "../i18n";

// Wire-string vocabulary mirrors `Emotion::wire_str` in
// `crates/stackchan-core/src/emotion.rs`. Order is the reading order in
// the dashboard, not the wire-byte order — keep originals first so
// muscle memory on keys 1-6 holds.
const EMOTIONS = [
  "neutral",
  "happy",
  "sad",
  "sleepy",
  "surprised",
  "angry",
  "doubt",
  "boring",
  "hi",
  "loved",
  "curious",
  "confused",
  "mad",
] as const;
const HOLD_PRESETS_S = [5, 10, 30, 60, 120] as const;

export function Emotion() {
  const [holdSec, setHoldSec] = createSignal<number>(30);

  const send = async (emotion: string) => {
    try {
      await postJson("/emotion", { emotion, hold_ms: holdSec() * 1000 });
      showToast(
        t("toast.emotion", {
          name: wireLabel("emotion", emotion),
          sec: holdSec(),
        }),
      );
    } catch (e) {
      showToast((e as Error).message, true);
    }
  };

  return (
    <section>
      <h2>{t("emotion.title")}</h2>
      <div class="btn-row">
        <For each={EMOTIONS}>
          {(name) => (
            <button onClick={() => send(name)} data-emotion={name}>
              {wireButton("emotion", name)}
            </button>
          )}
        </For>
        <button
          class="btn-primary"
          style="margin-left:auto"
          onClick={resetEmotion}
          data-shortcut="reset"
        >
          {t("emotion.reset")}
        </button>
      </div>
      <div style="margin-top:8px;font-size:12px;color:var(--muted)">
        <span>{t("emotion.hold", { sec: holdSec() })}</span>
        <div class="btn-row" style="margin-top:4px">
          <For each={HOLD_PRESETS_S}>
            {(v) => (
              <button
                type="button"
                onClick={() => setHoldSec(v)}
                style={holdSec() === v ? "border-color:var(--accent)" : ""}
              >
                {t("emotion.hold-sec", { v })}
              </button>
            )}
          </For>
        </div>
      </div>
      <small>{t("emotion.hint")}</small>
    </section>
  );
}
