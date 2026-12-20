import { For } from "solid-js";
import { postJson } from "../auth";
import { showToast, snapshot } from "../store";
import { t, wireLabel, wireButton } from "../i18n";

// Wire-string vocabulary mirrors `Mood::wire_str` in
// `crates/stackchan-core/src/mood.rs`.
const MOODS = ["neutral", "calm", "playful", "focus", "sleepy"] as const;

export function Mood() {
  const send = async (mood: string) => {
    try {
      await postJson("/mood", { mood });
      showToast(t("toast.mood", { name: wireLabel("mood", mood) }));
    } catch (e) {
      showToast((e as Error).message, true);
    }
  };

  return (
    <section>
      <h2>{t("mood.title")}</h2>
      <div class="btn-row">
        <For each={MOODS}>
          {(name) => {
            const active = () => snapshot()?.mood === name;
            return (
              <button
                onClick={() => send(name)}
                style={active() ? "border-color:var(--accent)" : ""}
                data-mood={name}
              >
                {wireButton("mood", name)}
              </button>
            );
          }}
        </For>
      </div>
      <small>{t("mood.hint")}</small>
    </section>
  );
}
