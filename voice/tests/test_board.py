"""Tests for the words that move a session's board: heard without the wake phrase, and only whole."""

from __future__ import annotations

import asyncio
import threading

import pytest

import mobimux_voice.server as voice_server
from mobimux_voice.concierge import match_board_phrase
from test_clock import _Voice


@pytest.fixture(autouse=True)
def _short_silences(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 60)


PHRASES = ["next", "back", "go back", "step two", "ingredients"]


@pytest.mark.parametrize(
    ("heard", "phrase"),
    [
        ("Next.", "next"),
        ("okay, next please", "next"),
        ("Go back!", "go back"),
        ("Step two", "step two"),
        ("next door", None),
        ("what comes next", None),
        ("please", None),
        ("okay", None),
        ("", None),
    ],
)
def test_only_a_whole_utterance_is_a_board_phrase(heard: str, phrase: str | None) -> None:
    assert match_board_phrase(heard, frozenset(PHRASES)) == phrase


def _board(v: _Voice, phrases: list[str] = PHRASES) -> None:
    v.ws.send_json({"t": "set_board", "phrases": phrases})


def _answer(v: _Voice, asked: dict, text: str) -> None:
    v.ws.send_json({"t": "action_result", "id": asked["id"], "status": "ok", "text": text})


def test_a_board_phrase_in_standby_is_read_out_without_waking() -> None:
    with _Voice(["what comes next", "next"], [], initial_mode="standby") as v:
        _board(v)
        v.say()
        v.say()
        asked = v.until("board", "wake")
        assert (asked["t"], asked["phrase"]) == ("board", "next")
        _answer(v, asked, "Step 1 of 2. Chop.")
        while (frame := v.until("state", "wake", "sleep"))["t"] == "state":
            assert frame["mode"] == "standby"
            if frame["phase"] == "speaking":
                assert "Chop" in frame["spoken"]
                break
        assert v.until("audio", "wake")["t"] == "audio"
        assert not v.engines.llm_calls


def test_the_wake_phrase_with_a_board_phrase_goes_back_to_standby() -> None:
    with _Voice(["computer, next"], [], initial_mode="standby") as v:
        _board(v)
        v.say()
        asked = v.until("board")
        _answer(v, asked, "Step 1 of 2. Chop.")
        assert v.until("audio", "sleep")["t"] == "audio"
        v.until("sleep")
        assert not v.engines.llm_calls


def test_without_a_board_the_words_are_only_talk() -> None:
    with _Voice(["next", "next", "computer"], [], initial_mode="standby") as v:
        v.say()
        _board(v)
        # Another session has its own board, or none.
        v.ws.send_json({"t": "set_session", "pane": "default:1", "session_name": "other", "state": "idle"})
        v.say()
        v.say()
        assert v.until("board", "wake")["t"] == "wake"


def test_no_board_takes_over_the_words_that_control_jarvis() -> None:
    with _Voice(["thank you", "next"], [], initial_mode="engaged") as v:
        _board(v, ["thank you", "stop", "yes", "computer", "next"])
        v.say()
        assert v.until("sleep", "board")["t"] == "sleep"
        v.say()
        assert v.until("board", "wake")["phrase"] == "next"


def test_a_step_read_in_standby_can_be_skipped_but_does_not_wake_him(monkeypatch: pytest.MonkeyPatch) -> None:
    async def _still_playing(_self: object, cancel: threading.Event) -> None:
        while not cancel.is_set():
            await asyncio.sleep(0.01)

    monkeypatch.setattr(voice_server._SessionRuntime, "_playback_over", _still_playing)
    monkeypatch.setattr(voice_server, "POST_PLAYBACK_GRACE_S", 60.0)
    with _Voice(["next", "turn off the computer", "next"], [], initial_mode="standby") as v:
        _board(v)
        v.say()
        _answer(v, v.until("board"), "Step 1 of 2. Turn off the computer.")
        v.until("audio")
        v.say(over=True)  # His own voice, back through the microphone.
        v.say(over=True)
        asked = v.until("board", "wake")
        assert (asked["t"], asked["phrase"], asked["pane"]) == ("board", "next", "default:0")
