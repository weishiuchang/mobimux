"""Tests for replies started before the user has finished: when one is used, and when it must not be."""

from __future__ import annotations

import asyncio
import base64
import threading
import time
from collections.abc import Callable, Iterator
from types import SimpleNamespace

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


def _hear(v: _Voice, byte: int, *, over: bool = False) -> None:
    pcm = base64.b64encode(bytes([byte, 0] * 512)).decode("ascii")
    v.ws.send_json({"t": "audio", "pcm16": pcm, "over": over})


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
    with _Voice(["the laptop crashed"], ["ACTION:", "ACTION:"], initial_mode="standby", last_reply="One.") as v:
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


def _over(v: _Voice, monkeypatch: pytest.MonkeyPatch, *partials: str) -> None:
    """Has the page send words heard over Jarvis, his echo taken out, as one utterance."""
    v.engines._seqs = [list(partials)]
    for _ in partials:
        _hear(v, 50, over=True)
        time.sleep(0.02)
    monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 0)
    _hear(v, 0, over=True)
    time.sleep(0.1)
    monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 60_000)


def test_leftover_echo_is_never_taken_for_the_user(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        for heard in ("three changes was so clean", "yes allow it", "thank you", "run the tests"):
            _over(v, monkeypatch, heard)
        assert not v.engines.llm_calls
        v.ws.send_json({"t": "manual_wake"})
        frames = []
        while not frames or frames[-1]["t"] != "wake":
            frames.append(v.ws.receive_json())
        assert {f.get("why", f["t"]) for f in frames} <= {"ready", "state", "wake", "over_speech"}
        assert not any(f.get("heard") for f in frames), "echo is not shown as the user's words"


@pytest.mark.parametrize("heard", ["stop", "computers stop", "garbled words computer stop", "be quiet"])
def test_a_stop_over_jarvis_cuts_him_off(monkeypatch: pytest.MonkeyPatch, heard: str) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        _over(v, monkeypatch, heard)
        v.until("interrupt_audio")
        assert not v.engines.llm_calls


def test_one_utterance_cuts_jarvis_off_once(monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture) -> None:
    caplog.set_level("INFO")
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        _over(v, monkeypatch, "so clean stop", "so clean stop stop", "so clean stop stop please")
        v.ws.send_json({"t": "manual_wake"})
        frames = []
        while not frames or frames[-1]["t"] != "wake":
            frames.append(v.ws.receive_json())
    assert [f["by_voice"] for f in frames if f["t"] == "interrupt_audio"].count(True) == 1
    assert sum("Jarvis barge-in" in r.getMessage() for r in caplog.records) == 1


def test_a_tap_that_stops_jarvis_is_not_acknowledged_as_words() -> None:
    with _Voice([], []) as v:
        v.ws.send_json({"t": "interrupt"})
        assert v.until("interrupt_audio")["by_voice"] is False


def test_a_request_that_cuts_jarvis_off_goes_on_after_him(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        v.engines._seqs = [["so clean computer", "so clean computer run the tests"]]
        _hear(v, 50, over=True)
        v.until("interrupt_audio")
        _hear(v, 50)
        _end(v, monkeypatch)
        _wait(lambda: len(v.engines.llm_calls) >= 1)
        assert "run the tests" in _speech(v.engines.llm_calls[-1])
        assert "so clean" not in _speech(v.engines.llm_calls[-1])


@pytest.mark.parametrize("heard", ["computer soft", "so clean computer sa", "computer t", "computer stop"])
def test_a_misheard_stop_after_the_wake_phrase_is_not_a_request(
    monkeypatch: pytest.MonkeyPatch, heard: str
) -> None:
    said = "Two hundred and three changes stop. Was so clean."
    with _Voice([], ["ACTION: send_prompt\nSAY: Asking."]) as v:
        monkeypatch.setattr(
            voice_server._SessionRuntime, "_last_spoken_words", voice_server.tokenize_words(said), raising=False
        )
        v.engines._seqs = [[heard]]
        _hear(v, 50, over=True)
        v.until("interrupt_audio")
        monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 0)
        monkeypatch.setattr(voice_server, "STOP_END_SILENCE_MS", 0)
        _hear(v, 0, over=True)
        assert [(n["kind"], n["text"], n["why"]) for n in (v.until("note") for _ in range(3))] == [
            ("cut", heard, "wake"),
            ("heard", heard, ""),
            ("did", "", "stop"),
        ]
        assert not v.engines.llm_calls


def test_a_stop_is_heard_after_a_misheard_wake_phrase_in_a_call(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: ignore\nSAY:"]) as v:
        monkeypatch.setattr(voice_server._SessionRuntime, "_is_tts_playing", lambda self: not self._barged_speech)
        v.engines._seqs = [["and pewter", "and pewter stop"]]
        _hear(v, 50)
        _hear(v, 50)
        assert v.until("interrupt_audio")["by_voice"] is True
        monkeypatch.setattr(voice_server, "STOP_END_SILENCE_MS", 0)
        _hear(v, 0)
        assert [(n["kind"], n["why"]) for n in (v.until("note") for _ in range(3))] == [
            ("cut", "stop"),
            ("heard", ""),
            ("did", "stop"),
        ]


def test_his_voice_is_lowered_as_soon_as_someone_may_be_talking(monkeypatch: pytest.MonkeyPatch) -> None:
    now = [1000.0]
    sent: list[float] = []

    async def send(message: dict[str, object]) -> None:
        assert message == {"t": "talk_over"}
        sent.append(now[0])

    session = SimpleNamespace(_talk_over_since=-60.0, _talk_over_at=-60.0, _talk_over_sent=-60.0, send=send)

    def talk(seconds: float) -> int:
        before = len(sent)
        for _ in range(round(seconds * 10)):
            asyncio.run(voice_server._SessionRuntime._note_talk_over(session, now[0]))
            now[0] += 0.1
        return len(sent) - before

    assert talk(0.1) == 1, "at once"
    assert 3 <= talk(2) <= 4, "and again while it goes on"
    talk(10)
    assert talk(5) == 0, "a television does not keep him low"
    now[0] += 2
    assert talk(0.1) == 1

    with _Voice([], ["ACTION: ignore\nSAY:"]) as v:
        v.engines._seqs = [["hello"]]
        monkeypatch.setattr(voice_server._SessionRuntime, "_is_tts_playing", lambda self: True)
        _hear(v, 50)
        assert v.until("talk_over")


def test_his_last_words_are_not_the_users(monkeypatch: pytest.MonkeyPatch) -> None:
    say = "ACTION: none\nSAY: I can keep my responses shorter."

    def turn(v: _Voice, byte: int) -> dict[str, object]:
        monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 10_000)
        _hear(v, byte)
        _end(v, monkeypatch)
        while (note := v.until("note"))["kind"] not in ("heard", "ignored"):
            pass
        return {k: note[k] for k in ("kind", "why")}

    ignored, heard = {"kind": "ignored", "why": "echo"}, {"kind": "heard", "why": ""}
    with _Voice([], [say, say, say]) as v:
        v.engines._seqs = [["be brief"], ["disorder"], ["disorder"]]
        assert turn(v, 120) == heard
        v.until("audio_end")
        assert turn(v, 40) == ignored, "faint, and like what he just said"
        assert turn(v, 120) == heard, "as loud as the user"
    with _Voice([], [say, say]) as v:
        v.engines._seqs = [["be brief"], ["yes"]]
        assert turn(v, 120) == heard
        v.until("audio_end")
        assert turn(v, 40) == heard, "faint, but not his words"
    with _Voice([], [say, say]) as v:
        v.engines._seqs = [["be brief"], ["disorder"]]
        monkeypatch.setattr(voice_server, "POST_PLAYBACK_GRACE_S", -60.0)
        assert turn(v, 120) == heard
        v.until("audio_end")
        assert turn(v, 40) == heard, "long after he was done"


def test_words_said_before_jarvis_began_are_kept(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        v.engines._seqs = [["run the tests"], ["was so clean"]]
        monkeypatch.setattr(voice_server._SessionRuntime, "_draftable_request", lambda self, heard: None)
        _hear(v, 50)
        time.sleep(0.05)
        assert not v.engines.llm_calls
        _hear(v, 50, over=True)
        _wait(lambda: len(v.engines.llm_calls) >= 1)
        assert "run the tests" in _speech(v.engines.llm_calls[-1])


def test_words_after_jarvis_do_not_join_what_was_heard_over_him(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        v.engines._seqs = [["was so clean"], ["run the tests"]]
        _hear(v, 50, over=True)
        time.sleep(0.02)
        _hear(v, 50)
        _end(v, monkeypatch)
        _wait(lambda: len(v.engines.llm_calls) >= 1)
        assert "run the tests" in _speech(v.engines.llm_calls[-1])
        assert "so clean" not in _speech(v.engines.llm_calls[-1])


def test_a_one_shot_is_answered_before_standby_however_long_routing_takes(monkeypatch: pytest.MonkeyPatch) -> None:
    emit = voice_server._SessionRuntime._emit_state

    async def _slow(self: object, phase: str, **fields: object) -> None:
        if phase == "thinking":
            await asyncio.sleep(0.6)  # past the watchdog's 0.25 s check, as verifying a voice can be
        await emit(self, phase, **fields)

    monkeypatch.setattr(voice_server._SessionRuntime, "_emit_state", _slow)
    with _Voice(["what is two plus two, thank you"], ["ACTION: none\nSAY: Four."], pane=None) as v:
        _hear(v, 50)
        _end(v, monkeypatch)
        assert v.until("sleep", "local_reply")["t"] == "local_reply"
        v.until("sleep")


def test_a_song_before_the_wake_phrase_is_not_part_of_the_request(monkeypatch: pytest.MonkeyPatch) -> None:
    heard = ["love me do", "love me do computer run the tests"]
    with _Voice([], ["ACTION: none\nSAY: Done."], initial_mode="standby") as v:
        v.engines._seqs = [heard]
        _hear(v, 50)
        time.sleep(0.05)
        assert not v.engines.llm_calls
        _hear(v, 50)
        v.until("wake")
        _hear(v, 50)
        _end(v, monkeypatch)
        _wait(lambda: len(v.engines.llm_calls) >= 1)
        for call in v.engines.llm_calls:
            assert "run the tests" in _speech(call)
            assert "love me do" not in _speech(call)


def test_the_context_is_read_ahead_once_engaged_and_again_when_it_changes(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice(["the laptop crashed"], ["ACTION:", RUN, "ACTION:"], initial_mode="standby") as v:
        # Once this is answered, the read on attaching, which is not tested here, is over.
        v.ws.send_json({"t": "manual_standby"})
        v.until("interrupt_audio")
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


@pytest.mark.parametrize("heard", [("computer",), ("computer", "computer what", "computer what is the time")])
def test_the_wake_phrase_is_acknowledged_once_while_jarvis_listens(
    monkeypatch: pytest.MonkeyPatch, heard: tuple[str, ...]
) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        v.engines._seqs = [list(heard), ["and the date"]]
        for _ in heard:
            _hear(v, 50)
        assert v.until("acknowledge", "wake", "interrupt_audio")["t"] == "acknowledge"
        _end(v, monkeypatch)
        frames = []
        while not frames or frames[-1].get("phase") != "listening":
            frames.append(v.ws.receive_json())
        assert not {"acknowledge", "wake"} & {f["t"] for f in frames}


def test_words_without_the_wake_phrase_are_not_acknowledged(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."]) as v:
        v.engines._seqs = [["my computer is slow"]]
        _hear(v, 50)
        _end(v, monkeypatch)
        assert v.until("acknowledge", "audio_end")["t"] == "audio_end"


def test_waking_jarvis_is_not_acknowledged_twice(monkeypatch: pytest.MonkeyPatch) -> None:
    with _Voice([], ["ACTION: none\nSAY: Done."], initial_mode="standby") as v:
        v.engines._seqs = [["computer", "computer what", "computer what is the time"]]
        for _ in range(3):
            _hear(v, 50)
        assert v.until("acknowledge", "wake")["t"] == "wake"
        _end(v, monkeypatch)
        assert v.until("acknowledge", "wake", "audio_end")["t"] == "audio_end"
