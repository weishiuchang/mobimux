import { menuSheet } from "./sheet";

export type AsideMode = "turn" | "summary" | "fork";

export const ASIDE_MODES: { id: AsideMode; name: string }[] = [
  { id: "turn", name: "This turn only (default)" },
  { id: "summary", name: "Summarize session for aside" },
  { id: "fork", name: "Full conversation copy" },
];

export function chooseAsideMode(pick: (mode: AsideMode) => void) {
  menuSheet("New aside", ASIDE_MODES.map((mode) => ({ label: mode.name, run: () => pick(mode.id) })));
}
