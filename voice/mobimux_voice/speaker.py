"""Speaker verification shared by the HTTP enrollment API and live concierge sessions."""

from __future__ import annotations

import math
from collections import deque
from collections.abc import Sequence
from dataclasses import dataclass, field
from typing import Any

from .engines import VadStream, VoiceEngines

MIN_SPEAKER_AUDIO_MS = 800
MAX_SPEAKER_PCM_BYTES = 16000 * 2 * 8
COSINE_LOW = 0.15
COSINE_HIGH = 0.70
HIGH_CONFIDENCE = 70
MEDIUM_CONFIDENCE = 45
# What an utterance needs, against the recorded samples alone, for the voiceprint to learn from it.
LEARN_CONFIDENCE = 80
LEARN_MIN_AUDIO_MS = 1200

_FRAME_BYTES = 512 * 2
_EDGE_FRAMES = 4


@dataclass(frozen=True)
class SpeakerVerdict:
    status: str
    confidence: int | None
    score: float | None
    duration_ms: int
    reason: str | None = None
    # The utterance's embedding, when the voiceprint may learn from it.
    lesson: list[float] | None = field(default=None, repr=False, compare=False)

    def to_wire(self) -> dict[str, Any]:
        wire: dict[str, Any] = {
            "status": self.status,
            "confidence": self.confidence,
            "score": self.score,
            "duration_ms": self.duration_ms,
        }
        if self.reason is not None:
            wire["reason"] = self.reason
        return wire

    def brief(self) -> str:
        """Says it for the log, as "62%/960ms" or "too_short/540ms"."""
        found = f"{self.confidence}%" if self.confidence is not None else self.reason or self.status
        return f"{found}/{self.duration_ms}ms"

    def to_prompt_tag(self) -> str:
        attrs = ['enrolled="true"', f'status="{self.status}"']
        if self.confidence is not None:
            attrs.append(f'confidence="{self.confidence}%"')
        if self.reason is not None:
            attrs.append(f'reason="{self.reason}"')
        return f"<speaker_verification {' '.join(attrs)} />"


def _unit_vector(values: Sequence[float]) -> list[float] | None:
    try:
        vector = [float(value) for value in values]
    except (TypeError, ValueError):
        return None
    if not vector or not all(math.isfinite(value) for value in vector):
        return None
    norm = math.sqrt(math.fsum(value * value for value in vector))
    if norm <= 1e-12:
        return None
    return [value / norm for value in vector]


def score_embedding(
    embedding: Sequence[float],
    enrolled: Sequence[Sequence[float]],
    learned: Sequence[float] | None = None,
) -> tuple[float, int, str]:
    """Scores one embedding against normalized enrolled samples and their centroid. `learned`, the
    voice as heard since, can only raise the score, and by half of what it is closer."""
    query = _unit_vector(embedding)
    if query is None:
        return 0.0, 0, "low"
    samples = [
        sample
        for values in enrolled
        if len(values) == len(query)
        for sample in [_unit_vector(values)]
        if sample is not None
    ]
    if not samples:
        return 0.0, 0, "low"

    centroid = [math.fsum(sample[i] for sample in samples) / len(samples) for i in range(len(query))]
    unit_centroid = _unit_vector(centroid)
    if unit_centroid is None:
        return 0.0, 0, "low"
    centroid_sim = math.fsum(a * b for a, b in zip(query, unit_centroid))
    best_sim = max(math.fsum(a * b for a, b in zip(query, sample)) for sample in samples)
    sim = max(centroid_sim, 0.35 * centroid_sim + 0.65 * best_sim)
    unit_learned = _unit_vector(learned) if learned is not None and len(learned) == len(query) else None
    if unit_learned is not None:
        sim += max(0.0, math.fsum(a * b for a, b in zip(query, unit_learned)) - sim) / 2
    fraction = min(1.0, max(0.0, (sim - COSINE_LOW) / (COSINE_HIGH - COSINE_LOW)))
    confidence = int(round(fraction * 100))
    if confidence >= HIGH_CONFIDENCE:
        band = "high"
    elif confidence >= MEDIUM_CONFIDENCE:
        band = "medium"
    else:
        band = "low"
    return sim, confidence, band


def extract_voiced_pcm(vad: VadStream, pcm16: bytes, vad_prob: float = 0.15) -> tuple[bytes, int]:
    """Keeps VAD speech frames with four frames of pre-roll and hangover on either side."""
    voiced = bytearray()
    pre_roll: deque[bytes] = deque(maxlen=_EDGE_FRAMES)
    active = False
    hangover = 0
    usable = len(pcm16) & ~1

    for offset in range(0, usable - _FRAME_BYTES + 1, _FRAME_BYTES):
        frame = pcm16[offset : offset + _FRAME_BYTES]
        probs = vad.feed_pcm16(frame)
        probability = float(probs[0]) if probs else 0.0
        if probability >= vad_prob:
            if not active:
                for previous in pre_roll:
                    if len(voiced) < MAX_SPEAKER_PCM_BYTES:
                        voiced.extend(previous[: MAX_SPEAKER_PCM_BYTES - len(voiced)])
                pre_roll.clear()
                active = True
            if len(voiced) < MAX_SPEAKER_PCM_BYTES:
                voiced.extend(frame[: MAX_SPEAKER_PCM_BYTES - len(voiced)])
            hangover = _EDGE_FRAMES
        elif active and hangover > 0:
            if len(voiced) < MAX_SPEAKER_PCM_BYTES:
                voiced.extend(frame[: MAX_SPEAKER_PCM_BYTES - len(voiced)])
            hangover -= 1
            if hangover == 0:
                active = False
                pre_roll.clear()
        elif not active:
            pre_roll.append(frame)
        if len(voiced) >= MAX_SPEAKER_PCM_BYTES:
            break

    return bytes(voiced), len(voiced) * 1000 // (16000 * 2)


def verify_utterance(
    engines: VoiceEngines,
    utt_pcm: bytes,
    voiced_ms: int,
    enrolled_embeddings: Sequence[Sequence[float]] | None,
    enrolled_model: str | None,
    learned: Sequence[float] | None = None,
) -> SpeakerVerdict | None:
    """Verifies a completed utterance, returning None when no voice is enrolled."""
    if not enrolled_embeddings:
        return None
    if not engines.speaker_ready:
        return SpeakerVerdict("unavailable", None, None, voiced_ms, "unavailable")
    if enrolled_model and engines.speaker_model and enrolled_model != engines.speaker_model:
        return SpeakerVerdict("unavailable", None, None, voiced_ms, "model_mismatch")
    if voiced_ms < MIN_SPEAKER_AUDIO_MS or len(utt_pcm) < 16000 * 2 * 4 // 10:
        return SpeakerVerdict("uncertain", None, None, voiced_ms, "too_short")

    embedding = engines.extract_speaker_embedding(utt_pcm)
    if embedding is None:
        return SpeakerVerdict("unavailable", None, None, voiced_ms, "unavailable")
    sim, confidence, band = score_embedding(embedding, enrolled_embeddings, learned)
    # Judged by the recorded samples alone, so that what was learned cannot lead itself astray.
    _sim, recorded, _band = score_embedding(embedding, enrolled_embeddings)
    lesson = embedding if recorded >= LEARN_CONFIDENCE and voiced_ms >= LEARN_MIN_AUDIO_MS else None
    return SpeakerVerdict(band, confidence, round(sim, 4), voiced_ms, lesson=lesson)
