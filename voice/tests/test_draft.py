"""Tests for replies started before the user has finished: when one is used, and when it must not be."""

from __future__ import annotations

import base64
import threading
import time
from collections.abc import Callable, Iterator

import pytest

from mobimux_voice.concierge import sounds_unfinished
from mobimux_voice.draft import ReplyDraft
import mobimux_voice.server as voice_server
from test_clock import _Voice
from test_concierge import _ConciergeFakeEngines

RUN = "ACTION: send_prompt\nSAY: Asking."


def _wait(check: Callable[[], bool]) -> None:
    deadline = time.monotonic() + 5
    while not check():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.005)


class _EndlessEngines:
    def __init__(self) -> None:
        self.stopped = threading.Event()

    def stream_llm(self, messages: object, cancel: threading.Event, max_tokens: int = 0) -> Iterator[str]:
        try:
            while not cancel.is_set():
                yield "word "
                time.sleep(0.002)
        finally:
            self.stopped.set()


def _draft(engines: object, **kwargs: object) -> ReplyDraft:
    return ReplyDraft(engines, [], text="", key=None, max_tokens=9, **kwargs)


def test_a_draft_is_read_from_its_beginning_and_stops_with_its_reader() -> None:
    engines = _EndlessEngines()
    draft = _draft(engines)
    time.sleep(0.03)
    reader = draft.stream(threading.Event())
    assert [next(reader) for _ in range(3)] == ["word "] * 3
    assert not engines.stopped.is_set()
    reader.close()
    assert engines.stopped.wait(2)


def test_a_cancelled_or_read_only_draft_stops_the_engine() -> None:
    engines = _EndlessEngines()
    _draft(engines).cancel()
    assert engines.stopped.wait(2)

    engines = _EndlessEngines()
    reading = _draft(engines, only_read=True)
    assert engines.stopped.wait(2)
    assert list(reading.stream(threading.Event())) == ["word "]


def test_a_draft_passes_on_the_engines_error() -> None:
    class _Broken:
        def stream_llm(self, *_a: object, **_k: object) -> Iterator[str]:
            raise RuntimeError("no model")
            yield

    with pytest.raises(RuntimeError, match="no model"):
        list(_draft(_Broken()).stream(threading.Event()))


@pytest.mark.parametrize("text", ["tell the agent to", "check the logs and", "ask it to update the", "it is um"])
def test_words_that_need_more_after_them_sound_unfinished(text: str) -> None:
    assert sounds_unfinished(text)


@pytest.mark.parametrize("text", ["", "the", "run the tests", "what is it for", "turn it on", "what does it look like"])
def test_whole_requests_do_not_sound_unfinished(text: str) -> None:
    assert not sounds_unfinished(text)


@pytest.fixture(autouse=True)
def slow_end(monkeypatch: pytest.MonkeyPatch) -> None:
    """A draft starts at the first quiet, and the utterance ends only when a test lets it."""
    monkeypatch.setattr(voice_server, "DRAFT_SILENCE_MS", 0)
    monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 60_000)


def _hear(v: _Voice, byte: int) -> None:
    v.ws.send_json({"t": "audio", "pcm16": base64.b64encode(bytes([byte, 0] * 512)).decode("ascii")})


def _end(v: _Voice, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 0)
    _hear(v, 0)


def _speech(call: list[dict[str, str]]) -> str:
    return call[-1]["content"].split("<user_speech", 1)[1]


def test_a_draft_answers_the_turn_and_acts_only_once_the_user_is_done(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice(["run the tests"], [RUN]) as v:
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 1)
        time.sleep(0.1)
        assert not v.engines.tts_calls
        _end(v, monkeypatch)
        assert v.until("action")["text"] == "run the tests"
        v.until("audio_end")
        assert len(v.engines.llm_calls) == 1


def test_more_words_replace_the_draft(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: interrupt\nSAY: Wrong.", RUN]) as v:
        v.engines._seqs = [["run the tests", "run the tests then commit"]]
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 1)
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 2)
        _end(v, monkeypatch)
        m = v.until("action")
        assert (m["op"], m["text"]) == ("send_prompt", "run the tests then commit")
        v.until("audio_end")
        assert [t for t, _ in v.engines.tts_calls] == ["Asking."]


def test_a_draft_is_dropped_when_the_agent_changes_meanwhile(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice(["what did it say"], ["ACTION: none\nSAY: Stale.", "ACTION: none\nSAY: Fresh."]) as v:
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 1)
        v.ws.send_json({"t": "event", "kind": "reply", "text": "All done."})
        _end(v, monkeypatch)
        assert v.until("local_reply")["text"] == "Fresh."
        assert "All done." in v.engines.llm_calls[1][-1]["content"]


@pytest.mark.parametrize(("final", "calls"), [([0.9, 0.436], 1), ([0.0, 1.0], 2)])
def test_a_draft_stands_only_while_the_speakers_band_does(
    monkeypatch: pytest.MonkeyPatch, final: list[float], calls: int
) -> None:
    profile = {"model": "fake-speaker", "embeddings": [[1.0, 0.0]]}
    with _Voice(["run the tests"], [RUN, RUN], speaker_profile=profile) as v:
        monkeypatch.setattr(voice_server, "DRAFT_SILENCE_MS", 60_000)
        for _ in range(13):
            _hear(v, 50)
            time.sleep(0.01)
        monkeypatch.setattr(voice_server, "DRAFT_SILENCE_MS", 0)
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 1)
        v.engines.speaker_embedding = final
        _end(v, monkeypatch)
        # The action always carries the finished utterance's own verdict.
        assert v.until("action")["speaker"]["status"] == ("high" if calls == 1 else "low")
        assert len(v.engines.llm_calls) == calls


@pytest.mark.parametrize("words", ["stop", "thank you", "switch to cooking", "computer", "hello"])
def test_what_code_answers_is_never_drafted(words: str) -> None:
    with _Voice([words], [RUN]) as v:
        for _ in range(3):
            _hear(v, 50)
            time.sleep(0.03)
        assert not v.engines.llm_calls


def test_an_unfinished_sentence_gets_longer_to_go_on(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice(["tell the agent to"], [RUN]) as v:
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 1)
        _end(v, monkeypatch)
        time.sleep(0.2)
        assert not v.engines.tts_calls
        monkeypatch.setattr(voice_server, "UNFINISHED_END_SILENCE_MS", 0)
        _hear(v, 0)
        assert v.until("action")["text"] == "tell the agent to"


def test_attaching_in_standby_reads_the_context_once(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(_ConciergeFakeEngines, "reuses_prompts", True)
    with _Voice(["my computer crashed"], ["ACTION:", "ACTION:"], initial_mode="standby", last_reply="One.") as v:
        _wait(lambda: len(v.engines.llm_calls) == 1)
        # Neither talk in the room nor the agent's next reply wakes the GPU again.
        for _ in range(3):
            _hear(v, 50)
            time.sleep(0.02)
        v.ws.send_json({"t": "event", "kind": "reply", "text": "Two.", "state": "idle"})
        time.sleep(0.05)
        assert len(v.engines.llm_calls) == 1
        v.ws.send_json({"t": "set_session", "pane": "default:1", "session_name": "docs", "last_reply": "Three."})
        _wait(lambda: len(v.engines.llm_calls) == 2)
        assert "Three." in v.engines.llm_calls[1][1]["content"]


def test_the_context_is_read_ahead_once_engaged_and_again_when_it_changes(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice(["my computer crashed"], ["ACTION:", RUN, "ACTION:"], initial_mode="standby") as v:
        v.engines.reuses_prompts = True
        for _ in range(3):
            _hear(v, 50)
            time.sleep(0.02)
        assert not v.engines.llm_calls, "Standby must not use the GPU"
        v.engines._seqs = [["run the tests"]]
        v.ws.send_json({"t": "manual_wake"})
        _wait(lambda: len(v.engines.llm_calls) == 1)
        assert _speech(v.engines.llm_calls[0]) == ">\n\n</user_speech>"
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 2)
        _end(v, monkeypatch)
        v.until("audio_end")
        _wait(lambda: len(v.engines.llm_calls) == 3)
        assert "run the tests" in v.engines.llm_calls[2][1]["content"]
        assert _speech(v.engines.llm_calls[2]) == ">\n\n</user_speech>"
