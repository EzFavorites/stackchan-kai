import { Show, createSignal, onCleanup } from "solid-js";
import { postJson } from "../auth";
import { showToast } from "../store";
import { t } from "../i18n";

const DEFAULT_DURATION_MS = 30_000;
const TICK_MS = 250;

export function Pair() {
  const [endsAt, setEndsAt] = createSignal<number | null>(null);
  const [now, setNow] = createSignal(Date.now());
  const [isPending, setIsPending] = createSignal(false);
  const remainingMs = () => {
    const e = endsAt();
    return e === null ? 0 : Math.max(0, e - now());
  };
  const isOpen = () => remainingMs() > 0;

  const timer = setInterval(() => {
    setNow(Date.now());
    if (endsAt() !== null && Date.now() >= (endsAt() ?? 0)) setEndsAt(null);
  }, TICK_MS);
  onCleanup(() => clearInterval(timer));

  const openWindow = async () => {
    if (isPending() || isOpen()) return;
    setIsPending(true);
    try {
      await postJson("/pair", { duration_ms: DEFAULT_DURATION_MS });
      setEndsAt(Date.now() + DEFAULT_DURATION_MS);
      showToast(t("toast.pair.open", { sec: DEFAULT_DURATION_MS / 1000 }));
    } catch (e) {
      showToast((e as Error).message, true);
    } finally {
      setIsPending(false);
    }
  };

  return (
    <section>
      <h2>{t("pair.title")}</h2>
      <div class="btn-row">
        <button
          type="button"
          onClick={openWindow}
          disabled={isPending() || isOpen()}
        >
          {t("pair.open", { sec: DEFAULT_DURATION_MS / 1000 })}
        </button>
        <Show when={isOpen()}>
          <span>{t("pair.remaining", { sec: Math.ceil(remainingMs() / 1000) })}</span>
        </Show>
      </div>
      <small>
        {t("pair.hint")}
      </small>
    </section>
  );
}
