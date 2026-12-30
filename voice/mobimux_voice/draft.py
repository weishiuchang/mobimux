"""Replies the concierge starts while the user may still be talking.

A draft has no effect of its own: nothing in it is acted on, spoken or shown until the finished
utterance turns out to ask exactly what the draft answered.
"""

from __future__ import annotations

import queue
import threading
import time
from typing import Any, Iterator

from .engines import VoiceEngines


class ReplyDraft:
    """One concierge reply generated ahead of the end of an utterance.

    Attributes:
        text: The words heard so far, which the draft answers.
        key: Everything the reply depends on. The draft may be used only for a turn whose key is
            equal.
        started_at: The monotonic time the draft was started.
    """

    def __init__(
        self,
        engines: VoiceEngines,
        messages: list[dict[str, str]],
        *,
        text: str,
        key: Any,
        max_tokens: int,
        only_read: bool = False,
    ) -> None:
        """Starts generating a reply to `messages` on its own thread.

        Args:
            only_read: If true, stops at the first piece of the reply, so the engine has only read
                the prompt and can reuse it for one that starts the same.
        """
        self.text = text
        self.key = key
        self.started_at = time.monotonic()
        self._cancel = threading.Event()
        # Bounded by the reply's token limit.
        self._out: queue.SimpleQueue[tuple[str, Any]] = queue.SimpleQueue()

        def generate() -> None:
            try:
                for piece in engines.stream_llm(messages, self._cancel, max_tokens=max_tokens):
                    if self._cancel.is_set():
                        break
                    self._out.put(("piece", piece))
                    if only_read:
                        break
                self._out.put(("done", None))
            except Exception as exc:
                self._out.put(("error", exc))

        threading.Thread(target=generate, name="reply-draft", daemon=True).start()

    def cancel(self) -> None:
        """Stops generating. Safe to call more than once and after the draft has finished."""
        self._cancel.set()

    def stream(self, cancel: threading.Event) -> Iterator[str]:
        """Yields the reply from its beginning, then as it is generated, until it ends or `cancel`
        is set, and stops generating when the caller stops reading."""
        try:
            while not cancel.is_set():
                try:
                    kind, value = self._out.get(timeout=0.05)
                except queue.Empty:
                    continue
                if kind == "piece":
                    yield value
                elif kind == "error":
                    raise value
                else:
                    return
        finally:
            self.cancel()
