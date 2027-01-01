"""Speaker scoring, VAD selection, verdicts, and authenticated enrollment/verification APIs."""

from __future__ import annotations

import asyncio
import base64
import json
from array import array
from typing import Any

import pytest
from fastapi.testclient import TestClient

from mobimux_voice.concierge import AgentSnapshot
from mobimux_voice.config import VoiceConfig
from mobimux_voice.server import _SessionRuntime, create_app
from mobimux_voice.speaker import (
    COSINE_HIGH,
    COSINE_LOW,
    MAX_SPEAKER_PCM_BYTES,
    MIN_SPEAKER_AUDIO_MS,
    SpeakerVerdict,
    extract_voiced_pcm,
    score_embedding,
    verify_utterance,
)


def _unit(cosine: float) -> list[float]:
    return [cosine, (1.0 - cosine * cosine) ** 0.5]


class _SpeakerEngines:
    reuses_prompts = False

    def __init__(self) -> None:
        self.speaker_ready = True
        self.speaker_model = "test-speaker"
        self.embedding: list[float] | None = [1.0, 0.0]
        self.calls: list[bytes] = []
        self.warm_calls = 0

    def extract_speaker_embedding(self, pcm16: bytes) -> list[float] | None:
        self.calls.append(pcm16)
        return list(self.embedding) if self.embedding is not None else None

    def warm_speaker(self) -> None:
        self.warm_calls += 1

    def rehear(self, pcm16: bytes) -> str:
        return ""


def test_verdict_wire_and_prompt_tag_omit_unavailable_values() -> None:
    high = SpeakerVerdict("high", 86, 0.6234, 1200)
    assert high.to_wire() == {
        "status": "high",
        "confidence": 86,
        "score": 0.6234,
        "duration_ms": 1200,
    }
    assert high.to_prompt_tag() == (
        '<speaker_verification enrolled="true" status="high" confidence="86%" />'
    )

    short = SpeakerVerdict("uncertain", None, None, 320, "too_short")
    assert short.to_wire()["reason"] == "too_short"
    assert short.to_prompt_tag() == (
        '<speaker_verification enrolled="true" status="uncertain" reason="too_short" />'
    )


def test_score_embedding_normalizes_and_maps_confidence_bands() -> None:
    sim, confidence, band = score_embedding([3.0, 0.0], [[5.0, 0.0]])
    assert sim == pytest.approx(1.0)
    assert confidence == 100 and band == "high"

    sim, confidence, band = score_embedding([1.0, 0.0], [_unit(COSINE_LOW)])
    assert sim == pytest.approx(COSINE_LOW)
    assert confidence == 0 and band == "low"

    sim, confidence, band = score_embedding([1.0, 0.0], [_unit(COSINE_HIGH)])
    assert sim == pytest.approx(COSINE_HIGH)
    assert confidence == 100 and band == "high"

    sim, confidence, band = score_embedding([1.0, 0.0], [_unit(0.4)])
    assert sim == pytest.approx(0.4)
    assert confidence == 45 and band == "medium"

    sim, confidence, band = score_embedding([1.0, 0.0], [_unit(0.55)])
    assert sim == pytest.approx(0.55)
    assert confidence == 73 and band == "high"

    assert score_embedding([1.0, 0.0], [[0.0, 0.0], [1.0], []]) == (0.0, 0, "low")
    assert score_embedding([0.0, 0.0], [[1.0, 0.0]]) == (0.0, 0, "low")


def test_score_embedding_combines_centroid_and_best_enrolled_sample() -> None:
    query = [1.0, 0.0]
    same = [1.0, 0.0]
    other = [0.0, 1.0]

    sim, confidence, band = score_embedding(query, [same, other])

    centroid_sim = 1.0 / (2.0**0.5)
    best_sim = 1.0
    expected = max(centroid_sim, 0.35 * centroid_sim + 0.65 * best_sim)
    assert sim == pytest.approx(expected)
    assert confidence == 100 and band == "high"


class _SequenceVad:
    def __init__(self, probabilities: list[float]) -> None:
        self.probabilities = iter(probabilities)
        self.frames: list[bytes] = []

    def feed_pcm16(self, pcm16: bytes) -> list[float]:
        self.frames.append(pcm16)
        return [next(self.probabilities)]


def _frame(index: int) -> bytes:
    return array("h", [index] * 512).tobytes()


def test_extract_voiced_pcm_keeps_pre_roll_and_hangover_without_duplicates() -> None:
    probabilities = [0.05] * 2 + [0.9] * 2 + [0.05] * 12 + [0.9] * 2 + [0.05] * 4
    frames = [_frame(i) for i in range(len(probabilities))]
    vad = _SequenceVad(probabilities)

    voiced, voiced_ms = extract_voiced_pcm(vad, b"".join(frames) + b"\xff")

    expected = list(range(8)) + list(range(12, 22))
    assert voiced == b"".join(frames[i] for i in expected)
    assert voiced_ms == len(expected) * 32
    assert all(len(frame) == 1024 for frame in vad.frames)
    assert len(vad.frames) == len(frames)


def test_extract_voiced_pcm_caps_output_at_eight_seconds() -> None:
    pcm = b"\x01\x00" * 512 * 300
    vad = _SequenceVad([0.9] * 300)

    voiced, voiced_ms = extract_voiced_pcm(vad, pcm)

    assert len(voiced) == MAX_SPEAKER_PCM_BYTES
    assert voiced_ms == 8000
    assert len(vad.frames) == 250


def test_verify_utterance_handles_enrollment_models_duration_and_embeddings() -> None:
    engines = _SpeakerEngines()
    pcm = b"\x01\x00" * 16000
    enrolled = [[1.0, 0.0]]

    assert verify_utterance(engines, pcm, 1000, None, "test-speaker") is None
    assert verify_utterance(engines, pcm, 1000, [], "test-speaker") is None

    engines.speaker_ready = False
    unavailable = verify_utterance(engines, pcm, 1000, enrolled, "test-speaker")
    assert unavailable is not None
    assert unavailable.status == "unavailable" and unavailable.reason == "unavailable"

    engines.speaker_ready = True
    mismatch = verify_utterance(engines, pcm, 1000, enrolled, "another-model")
    assert mismatch is not None
    assert mismatch.status == "unavailable" and mismatch.reason == "model_mismatch"

    too_short = verify_utterance(engines, pcm, MIN_SPEAKER_AUDIO_MS - 1, enrolled, "test-speaker")
    assert too_short is not None
    assert too_short.status == "uncertain" and too_short.reason == "too_short"
    assert verify_utterance(engines, b"\x00\x00" * 100, 1000, enrolled, "test-speaker").reason == "too_short"
    assert engines.calls == []

    verified = verify_utterance(engines, pcm, 992, enrolled, "test-speaker")
    assert verified == SpeakerVerdict("high", 100, 1.0, 992)
    assert engines.calls == [pcm]

    engines.embedding = None
    failed = verify_utterance(engines, pcm, 992, enrolled, "test-speaker")
    assert failed is not None
    assert failed.status == "unavailable" and failed.reason == "unavailable"


class _ApiVad:
    def feed_pcm16(self, pcm16: bytes) -> list[float]:
        return [0.9 if any(pcm16) else 0.0]


class _ApiEngines(_SpeakerEngines):
    def __init__(self) -> None:
        super().__init__()
        self.voices = ["serena"]
        self.default_voice = "serena"
        self.sample_rate_in = 16000
        self.sample_rate_out = 24000
        self.llm_calls: list[list[dict[str, str]]] = []

    def is_ready(self) -> bool:
        return True

    def status(self) -> dict[str, str]:
        return {"backend": "fake"}

    def new_vad(self) -> _ApiVad:
        return _ApiVad()

    def stream_llm(self, messages, cancel, max_tokens=180):
        self.llm_calls.append(messages)
        yield "ACTION: send_prompt\nSAY: Asking."

    def stream_tts(self, text, voice, cancel):
        yield b"\x01\x00" * 64


def _b64(samples: int, value: int = 1) -> str:
    return base64.b64encode(array("h", [value] * samples).tobytes()).decode("ascii")


def test_speaker_http_enrollment_verification_and_validation() -> None:
    engines = _ApiEngines()
    app = create_app(cfg=VoiceConfig(token="speaker-test-token"), engines_factory=lambda _cfg: engines)
    headers = {"Host": "127.0.0.1:7878", "Authorization": "Bearer speaker-test-token"}

    with TestClient(app, base_url="http://127.0.0.1:7878") as client:
        assert client.post("/speaker_embed", json={"pcm16": _b64(16000)}).status_code == 401

        response = client.post("/speaker_embed", headers=headers, json={"pcm16": _b64(16000)})
        assert response.status_code == 200
        payload = response.json()
        assert payload["model"] == "test-speaker"
        assert payload["dim"] == 2
        assert payload["embedding"] == [1.0, 0.0]
        assert 800 <= payload["duration_ms"] <= 1000

        short = client.post("/speaker_embed", headers=headers, json={"pcm16": _b64(8000)})
        assert short.status_code == 400
        assert short.json()["detail"] == "Speak for at least 1 second so your voice can be learned."

        verified = client.post(
            "/speaker_verify",
            headers=headers,
            json={"pcm16": _b64(16000), "model": "test-speaker", "embeddings": [[3.0, 0.0]]},
        )
        assert verified.status_code == 200
        assert verified.json() == {
            "model": "test-speaker",
            "status": "high",
            "confidence": 100,
            "score": 1.0,
            "duration_ms": 992,
        }

        mismatch = client.post(
            "/speaker_verify",
            headers=headers,
            json={"pcm16": _b64(16000), "model": "old-model", "embeddings": [[1.0, 0.0]]},
        )
        assert mismatch.status_code == 200
        assert mismatch.json()["reason"] == "model_mismatch"
        assert mismatch.json()["status"] == "unavailable"

        invalid = client.post(
            "/speaker_verify",
            headers=headers,
            json={"pcm16": _b64(16000), "model": "test-speaker", "embeddings": [[1.0], [1.0, 0.0]]},
        )
        assert invalid.status_code == 422

        non_finite = client.post(
            "/speaker_verify",
            headers={**headers, "Content-Type": "application/json"},
            content=(
                '{"pcm16":"' + _b64(16000) + '","model":"test-speaker",'
                '"embeddings":[[NaN,0.0]]}'
            ),
        )
        assert non_finite.status_code == 422

        bad_base64 = client.post("/speaker_embed", headers=headers, json={"pcm16": "not-base64!"})
        assert bad_base64.status_code == 400
        too_long = client.post("/speaker_embed", headers=headers, json={"pcm16": _b64(160001)})
        assert too_long.status_code == 413
        oversized = client.post(
            "/speaker_embed",
            headers={**headers, "Content-Type": "application/json"},
            content=b" " * (1024 * 1024 + 1),
        )
        assert oversized.status_code == 413

        engines.speaker_ready = False
        unavailable = client.post("/speaker_embed", headers=headers, json={"pcm16": _b64(16000)})
        assert unavailable.status_code == 503
        still_scored = client.post(
            "/speaker_verify",
            headers=headers,
            json={"pcm16": _b64(16000), "model": "test-speaker", "embeddings": [[1.0, 0.0]]},
        )
        assert still_scored.status_code == 200
        assert still_scored.json()["status"] == "unavailable"


_TEST_PROFILE = {"model": "test-speaker", "embeddings": [[1.0, 0.0]]}


class _RuntimeWs:
    def __init__(self) -> None:
        self.messages: list[dict[str, Any]] = []

    async def send_text(self, text: str) -> None:
        self.messages.append(json.loads(text))


def _exercise_utterance(
    text: str,
    *,
    dialog: bool = False,
    pending_offer: bool = False,
    speaker_profile: dict[str, Any] | None = _TEST_PROFILE,
    speaker_required: bool = True,
    short_reply: str = "error",
) -> tuple[list[bytes], list[dict[str, Any]]]:
    async def exercise() -> tuple[list[bytes], list[dict[str, Any]]]:
        engines = _ApiEngines()
        ws = _RuntimeWs()
        snapshot = AgentSnapshot(
            pane="default:0",
            session_name="demo",
            state="asking" if dialog else "idle",
            dialog=(
                {"sig": "speaker-test", "question": "Allow this?", "options": ["Allow", "Deny"]}
                if dialog
                else None
            ),
        )
        runtime = _SessionRuntime(
            ws,  # type: ignore[arg-type]
            engines,
            "serena",
            snapshot,
            initial_mode="engaged",
            speaker_profile=speaker_profile,
            speaker_required=speaker_required,
        )
        if pending_offer:
            runtime._pending_offer = ("start", "demo")
        runtime._partial_heard = text
        runtime._utt_pcm.extend(b"\x01\x00" * 16000)
        runtime._utt_voiced_ms = 1000

        await runtime._finish_utterance()
        if runtime._gen_task is not None:
            await asyncio.sleep(0)
            if pending_offer:
                runtime.handle_action_result({"id": 1, "status": "ok", "session_name": "demo"})
            for asked in [m for m in ws.messages if m.get("t") == "short_reply"]:
                runtime.handle_action_result({"id": asked["id"], "status": short_reply})
            await runtime._gen_task
        calls = list(engines.calls)
        messages = list(ws.messages)
        await runtime.close()
        await asyncio.sleep(0)
        return calls, messages

    return asyncio.run(exercise())


@pytest.mark.parametrize(
    ("branch", "text", "expected_embeddings"),
    [
        ("standalone_sleep", "thank you", 0),
        ("fast_stop", "stop", 0),
        ("dialog", "allow", 1),
        ("prompt", "run the tests", 1),
        ("offer", "yes", 1),
    ],
)
def test_speaker_verification_is_deferred_past_verdict_independent_fast_paths(
    branch: str, text: str, expected_embeddings: int
) -> None:
    calls, _messages = _exercise_utterance(
        text,
        dialog=branch == "dialog",
        pending_offer=branch == "offer",
    )

    assert len(calls) == expected_embeddings


def test_required_but_missing_speaker_profile_blocks_dialog_answers() -> None:
    calls, messages = _exercise_utterance(
        "allow", dialog=True, speaker_profile=None, speaker_required=True
    )

    assert calls == []
    assert not any(message.get("t") == "action" for message in messages)


def test_a_short_reply_mobimux_vouches_for_answers_the_dialog() -> None:
    _calls, messages = _exercise_utterance("allow", dialog=True, speaker_profile=None, short_reply="ok")

    asked = next(message for message in messages if message.get("t") == "short_reply")
    action = next(message for message in messages if message.get("t") == "action")
    assert (asked["pane"], asked["words"]) == ("default:0", 1)
    assert (action["op"], action["pane"], action["words"]) == ("answer_dialog", "default:0", 1)


def test_required_but_missing_speaker_profile_attaches_unavailable_verdict() -> None:
    calls, messages = _exercise_utterance(
        "cancel", dialog=True, speaker_profile=None, speaker_required=True
    )

    action = next(message for message in messages if message.get("t") == "action")
    assert calls == []
    assert action["op"] == "dialog_cancel"
    assert action["speaker"] == SpeakerVerdict(
        status="unavailable", confidence=None, score=None, duration_ms=0
    ).to_wire()


def test_changing_the_profile_keeps_the_words_being_said() -> None:
    async def exercise() -> None:
        engines = _ApiEngines()
        ws = _RuntimeWs()
        runtime = _SessionRuntime(
            ws,  # type: ignore[arg-type]
            engines,
            "serena",
            AgentSnapshot(pane="default:0"),
            initial_mode="engaged",
        )
        pcm = b"\x01\x00" * 512

        runtime._append_utterance_audio(pcm, [0.9])
        assert runtime._utt_pcm == pcm
        assert runtime._utt_voiced_ms == 32

        runtime.handle_set_config({"speaker_profile": _TEST_PROFILE, "speaker_required": False})
        assert runtime._speaker_required is True
        runtime._append_utterance_audio(pcm, [0.9])

        runtime.handle_set_config({"speaker_profile": None})
        assert runtime._speaker_required is False
        assert runtime._utt_pcm == pcm * 2
        assert runtime._utt_voiced_ms == 64

        runtime.handle_set_config({"speaker_required": True})
        assert runtime._speaker_required is True
        await runtime.close()
        await asyncio.sleep(0)

    asyncio.run(exercise())


def test_the_learned_voice_only_raises_a_score_and_by_half() -> None:
    recorded = [_unit(1.0)]
    query = _unit(0.5)
    plain, _, _ = score_embedding(query, recorded)
    assert score_embedding(query, recorded, query)[0] == pytest.approx((plain + 1.0) / 2)
    assert score_embedding(query, recorded, [-1.0, 0.0])[0] == pytest.approx(plain)
    assert score_embedding(query, recorded, [1.0, 0.0, 0.0])[0] == pytest.approx(plain)


@pytest.mark.parametrize(
    ("cosine", "voiced_ms", "learned", "teaches"),
    [
        (0.68, 1500, None, True),
        (0.68, 900, None, False),  # Too short to be sure.
        (0.50, 1500, None, False),
        # What was learned matches, but the recorded samples do not: it must not lead itself on.
        (0.50, 1500, 0.50, False),
    ],
)
def test_only_what_the_recorded_samples_are_sure_of_teaches(
    cosine: float, voiced_ms: int, learned: float | None, teaches: bool
) -> None:
    engines = _SpeakerEngines()
    engines.embedding = _unit(cosine)
    verdict = verify_utterance(
        engines,  # type: ignore[arg-type]
        b"\x01\x00" * 16000,
        voiced_ms,
        [[1.0, 0.0]],
        "test-speaker",
        _unit(learned) if learned is not None else None,
    )
    assert verdict is not None
    assert (verdict.lesson == engines.embedding) if teaches else verdict.lesson is None
    assert "lesson" not in verdict.to_wire()


@pytest.mark.parametrize(("over", "lessons"), [(False, 1), (True, 0)])
def test_a_request_teaches_once_unless_jarvis_was_speaking(over: bool, lessons: int) -> None:
    async def exercise() -> list[dict]:
        ws = _RuntimeWs()
        engines = _ApiEngines()
        engines.embedding = [1.0, 0.0]
        runtime = _SessionRuntime(
            ws,  # type: ignore[arg-type]
            engines,
            "serena",
            AgentSnapshot(pane="default:0"),
            initial_mode="engaged",
            speaker_profile={"model": engines.speaker_model, "embeddings": [[1.0, 0.0]]},
        )
        runtime._partial_heard = "run the tests"
        runtime._over_speech = over
        runtime._utt_pcm.extend(b"\x01\x00" * 16000 * 2)
        runtime._utt_voiced_ms = 2000
        await runtime._finish_utterance()
        if runtime._gen_task is not None:
            await runtime._gen_task
        sent = [m for m in ws.messages if m["t"] == "voice_lesson"]
        await runtime.close()
        return sent

    sent = asyncio.run(exercise())
    assert len(sent) == lessons
    assert all(m["embedding"] == [1.0, 0.0] and m["model"] for m in sent)


SAID = "The oven is warm now. Would you like to roast carrots or bake the bread first? 45 minute timer set. Two-minute timer set."
ALL_BACK = "the oven is worn now would you like to roast carrots or bake the bread first"


@pytest.mark.parametrize(
    ("heard", "voice", "overlapped", "taken"),
    [
        (ALL_BACK, [0.0, 1.0], True, None),
        (ALL_BACK, [0.0, 1.0], False, None),
        (ALL_BACK, None, True, None),
        ("would you like to roast carrots", [1.0, 0.0], True, "would you like to roast carrots"),
        ("roast carrots or bake the bread", None, False, "roast carrots or bake the bread"),
        ("Start the soup. Would you like to roast carrots", [0.0, 1.0], True, "Start the soup."),
        ("would you like to roast carrots or bake the bread first? The bread", None, True, "The bread"),
        ("Forty-five-minute timer set. Thank you", None, True, "Thank you"),
        ("2 minute timer set", None, True, None),
        ("roast carrots", [0.0, 1.0], True, None),
        ("roast carrots", None, True, "roast carrots"),
        ("roast carrots", [1.0, 0.0], True, "roast carrots"),
    ],
)
def test_jarvis_does_not_answer_himself_when_his_echo_is_as_loud_as_the_user(
    heard: str, voice: list[float] | None, overlapped: bool, taken: str | None
) -> None:
    async def exercise() -> list[dict[str, Any]]:
        ws = _RuntimeWs()
        engines = _ApiEngines()
        engines.embedding = voice
        runtime = _SessionRuntime(
            ws,  # type: ignore[arg-type]
            engines,
            "serena",
            AgentSnapshot(pane="default:0"),
            initial_mode="engaged",
            speaker_profile={"model": engines.speaker_model, "embeddings": [[1.0, 0.0]]} if voice else None,
        )
        runtime._user_rms_db = runtime._utt_peak_rms_db = -10.0
        runtime._set_last_spoken(SAID)
        runtime._note_echo_words()
        runtime._overlapped = overlapped
        runtime._partial_heard = heard
        runtime._utt_pcm.extend(b"\x01\x00" * 16000 * 2)
        runtime._utt_voiced_ms = 2000
        await runtime._finish_utterance()
        if runtime._gen_task is not None:
            await runtime._gen_task
        await runtime.close()
        return ws.messages

    notes = [(m["kind"], m["text"]) for m in asyncio.run(exercise()) if m["t"] == "note"]
    if taken is None:
        assert notes == [("ignored", heard)]
    else:
        assert notes[0] == ("heard", taken)


def test_all_he_says_while_an_utterance_is_heard_is_known_as_his() -> None:
    async def exercise() -> tuple[str, ...]:
        runtime = _SessionRuntime(
            _RuntimeWs(),  # type: ignore[arg-type]
            _ApiEngines(),
            "serena",
            AgentSnapshot(pane="default:0"),
            initial_mode="engaged",
        )
        for said in ("One moment.", "One moment. Asking now.", "One moment. Asking now.", "It is done."):
            runtime._set_last_spoken(said)
            runtime._note_echo_words()
        await runtime.close()
        return runtime._echo_words

    assert asyncio.run(exercise()) == ("one", "moment", "asking", "now", "it", "is", "done")
