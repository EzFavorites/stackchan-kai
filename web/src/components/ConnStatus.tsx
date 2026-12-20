import { Match, Switch } from "solid-js";
import { conn } from "../store";
import { t } from "../i18n";

export function ConnStatus() {
  return (
    <div class="status">
      <Switch>
        <Match when={conn() === "ok"}>
          <span class="dot ok" />
          <span>{t("conn.live")}</span>
        </Match>
        <Match when={conn() === "bad"}>
          <span class="dot bad" />
          <span>{t("conn.disconnected")}</span>
        </Match>
        <Match when={conn() === "connecting"}>
          <span class="dot" />
          <span>{t("conn.connecting")}</span>
        </Match>
      </Switch>
    </div>
  );
}
