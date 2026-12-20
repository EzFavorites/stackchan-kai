import { For } from "solid-js";
import { postJson } from "../auth";
import { t, wireButton, wireLabel } from "../i18n";
import { showToast, snapshot } from "../store";

// Wire-string vocabulary mirrors `FaceGeometry::wire_str` in
// `crates/stackchan-core/src/face.rs`.
const GEOMETRIES = ["default", "chibi", "wide", "sleepy"] as const;

export function FaceGeometry() {
  const send = async (geometry: string) => {
    try {
      await postJson("/face-geometry", { geometry });
      showToast(t("toast.face", { name: wireLabel("geometry", geometry) }));
    } catch (e) {
      showToast(e instanceof Error ? e.message : String(e), true);
    }
  };

  return (
    <section>
      <h2>{t("face.title")}</h2>
      <div class="btn-row">
        <For each={GEOMETRIES}>
          {(name) => {
            const active = () => snapshot()?.face_geometry === name;
            return (
              <button
                onClick={() => send(name)}
                style={active() ? "border-color:var(--accent)" : ""}
                data-face-geometry={name}
              >
                {wireButton("geometry", name)}
              </button>
            );
          }}
        </For>
      </div>
      <small>{t("face.hint")}</small>
    </section>
  );
}
