"""Tests for hearing a finished utterance again with the accurate model: when its words are used, and
when the first ones stand."""

from __future__ import annotations

import time

import pytest

import mobimux_voice.server as voice_server
from mobimux_voice.concierge import extract_start_session, extract_switch_session, match_sleep_phrase
from test_clock import _Voice
from test_concierge import _ConciergeFakeEngines
from test_draft import _end, _hear, _wait

RUN = "ACTION: send_prompt\nSAY: Asking."


@pytest.fixture
def rehears(monkeypatch: pytest.MonkeyPatch) -> dict:
    """The accurate model's words, and how much audio it was given each time."""
    told: dict = {"words": "", "calls": []}

    def rehear(_self: object, pcm16: bytes) -> str:
        told["calls"].append(len(pcm16))
        return told["words"]

    monkeypatch.setattr(_ConciergeFakeEngines, "rehear", rehear)
    monkeypatch.setattr(voice_server, "VAD_END_SILENCE_MS", 20)
    return told


def test_the_second_hearing_is_what_jarvis_acts_on(rehears: dict) -> None:
    rehears["words"] = "Run the tests in Mobimux."
    with _Voice(["run the test in mobi mucks"], [RUN]) as v:
        v.say()
        assert v.until("action")["text"] == "Run the tests in Mobimux"
    assert len(rehears["calls"]) == 1 and rehears["calls"][0] > 0


def test_a_draft_and_the_end_share_one_second_hearing(rehears: dict, monkeypatch: pytest.MonkeyPatch) -> None:
    rehears["words"] = "Run the tests."
    with _Voice(["run the test"], [RUN, RUN]) as v:
        monkeypatch.setattr(voice_server, "DRAFT_SILENCE_MS", 0)
        _hear(v, 50)
        _wait(lambda: len(v.engines.llm_calls) == 1)
        _end(v, monkeypatch)
        assert v.until("action")["text"] == "Run the tests"
        assert len(v.engines.llm_calls) == 1
    assert len(rehears["calls"]) == 1


@pytest.mark.parametrize(
    ("heard", "again"),
    [
        ("computer run the tests", "Commuter, run the tests."),  # The wake phrase got lost.
        ("please stop the build now", "Please top the build now."),  # So did "stop".
        ("run the tests", ""),
    ],
)
def test_the_first_hearing_stands_when_the_second_lost_something(rehears: dict, heard: str, again: str) -> None:
    rehears["words"] = again
    with _Voice([heard], [RUN]) as v:
        v.say()
        assert v.until("action")["text"] == heard.removeprefix("computer ")


@pytest.mark.parametrize("heard", ["stop", "thank you", "never mind"])
def test_short_commands_are_not_heard_again(rehears: dict, heard: str) -> None:
    rehears["words"] = "Dub."
    with _Voice([heard], [RUN]) as v:
        v.say()
        time.sleep(0.2)
    assert not rehears["calls"]


def test_standby_hears_again_only_what_woke_jarvis(rehears: dict) -> None:
    rehears["words"] = "Computer, run the tests."
    with _Voice(["the laptop crashed", "computer run the test"], [RUN], initial_mode="standby") as v:
        v.say()
        v.say()
        assert v.until("action")["text"] == "run the tests"
    assert len(rehears["calls"]) == 1


@pytest.mark.parametrize(
    ("words", "found"),
    [
        ("Switch to cooking", ("cooking", "")),
        ("Can you switch to the cooking session?", ("cooking", "")),
        ("Okay, switch to cooking", ("cooking", "")),
    ],
)
def test_written_style_words_still_switch_sessions(words: str, found: tuple[str, str]) -> None:
    assert extract_switch_session(words) == found


def test_written_style_words_still_match_other_phrases() -> None:
    assert extract_start_session("Okay, start a new session called cooking?") == ("cooking", "")
    sleep = match_sleep_phrase("Okay, thank you")
    assert sleep is not None and sleep.kind == "standalone"
