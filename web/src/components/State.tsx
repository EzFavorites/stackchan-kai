import { Show } from "solid-js";
import { snapshot } from "../store";
import { t, wireLabel } from "../i18n";

function Skeleton(props: { width?: string }) {
  // aria-hidden so the em-dash placeholder isn't announced; the parent
  // dd is still in the a11y tree but conveys no information until the
  // real value arrives.
  return (
    <span
      class="skeleton skeleton-row"
      style={props.width ? `min-width:${props.width}` : ""}
      aria-hidden="true"
    >
      —
    </span>
  );
}

export function State() {
  const s = () => snapshot();
  return (
    <section aria-label={t("state.title")}>
      <h2>{t("state.title")}</h2>
      <dl class="row">
        <dt>{t("state.emotion")}</dt>
        <dd>
          <Show when={s()} fallback={<Skeleton width="6ch" />}>
            {(snap) =>
              snap().emotion ? wireLabel("emotion", snap().emotion) : <Skeleton width="6ch" />
            }
          </Show>
        </dd>
        <dt>{t("state.mood")}</dt>
        <dd>
          <Show when={s()} fallback={<Skeleton width="6ch" />}>
            {(snap) =>
              snap().mood ? wireLabel("mood", snap().mood) : <Skeleton width="6ch" />
            }
          </Show>
        </dd>
        <dt>{t("state.decorator")}</dt>
        <dd>{snapshot()?.decorator ?? <small style="opacity:0.7">{t("state.decorator.none")}</small>}</dd>
        <dt>{t("state.pose")}</dt>
        <dd>
          <Show when={snapshot()} fallback={<Skeleton width="14ch" />}>
            {(s) => {
              const p = s().head_pose;
              const a = s().head_actual;
              const base = t("state.pose.base", {
                pan: p.pan_deg.toFixed(1),
                tilt: p.tilt_deg.toFixed(1),
              });
              return a
                ? base +
                    t("state.pose.actual", {
                      pan: a.pan_deg.toFixed(1),
                      tilt: a.tilt_deg.toFixed(1),
                    })
                : base;
            }}
          </Show>
        </dd>
        <dt>{t("state.battery")}</dt>
        <dd>
          <Show when={snapshot()} fallback={<Skeleton width="8ch" />}>
            {(s) => {
              const b = s().battery;
              const pct = b.percent != null ? `${b.percent}%` : "—";
              const v = b.voltage_mv != null ? ` (${b.voltage_mv} mV)` : "";
              return `${pct}${v}`;
            }}
          </Show>
        </dd>
        <dt>{t("state.wifi")}</dt>
        <dd>
          <Show when={snapshot()} fallback={<Skeleton width="10ch" />}>
            {(s) => {
              const w = s().wifi;
              return w.connected
                ? t("state.wifi.up", { ip: w.ip ?? "—" })
                : t("state.wifi.down");
            }}
          </Show>
        </dd>
      </dl>
    </section>
  );
}
