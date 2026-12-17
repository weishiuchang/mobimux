# Connectors

A connector lets mobimux show and drive agents wherever they run. Today there are two: `tmux.rs`
finds agents in your tmux sessions (and read-only agents running outside tmux), and `aside.rs`
runs ephemeral read-only aside subprocesses directly over JSONL stdio.

## Adding one

Read DESIGN.md's **Connectors** section first, and [../agents/README.md](../agents/README.md) for
the other half of the contract, the harness plugins.

A connector must:

- find its sessions, and say what each one can do (its capabilities);
- perform the actions those capabilities allow: start, prompt, answer, interrupt, close, rename,
  archive, labels, asides and task stops;
- read a hosted conversation when it has no local transcript file.

Keep platform-specific state and details in the connector's folder, not in `App`, the monitor or
the page. Add tests with a fake session, as the hosted tree test does; no connector test needs the
network.
