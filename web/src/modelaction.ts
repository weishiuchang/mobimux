// The model of a running agent: how it is named on the home page and in chat, and the picker that
// changes it by sending the agent's own `/model <model>` command.

import { conn } from "./conn";
import { toast } from "./dom";
import { modelLabel, type ModelAgent } from "./modelsearch";
import { modelSelect } from "./modelselect";

export { modelLabel };

let nextReq = 1;

/** Opens the running session's model picker. Choosing sends `/model <model>` to the agent;
 * `changed` lets the caller show the choice at once while the agent records it. */
export function changeAgentModel(
  pane: string,
  agent: ModelAgent,
  changed: (model: string) => void = () => {},
  sent?: () => { after?: number; conversation?: string },
) {
  const current = modelLabel(agent);
  const req = nextReq++;
  let stop = () => {};
  const picker = modelSelect(
    (model) => {
      if (!model) return;
      const ctx = sent?.();
      conn.prompt(pane, `/model ${model}`, ctx?.after, ctx?.conversation);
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
  conn.send({ t: "models", agent: agent.kind, req, pane, ...(current ? { model: current } : {}) });
}