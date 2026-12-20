import { createEffect, createMemo, createSignal } from "solid-js";
import { postJson } from "../auth";
import { toggleMute } from "../actions";
import { series, showToast, snapshot } from "../store";
import { Sparkline } from "./Sparkline";
import { t } from "../i18n";

const DEBOUNCE_MS = 250;

export function Audio() {
  const [dragging, setDragging] = createSignal(false);
  const [localVolume, setLocalVolume] = createSignal<number | null>(null);
  let timer: ReturnType<typeof setTimeout> | null = null;

  // Mirror device-side volume into the slider unless the user is mid-drag —
  // a snapshot tick during a drag would jerk the slider back to the
  // persisted value while the operator is still moving it.
  createEffect(() => {
    if (dragging()) return;
    const s = snapshot();
    if (s) setLocalVolume(s.audio.volume_pct);
  });

  const muted = createMemo(() => snapshot()?.audio.muted ?? false);
  const volume = createMemo(() => localVolume() ?? snapshot()?.audio.volume_pct ?? 50);

  const scheduleVolume = (level: number) => {
    if (timer != null) clearTimeout(timer);
    timer = setTimeout(async () => {
      timer = null;
      try {
        await postJson("/volume", { level });
        showToast(t("toast.volume", { v: level }));
      } catch (e) {
        showToast((e as Error).message, true);
      }
    }, DEBOUNCE_MS);
  };

  return (
    <section>
      <h2>{t("audio.title")}</h2>
      <label>
        {t("audio.volume")} <span>{volume()}%</span>
        <input
          type="range"
          min={0}
          max={100}
          step={1}
          value={volume()}
          onPointerDown={() => setDragging(true)}
          onPointerUp={() => setDragging(false)}
          onInput={(e) => {
            const v = Number(e.currentTarget.value);
            setLocalVolume(v);
            scheduleVolume(v);
          }}
        />
      </label>
      <div class="spark-card" style="margin-top:8px">
        <div class="spark-head">
          <span class="spark-label">{t("spark.volume")}</span>
          <span class="spark-value">{volume()}%</span>
        </div>
        <Sparkline values={series("audio_volume_pct")} width={300} height={32} min={0} max={100} fill="var(--accent-soft)" />
      </div>
      <div class="btn-row" style="margin-top:8px">
        <button type="button" onClick={toggleMute} data-shortcut="mute">
          {muted() ? t("audio.unmute") : t("audio.mute")}
        </button>
      </div>
      <small>{t("audio.hint")}</small>
    </section>
  );
}
