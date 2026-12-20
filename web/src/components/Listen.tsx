import { Show } from "solid-js";
import { postJson } from "../auth";
import { showToast, snapshot } from "../store";
import { t } from "../i18n";

/// Default listen window in milliseconds — matches
/// `DEFAULT_LISTEN_DURATION_MS` in `stackchan-net::http_command`.
const DEFAULT_DURATION_MS = 3_000;

export function Listen() {
  const reply = () => snapshot()?.last_reply ?? null;

  const open = async () => {
    try {
      await postJson("/listen", { duration_ms: DEFAULT_DURATION_MS });
      showToast(t("toast.listen", { sec: DEFAULT_DURATION_MS / 1000 }));
    } catch (e) {
      showToast((e as Error).message, true);
    }
  };

  return (
    <section>
      <h2>{t("listen.title")}</h2>
      <div class="btn-row">
        <button type="button" onClick={open}>
          {t("listen.button", { sec: DEFAULT_DURATION_MS / 1000 })}
        </button>
      </div>
      <Show when={reply()}>
        {(r) => (
          <div class={r().ok ? "listen-reply" : "listen-reply listen-reply-bad"}>
            <span class="listen-reply-label">
              {r().ok ? t("listen.reply") : t("listen.failed")} #{r().seq}
            </span>
            <span class="listen-reply-text">{r().text}</span>
          </div>
        )}
      </Show>
      <small>{t("listen.hint")}</small>
    </section>
  );
}
