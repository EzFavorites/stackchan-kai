import { Show } from "solid-js";
import { snapshot } from "../store";
import { FaceGlyph } from "./FaceGlyph";
import { t, wireLabelUpper } from "../i18n";

function Stat(props: {
  label: string;
  value: string | null;
  tone?: "ok" | "warn" | "bad";
  loading?: boolean;
}) {
  return (
    <div
      class="stat"
      classList={{
        "is-ok": props.tone === "ok",
        "is-warn": props.tone === "warn",
        "is-bad": props.tone === "bad",
      }}
    >
      <div class="stat-label">{props.label}</div>
      <div class="stat-value">
        <Show
          when={!props.loading}
          fallback={<span class="skeleton skeleton-row" aria-hidden="true">—</span>}
        >
          {props.value ?? "—"}
        </Show>
      </div>
    </div>
  );
}

function batteryTone(pct: number | null): "ok" | "warn" | "bad" | undefined {
  if (pct == null) return undefined;
  if (pct >= 40) return "ok";
  if (pct >= 15) return "warn";
  return "bad";
}

export function StatusBar() {
  return (
    <header class="status-bar" aria-label={t("statusbar.aria")}>
      <div class="status-face">
        <FaceGlyph size={56} />
      </div>
      {/* Single live region on the wrapper instead of one per stat:
          five concurrent polite announcers were fighting for the
          screen-reader queue on every SSE tick and producing
          continuous read-out on NVDA / VoiceOver. */}
      <div class="status-stats" aria-live="polite">
        <Show when={snapshot()} fallback={<Stat label={t("stat.emotion")} value={null} loading />}>
          {(s) => <Stat label={t("stat.emotion")} value={wireLabelUpper("emotion", s().emotion)} />}
        </Show>
        <Show when={snapshot()} fallback={<Stat label={t("stat.mood")} value={null} loading />}>
          {(s) => <Stat label={t("stat.mood")} value={wireLabelUpper("mood", s().mood)} />}
        </Show>
        <Show
          when={snapshot()}
          fallback={<Stat label={t("stat.pose")} value={null} loading />}
        >
          {(s) => {
            const p = s().head_pose;
            return <Stat label={t("stat.pose")} value={`${p.pan_deg.toFixed(0)}° / ${p.tilt_deg.toFixed(0)}°`} />;
          }}
        </Show>
        <Show
          when={snapshot()}
          fallback={<Stat label={t("stat.battery")} value={null} loading />}
        >
          {(s) => {
            const b = s().battery;
            const v = b.percent != null ? `${b.percent}%` : "—";
            return <Stat label={t("stat.battery")} value={v} tone={batteryTone(b.percent)} />;
          }}
        </Show>
        <Show
          when={snapshot()}
          fallback={<Stat label={t("stat.wifi")} value={null} loading />}
        >
          {(s) => {
            const w = s().wifi;
            return (
              <Stat
                label={t("stat.wifi")}
                value={w.connected ? (w.ip ?? t("wifi.up")) : t("wifi.down")}
                tone={w.connected ? "ok" : "bad"}
              />
            );
          }}
        </Show>
        <Show
          when={snapshot()}
          fallback={<Stat label={t("stat.audio")} value={null} loading />}
        >
          {(s) => {
            const a = s().audio;
            return (
              <Stat
                label={t("stat.audio")}
                value={a.muted ? t("audio.muted") : `${a.volume_pct}%`}
                tone={a.muted ? "warn" : undefined}
              />
            );
          }}
        </Show>
      </div>
    </header>
  );
}
