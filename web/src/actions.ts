import { postJson } from "./auth";
import { t } from "./i18n";
import { showToast, snapshot } from "./store";

export async function resetEmotion(): Promise<void> {
  try {
    await postJson("/reset", null);
    showToast(t("toast.reset"));
  } catch (e) {
    showToast((e as Error).message, true);
  }
}

export async function toggleMute(): Promise<void> {
  const next = !(snapshot()?.audio.muted ?? false);
  try {
    await postJson("/mute", { muted: next });
    showToast(next ? t("toast.muted") : t("toast.unmuted"));
  } catch (e) {
    showToast((e as Error).message, true);
  }
}
