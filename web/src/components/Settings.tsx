import { createSignal, onMount } from "solid-js";
import { authedFetch, setAuthToken } from "../auth";
import { t } from "../i18n";
import { showToast, snapshot } from "../store";
import type { Settings as SettingsType } from "../types";

export function Settings() {
  const [ssid, setSsid] = createSignal("");
  const [psk, setPsk] = createSignal("");
  const [country, setCountry] = createSignal("US");
  const [hostname, setHostname] = createSignal("stackchan");
  const [sntp, setSntp] = createSignal("");
  const [token, setToken] = createSignal("");
  const [tz, setTz] = createSignal("UTC");
  const [sidecarUrl, setSidecarUrl] = createSignal("");
  const [sidecarToken, setSidecarToken] = createSignal("");

  const load = async () => {
    try {
      const res = await fetch("/settings");
      if (!res.ok) {
        if (res.status === 503) {
          showToast(t("toast.settings.unavailable"), true);
        } else {
          showToast(t("toast.get_settings", { status: res.status }), true);
        }
        return;
      }
      const c = (await res.json()) as SettingsType;
      setSsid(c.wifi.ssid);
      setPsk(c.wifi.psk);
      setCountry(c.wifi.country);
      setHostname(c.mdns.hostname);
      setSntp(c.time.sntp_servers.join(", "));
      setToken(c.auth.token);
      setTz(c.time.tz);
      setSidecarUrl(c.behavior.agent_sidecar_url);
      setSidecarToken(c.behavior.agent_sidecar_token);
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  onMount(load);

  const submit = async (ev: Event) => {
    ev.preventDefault();
    try {
      // Re-fetch immediately before PUT so we merge against the
      // latest persisted state, not the snapshot captured at mount.
      // Without this, a Calibration "Save tracker" mid-session would
      // be clobbered when the operator subsequently saves through
      // this form — the form would PUT the stale tracker block.
      const freshRes = await fetch("/settings");
      if (!freshRes.ok) {
        if (freshRes.status === 503) {
          throw new Error(t("toast.settings.unavailable"));
        }
        throw new Error(t("toast.get_settings", { status: freshRes.status }));
      }
      const fresh = (await freshRes.json()) as SettingsType;
      const audio = snapshot()?.audio ?? fresh.audio;
      // Carry through `fresh.tracker` / `fresh.esp_now` / `fresh.head` /
      // `fresh.appearance` and the unbound `behavior` keys so fields
      // edited elsewhere (Calibration, the Appearance panel, POST /palette,
      // POST /face-geometry, hand-edited STACKCHAN.RON, operator-set
      // wake_word/chime flags, ESP-NOW peer config) survive a save through
      // this form. The PUT handler preserves fully-omitted blocks, but a
      // block this form sends is replaced wholesale — so any block with
      // even one bound key must be merged against `fresh` here to keep
      // its unbound keys round-tripping.
      const body: SettingsType = {
        wifi: { ssid: ssid(), psk: psk(), country: country().toUpperCase() },
        mdns: { hostname: hostname() },
        time: {
          tz: tz(),
          sntp_servers: sntp()
            .split(",")
            .map((s) => s.trim())
            .filter(Boolean),
        },
        auth: { token: token() },
        audio,
        tracker: fresh.tracker,
        esp_now: fresh.esp_now,
        behavior: {
          ...fresh.behavior,
          agent_sidecar_url: sidecarUrl(),
          agent_sidecar_token: sidecarToken(),
        },
        head: fresh.head,
        appearance: fresh.appearance,
      };
      const newToken = body.auth.token;
      const res = await authedFetch("/settings", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (!res.ok) {
        const text = await res.text().catch(() => "");
        throw new Error(`${res.status}: ${text || res.statusText}`);
      }
      // The form pre-fills the redaction sentinel for both PSK and
      // token; submitting unchanged sends `***` back, which the
      // firmware treats as 'preserve'. Mirroring that into
      // localStorage would clobber the real token, so only persist
      // the new value when the operator actually typed something
      // different.
      if (newToken && newToken !== "***") {
        setAuthToken(newToken);
      } else if (newToken === "") {
        // Operator cleared the field → auth disabled; clear localStorage too.
        setAuthToken("");
      }
      const reply = (await res.json().catch(() => ({}))) as { reboot_required?: boolean };
      showToast(
        reply.reboot_required ? t("toast.settings.saved-reboot") : t("toast.settings.saved"),
      );
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  const downloadBackup = async () => {
    try {
      const res = await authedFetch("/settings/backup");
      if (!res.ok) {
        const text = await res.text().catch(() => "");
        throw new Error(`${res.status}: ${text || res.statusText}`);
      }
      const text = await res.text();
      const blob = new Blob([text], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      const stamp = new Date().toISOString().replace(/[:T]/g, "-").slice(0, 19);
      a.download = `stackchan-backup-${stamp}.json`;
      // Firefox needs the anchor in the document for programmatic
      // clicks to trigger; revokeObjectURL needs to wait until after
      // the browser starts fetching the URL.
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 0);
      showToast(t("toast.backup.downloaded"));
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  return (
    <section>
      <h2>{t("settings.title")}</h2>
      <form class="grid" onSubmit={submit}>
        <label>
          {t("settings.ssid")}
          <input
            type="text"
            autocomplete="off"
            value={ssid()}
            onInput={(e) => setSsid(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.psk")}
          <input
            type="password"
            autocomplete="off"
            placeholder={t("settings.psk.placeholder")}
            value={psk()}
            onInput={(e) => setPsk(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.country")}
          <input
            type="text"
            maxlength={2}
            value={country()}
            onInput={(e) => setCountry(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.hostname")}
          <input
            type="text"
            value={hostname()}
            onInput={(e) => setHostname(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.sntp")}
          <input
            type="text"
            value={sntp()}
            onInput={(e) => setSntp(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.token")}
          <input
            type="password"
            autocomplete="off"
            value={token()}
            onInput={(e) => setToken(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.sidecar-url")}
          <input
            type="text"
            autocomplete="off"
            placeholder="http://192.168.1.42:8080/v1/listen"
            value={sidecarUrl()}
            onInput={(e) => setSidecarUrl(e.currentTarget.value)}
          />
        </label>
        <label>
          {t("settings.sidecar-token")}
          <input
            type="password"
            autocomplete="off"
            placeholder={t("settings.sidecar-token.placeholder")}
            value={sidecarToken()}
            onInput={(e) => setSidecarToken(e.currentTarget.value)}
          />
        </label>
        <div class="btn-row">
          <button type="submit">{t("settings.save")}</button>
          <button type="button" onClick={load}>
            {t("settings.reload")}
          </button>
          <button type="button" onClick={downloadBackup} style="margin-left:auto">
            {t("settings.backup")}
          </button>
        </div>
        <small>
          {t("settings.hint.a")}
          <code>***</code>
          {t("settings.hint.b")}
        </small>
      </form>
    </section>
  );
}
