import { Show, createSignal, onCleanup, onMount } from "solid-js";
import type { SensorsSnapshot } from "../types";
import { showToast } from "../store";
import { t } from "../i18n";

const POLL_MS = 1000;

function fmtVec(v: readonly [number, number, number], digits: number): string {
  return `(${v[0].toFixed(digits)}, ${v[1].toFixed(digits)}, ${v[2].toFixed(digits)})`;
}

function intensityLabel(v: number): string {
  if (v >= 3) return t("sensors.high");
  if (v === 2) return t("sensors.mid");
  if (v === 1) return t("sensors.low");
  return "—";
}

export function Sensors() {
  const [data, setData] = createSignal<SensorsSnapshot | null>(null);
  let timer: ReturnType<typeof setInterval> | null = null;

  const tick = async () => {
    try {
      const res = await fetch("/sensors");
      if (!res.ok) return;
      setData((await res.json()) as SensorsSnapshot);
    } catch (e) {
      showToast(t("toast.sensors", { msg: (e as Error).message }), true);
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
      <h2>{t("sensors.title")}</h2>
      <Show
        when={data()}
        fallback={
          <div class="empty">
            <div class="empty-title">{t("sensors.empty.title")}</div>
            <small>{t("sensors.empty.hint")}</small>
          </div>
        }
      >
        {(s) => (
          <dl class="row">
            <dt>{t("sensors.imu-accel")}</dt>
            <dd>{s().imu ? fmtVec(s().imu!.accel_g, 3) : "—"}</dd>
            <dt>{t("sensors.imu-gyro")}</dt>
            <dd>{s().imu ? fmtVec(s().imu!.gyro_dps, 2) : "—"}</dd>
            <dt>{t("sensors.ambient")}</dt>
            <dd>{s().ambient_lux != null ? s().ambient_lux!.toFixed(2) : "—"}</dd>
            <dt>{t("sensors.audio-rms")}</dt>
            <dd>{s().audio_rms.toFixed(4)}</dd>
            <dt>{t("sensors.body-touch")}</dt>
            <dd>
              {s().body_touch
                ? `L:${intensityLabel(s().body_touch!.left)} C:${intensityLabel(s().body_touch!.centre)} R:${intensityLabel(s().body_touch!.right)}`
                : "—"}
            </dd>
          </dl>
        )}
      </Show>
      <small>{t("sensors.hint")}</small>
    </section>
  );
}
