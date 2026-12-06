// An agent's background tasks (a shell command, a watch on one) as the home page and chat show
// them: how one reads, and stopping one.

import { conn } from "./conn";
import { h } from "./dom";
import { confirmSheet } from "./sheet";
import type { Task } from "./types";

/** The mark beside a task: running, or how it ended. */
export function taskMark(t: Task): string {
  switch (t.ended) {
    case null:
      return "◐";
    case "completed":
      return "✓";
    case "failed":
      return "✗";
    default:
      return "■";
  }
}

/** How a task ended, in words. */
export function taskEnd(t: Task): string {
  switch (t.ended) {
    case "gone":
      return "ended with its agent";
    case "killed":
      return "stopped";
    default:
      return t.ended ?? "running";
  }
}

/** A watch's latest event, or the end of a task with nothing better to say. */
export function taskNews(t: Task): string {
  if (t.ended && !t.latest) return taskEnd(t);
  if (!t.latest) return t.kind === "monitor" ? "no events yet" : "";
  return t.kind === "monitor" && !t.ended && t.events > 1 ? `${t.latest} (${t.events} events)` : t.latest;
}

/** A button that stops a running task, once the user confirms. Inside a link, it only stops. */
export function taskStopButton(pane: string, t: Task): HTMLElement {
  return h(
    "button",
    {
      class: "task-stop",
      title: "Stop this task",
      "aria-label": "Stop this task",
      onclick: (e: Event) => {
        e.preventDefault();
        e.stopPropagation();
        confirmSheet(
          "Stop this background task?",
          `“${t.description}”: its process ends, and the agent is told it stopped.`,
          "Stop task",
          () => conn.send({ t: "task_stop", pane, task: t.id }),
        );
      },
    },
    "■",
  );
}
