import { For, Show, createSignal, onCleanup, onMount } from "solid-js";
import type { TasksSnapshot } from "../types";
import { showToast } from "../store";
import { t } from "../i18n";

const POLL_MS = 5000;

export function TaskHealth() {
  const [data, setData] = createSignal<TasksSnapshot | null>(null);
  let timer: ReturnType<typeof setInterval> | null = null;

  const tick = async () => {
    try {
      const res = await fetch("/tasks");
      if (!res.ok) return;
      setData((await res.json()) as TasksSnapshot);
    } catch (e) {
      showToast(t("toast.tasks", { msg: (e as Error).message }), true);
    }
  };

  onMount(() => {
    void tick();
    timer = setInterval(tick, POLL_MS);
  });
  onCleanup(() => {
    if (timer != null) clearInterval(timer);
  });

  return (
    <section>
      <h2>{t("tasks.title")}</h2>
      <Show when={data()} fallback={<small>{t("tasks.waiting")}</small>}>
        {(s) => (
          <>
            <dl class="row">
              <For each={s().channels}>
                {(ch) => (
                  <>
                    <dt>{ch.name}</dt>
                    <dd>
                      <span class={`dot ${ch.stale ? "bad" : "ok"}`} style="display:inline-block;margin-right:6px" />
                      {t("tasks.beats", { delta: ch.delta, min: ch.min_per_window })}
                    </dd>
                  </>
                )}
              </For>
            </dl>
            <small>{t("tasks.window", { ms: s().window_ms })}</small>
          </>
        )}
      </Show>
    </section>
  );
}
