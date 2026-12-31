"""Plays a saved Jarvis clip to the voice service's own code, without its clock, voice or LLM, and
prints what happened then and what would happen now. `replay.sh` runs it."""

from __future__ import annotations

import asyncio
import json
import sys
import time as real_time
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import numpy as np

import mobimux_voice.server as server
from mobimux_voice.concierge import AgentSnapshot
from mobimux_voice.config import CudaConfig
from mobimux_voice.cuda_engines import HearingEngines

RATE = 16_000
CHUNK_BLOCKS = 2


class _Socket:
    """Collects the notes the session sends, with the time in the clip."""

    def __init__(self) -> None:
        self.notes: list[tuple[float, dict[str, Any]]] = []

    async def send_text(self, text: str) -> None:
        msg = json.loads(text)
        if msg["t"] == "note":
            self.notes.append((_Clock.now, msg))


class _Clock:
    now = 0.0


def _line(at: float, note: dict[str, Any]) -> str:
    text, why = note.get("text", ""), note.get("why", "")
    return f"  {at:6.2f} s  {note['kind']:<8}{why:<13}{json.dumps(text, ensure_ascii=False) if text else ''}"


async def _settle(session: Any) -> None:
    for _ in range(5):
        await asyncio.sleep(0)
    task = session._gen_task
    if task is not None and not task.done():
        await asyncio.wait({task}, timeout=5)


async def replay(clip: Path, prepared: Path, engines: HearingEngines) -> None:
    saved = json.loads(clip.with_suffix(".json").read_text())
    about, notes = saved["about"], saved["notes"]
    page = json.loads(prepared.with_suffix(".json").read_text())
    pcm = np.fromfile(prepared.with_suffix(".pcm"), "<i2")
    secs = len(pcm) / RATE
    # The clip ends at the tap; saving it took a moment more.
    end = next((n["at"] for n in reversed(notes) if n["kind"] == "went_wrong"), saved["at"]) / 1000
    then = [(n["at"] / 1000 - (end - secs), n) for n in notes]
    before = [n["kind"] for at, n in then if at <= 0 and n["kind"] in ("woke", "standby", "started")]
    mode = "engaged" if before and before[-1] == "woke" else "standby"
    print(f"clip {clip.name}: {secs:.0f} s, starting in {mode}\n then:")
    for at, n in then:
        if at > 0:
            print(_line(at, n))

    start = _Clock.now = 1000.0
    ws = _Socket()
    session = server._SessionRuntime(
        ws,  # type: ignore[arg-type]
        engines,  # type: ignore[arg-type]
        "none",
        AgentSnapshot(attached=True, pane="replay", can_prompt=True),
        initial_mode=mode,
        wake_phrases=about["wake_phrases"],
        sleep_phrases=about["sleep_phrases"],
    )
    session._watchdog_task.cancel()
    said = [(at, n["text"]) for at, n in then if n["kind"] == "said"]
    size = page["block"] * CHUNK_BLOCKS
    for i in range(0, len(pcm) - size + 1, size):
        at = i / RATE
        _Clock.now = start + at
        while said and said[0][0] <= at:
            session._set_last_spoken(said.pop(0)[1])
        flags = page["over"][i // page["block"] :][:CHUNK_BLOCKS]
        if any(sounding for _, sounding in flags):
            session._playback_until = _Clock.now + 0.2
            session._recent_speech_until = session._playback_until + server.POST_PLAYBACK_GRACE_S
        await session._process_audio_pcm(pcm[i : i + size].tobytes(), over=any(over for over, _ in flags))
        await _settle(session)
    session._audio_task.cancel()
    print(" now:")
    for at, n in ws.notes:
        if n["text"] != "Asking.":  # The answer every request is given here.
            print(_line(at - start, n))


async def main(args: list[str]) -> None:
    server.time = SimpleNamespace(  # type: ignore[assignment]
        **{k: getattr(real_time, k) for k in dir(real_time) if not k.startswith("_")} | {"monotonic": lambda: _Clock.now}
    )
    engines = HearingEngines(CudaConfig(models_dir=args[0]))
    for clip, prepared in zip(args[1::2], args[2::2], strict=True):
        await replay(Path(clip), Path(prepared), engines)


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1:]))
