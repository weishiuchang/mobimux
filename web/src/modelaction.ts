// The model of a running agent: how it is named on the home page and in chat, and the picker that
// changes it by sending the agent's own `/model <model>` command.

import { conn } from "./conn";
import { toast } from "./dom";
import { modelSelect } from "./modelselect";
import type { Agent } from "./types";

/** Enough of an agent to name its model and ask its plugin for the choices. */
type ModelAgent = Pick<Agent, "kind" | "model" | "provider">;

/** The model as the agent's command line names it: pi's `provider/model`, else the model itself. */
export function modelLabel(agent: ModelAgent | null | undefined): string {
  const model = agent?.model?.trim();
  if (!model) return "";
  const provider = agent?.provider?.trim();
  return provider && !model.startsWith(`${provider}/`) ? `${provider}/${model}` : model;
}

let nextReq = 1;

/** Opens the running session's model picker. Choosing sends `/model <model>` to the agent;
 * `changed` lets the caller show the choice at once while the agent records it. */
export function changeAgentModel(
  pane: string,
  agent: ModelAgent,
  changed: (model: string) => void = () => {},
) {
  const current = modelLabel(agent);
  const req = nextReq++;
  let stop = () => {};
  const picker = modelSelect(
    (model) => {
      if (!model) return;
      conn.prompt(pane, `/model ${model}`);
      toast(`Model: ${model}`);
      changed(model);
    },
    {
      allowDefault: false,
      title: "Model",
      hint: "Choose the model for this session. The agent is sent /model with your choice.",
      onClose: () => stop(),
    },
  );
  picker.setModels([], current, { resetSearch: true });
  picker.setLoading(true);
  picker.open();
  const off = conn.on((m) => {
    if (m.t !== "models" || m.req !== req || m.agent !== agent.kind) return;
    stop();
    picker.setLoading(false);
    picker.setModels(m.models, current, { resetSearch: true, close: false });
  });
  const timer = window.setTimeout(() => {
    off();
    picker.setLoading(false);
  }, 30000);
  stop = () => {
    off();
    clearTimeout(timer);
  };
  conn.send({ t: "models", agent: agent.kind, req, pane });
}