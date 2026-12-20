import { authedFetch } from "../auth";
import { t } from "../i18n";
import { showToast } from "../store";

async function postRaw(path: string, body?: string): Promise<void> {
  const init: RequestInit = { method: "POST" };
  if (body != null) {
    init.body = body;
    init.headers = { "Content-Type": "application/json" };
  }
  const res = await authedFetch(path, init);
  if (!res.ok) {
    const text = await res.text().catch(() => "");
    throw new Error(`${res.status}: ${text || res.statusText}`);
  }
}

export function Recovery() {
  const restart = async () => {
    if (!confirm(t("recovery.confirm.restart"))) {
      return;
    }
    try {
      await postRaw("/restart");
      showToast(t("toast.restart"));
    } catch (e) {
      showToast((e as Error).message, true);
    }
  };

  const factoryReset = async () => {
    const phrase = prompt(t("recovery.confirm.factory"));
    if (phrase !== "erase") {
      if (phrase != null) showToast(t("toast.factory.cancelled"), true);
      return;
    }
    try {
      await postRaw("/factory-reset", JSON.stringify({ confirm: "erase" }));
      showToast(t("toast.factory.wiping"));
    } catch (e) {
      showToast((e as Error).message, true);
    }
  };

  return (
    <section>
      <h2>{t("recovery.title")}</h2>
      <div class="btn-row">
        <button type="button" onClick={restart}>
          {t("recovery.restart")}
        </button>
        <button
          type="button"
          class="btn-danger"
          onClick={factoryReset}
          style="margin-left:auto"
        >
          {t("recovery.factory")}
        </button>
      </div>
      <small>{t("recovery.hint")}</small>
    </section>
  );
}
