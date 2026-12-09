// The session's project folder, shared by the chat session sheet, the session settings pane and
// Follow-ups. Empty blocks reviewers and actions, so clearing it switches them off here before
// the caller saves.

import { h } from "./dom";
import { pathCompletion } from "./pathcomplete";
import type { SessionFollowups } from "./types";

/** The one explanation shown beside every project-folder field. */
export const PROJECT_FOLDER_HINT =
  "This folder controls where reviewers and remediation agents work.";

export interface ProjectFolderInput {
  input: HTMLInputElement;
  /** The completion list, to place next to the input. */
  box: HTMLElement;
  /** Ends completion's listeners. */
  stop: () => void;
}

/** A project-folder input with folder completion from the home folder. `changed` receives the
 * trimmed value when the field is committed or a completion is chosen. */
export function projectFolderInput(
  value: string,
  changed: (dir: string) => void,
): ProjectFolderInput {
  const input = h("input", {
    type: "text",
    value,
    placeholder: "~/gitcm/… or /absolute/path",
    autocapitalize: "off",
    autocorrect: "off",
    spellcheck: "false",
    onchange: (e: Event) => changed((e.target as HTMLInputElement).value.trim()),
  }) as HTMLInputElement;
  const completion = pathCompletion(
    input,
    { folder: { known: () => [] } },
    () => changed(input.value.trim()),
  );
  return { input, box: completion.box, stop: completion.stop };
}

/** Applies a project folder to a session's follow-up config, as the Follow-ups pane does. */
export function setProjectFolder(config: SessionFollowups, dir: string) {
  config.project_dir = dir;
  if (dir) return;
  for (const r of Object.values(config.reviewers)) r.enabled = false;
  for (const a of Object.values(config.actions)) a.enabled = false;
}