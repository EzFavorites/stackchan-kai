import { createSignal, onCleanup } from "solid-js";

export type SectionId =
  | "status"
  | "behavior"
  | "motion"
  | "voice"
  | "vision"
  | "diagnostics"
  | "system";

export type Section = {
  id: SectionId;
  hotkey: string;
  glyph: string;
};

/// Section names render through `t("nav.<id>")` so the rail follows the
/// dashboard locale; the id stays the hash-router + hotkey key.
export const SECTIONS: readonly Section[] = [
  { id: "status", hotkey: "s", glyph: "◇" },
  { id: "behavior", hotkey: "b", glyph: "◉" },
  { id: "motion", hotkey: "m", glyph: "↻" },
  { id: "voice", hotkey: "v", glyph: "≋" },
  { id: "vision", hotkey: "y", glyph: "▣" },
  { id: "diagnostics", hotkey: "d", glyph: "✦" },
  { id: "system", hotkey: "c", glyph: "⚙" },
] as const;

const hashId = (): SectionId => {
  const h = location.hash.replace(/^#/, "");
  return SECTIONS.some((s) => s.id === h) ? (h as SectionId) : "status";
};

export const [section, setSection] = createSignal<SectionId>(hashId());

export function goto(id: SectionId): void {
  setSection(id);
  if (location.hash !== `#${id}`) location.hash = id;
}

export function bindHashRouter(): () => void {
  const onHash = () => setSection(hashId());
  window.addEventListener("hashchange", onHash);
  return () => window.removeEventListener("hashchange", onHash);
}

export function useHashRouter(): void {
  onCleanup(bindHashRouter());
}
