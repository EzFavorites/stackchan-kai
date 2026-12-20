import { For } from "solid-js";
import { postJson } from "../auth";
import { t, wireButton, wireLabel } from "../i18n";
import { showToast } from "../store";

// Wire-string vocabulary mirrors `NamedMotion::wire_str` in
// `crates/stackchan-core/src/motion.rs`.
const MOTIONS = ["greet", "nod", "shake", "laugh"] as const;

export function Gestures() {
  const send = async (motion: string) => {
    try {
      await postJson("/motion", { motion });
      showToast(t("toast.motion", { name: wireLabel("motion", motion) }));
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  const power = async (path: "/sleep" | "/wake") => {
    try {
      await postJson(path, null);
      showToast(path === "/sleep" ? t("toast.sleeping") : t("toast.awake"));
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  return (
    <section>
      <h2>{t("gestures.title")}</h2>
      <div class="btn-row">
        <For each={MOTIONS}>
          {(name) => (
            <button onClick={() => void send(name)} data-motion={name}>
              {wireButton("motion", name)}
            </button>
          )}
        </For>
      </div>
      <h3>{t("gestures.sleep-head")}</h3>
      <div class="btn-row">
        <button onClick={() => void power("/sleep")}>{t("gestures.sleep")}</button>
        <button onClick={() => void power("/wake")}>{t("gestures.wake")}</button>
      </div>
      <small>{t("gestures.hint")}</small>
    </section>
  );
}
