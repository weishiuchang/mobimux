"""FastAPI loopback server for the optional mobimux local voice concierge."""

from __future__ import annotations

import asyncio
import base64
import hmac
import json
import logging
from logging.handlers import RotatingFileHandler
import math
import re
import threading
import time
from collections.abc import AsyncIterator, Callable, Iterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

import numpy as np

from fastapi import FastAPI, HTTPException, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel, Field, ValidationError

from .clock import (
    ClockCall,
    ClockMemory,
    ClockPlan,
    ClockState,
    build_clock_messages,
    complete_request,
    may_follow_up,
    KNOWN_VOICE_TOOLS,
    mend_clock_words,
    mentions_clock,
    parse_clock_commands,
    parse_status,
    plan_clock,
    spoken_result,
)
from .concierge import (
    _DIALOG_CANCEL_WORD_RE,
    _NON_SENTENCE_DOT_RE,
    DEFAULT_SLEEP_PHRASES,
    DEFAULT_WAKE_PHRASES,
    PRE_ROLL_BYTES_16K,
    ActionStreamParser,
    AgentSnapshot,
    ConciergeAction,
    PcmPreRollBuffer,
    SentenceBuffer,
    build_event_messages,
    build_user_messages,
    classify_tail_wake_barge,
    clean_for_speech,
    drop_leading_echo,
    extract_start_session,
    extract_switch_session,
    fast_path_dialog_answer,
    format_dialog_event,
    is_affirmative_offer_reply,
    is_checkin_affirmative_only,
    is_checkin_decline,
    is_negative_offer_reply,
    is_question_utterance,
    is_same_checkbox_question,
    is_selection_attempt,
    is_like_tts_echo,
    is_tts_echo,
    match_barge_stop,
    match_dialog_action,
    match_disambiguation_choice,
    match_explicit_agent_stop,
    match_fast_stop,
    match_over_speech,
    match_short_stop,
    match_stop_after_wake,
    match_sleep_phrase,
    match_tail_wake_barge,
    match_board_phrase,
    match_wake_phrase,
    dialog_answer_as_prompt,
    says_stop,
    promises_agent_delegation,
    sounds_unfinished,
    strip_own_words,
    strip_wake_phrase,
    tokenize_words,
    validate_action,
)
from .config import VoiceConfig, is_loopback_host_header
from .draft import ReplyDraft
from .engines import SttStream, VoiceEngines, load_engines
from .speaker import (
    MAX_SPEAKER_PCM_BYTES,
    MEDIUM_CONFIDENCE,
    MIN_SPEAKER_AUDIO_MS,
    SpeakerVerdict,
    extract_voiced_pcm,
    verify_utterance,
)

log = logging.getLogger("mobimux_voice")

MAX_PCM_B64_CHARS = 128 * 1024  # ~96 KB raw (~3 s @ 16 kHz) per frame safety cap
MAX_HTTP_REQ_BYTES = 32 * 1024  # 32 KiB raw JSON body limit before parsing (covers 8,000-char UTF-8)
MAX_SPEAK_TEST_PCM_BYTES = 1_200_000  # ~25 s @ 24 kHz int16, well under Rust's 2 MiB response cap
MAX_SPEAKER_HTTP_REQ_BYTES = 1024 * 1024
MAX_SPEAKER_HTTP_PCM_BYTES = 16000 * 2 * 10
SPEAKER_GATE_REPLY = "I could not verify your voice — please confirm on screen."
MAX_SPEAK_STREAM_PCM_BYTES = 24 * 1024 * 1024  # ~8.7 min @ 24 kHz int16 read-aloud cap
AUDIO_QUEUE_MAX = 16  # ~0.5-1.0 s of buffered mic chunks; drop oldest when overloaded
VAD_START_PROB = 0.15
VAD_END_PROB = 0.10
PLAYBACK_VAD_START_PROB = 0.35
PLAYBACK_VAD_END_PROB = 0.20
PLAYBACK_VAD_TAIL_S = 0.25  # matches browser PLAYBACK_AGC_HOLD_S room-reverb tail
# Someone may be talking over Jarvis: his voice is lowered well before it is sure enough to listen.
TALK_OVER_PROB = 0.25
TALK_OVER_EVERY_S = 0.5  # How often the page is told, while it goes on; it lowers him for 1.5 s.
TALK_OVER_GAP_S = 1.5
TALK_OVER_MAX_S = 10.0  # Longer without a break may be a television.
VAD_END_SILENCE_MS = 650
STOP_END_SILENCE_MS = 260
UNFINISHED_END_SILENCE_MS = 1100  # The words stop where a sentence cannot, so more is likely coming.
DRAFT_SILENCE_MS = 160  # Quiet before the concierge starts on a reply that may yet be thrown away.
USER_REPLY_MAX_TOKENS = 160
PLAYBACK_JITTER_CUSHION_S = 0.17  # 120 ms AudioWorklet prebuffer + ~50 ms output buffer latency
# His echo is this much fainter than the user's own voice at least, wherever the speaker is.
ECHO_BELOW_USER_DB = 6.0
# A voice match under this is surely not the user's: Jarvis's own voice scores about 0%.
NOT_USER_CONFIDENCE = 10
POST_PLAYBACK_GRACE_S = 1.2  # Extra stop/barge grace for Wi-Fi/relay/Bluetooth output tail
MAX_PLAYBACK_HORIZON_S = 120.0  # Bound client playback horizon against runaway drift
MAX_UTTERANCE_PCM_BYTES = 16000 * 2 * 30  # Kept to hear again: 30 s, about 1 MB.
# An utterance the streaming model made nothing of is heard again only when it was surely speech.
REHEAR_MIN_VOICED_MS = 400
REHEAR_MIN_VAD = 0.6
STANDBY_STT_MAX_SECS = 10.0  # Cap single Standby STT stream in noisy rooms so CPU/memory stay flat
CHECKIN_WINDOW_SECS = 12.0  # Seconds to wait for a response after "Anything else I can help with?"
ACTION_RESULT_TIMEOUT_SECS = 20.0
SHORT_REPLY_RESULT_TIMEOUT_SECS = 2.0
MAX_BOARD_PHRASES = 512
BOARD_RESULT_TIMEOUT_SECS = 3.0
CLOCK_RESULT_TIMEOUT_SECS = 50.0  # Past mobimux's own limit on a call, which can wait for an approval.
CLOCK_SLOW_SECS = 2.5  # Phones can take ten seconds to confirm: say something meanwhile.
CLOCK_CALLS_AT_ONCE = 3  # One fewer than mobimux runs, so a new request still gets its status.
CLOCK_ANSWER_SECS = 20.0  # How long the next words can answer "For how long?".
CLOCK_MEMORY_SECS = 60.0  # How long the next words can mean the timer just spoken about.
_SENTENCE_END_RE = re.compile(r"([.!?…]+)\s+")
_HAS_LETTER_RE = re.compile(r"[A-Za-z]")


def pcm16_rms_db(pcm: bytes) -> float:
    usable = len(pcm) & ~1
    if not usable:
        return -96.0
    samples = np.frombuffer(pcm[:usable], dtype="<i2").astype(np.float32)
    mean_square = float(np.mean(samples * samples))
    if mean_square <= 0.0:
        return -96.0
    return 20.0 * math.log10(math.sqrt(mean_square) / 32768.0)


class SpeakTestReq(BaseModel):
    voice: str = ""
    text: str = Field(default="This is your Jarvis voice. Pull request forty two is ready.", max_length=240)


class SpeakReq(BaseModel):
    voice: str = Field(default="", max_length=64)
    text: str = Field(..., min_length=1, max_length=8000)


class SpeakerEmbedReq(BaseModel):
    pcm16: str


class SpeakerVerifyReq(SpeakerEmbedReq):
    model: str
    embeddings: list[list[float]]
    learned: list[float] | None = None


def _split_sentences_safe(paragraph: str) -> list[str]:
    """Splits a paragraph into sentences without breaking numbered lists or abbreviations."""
    parts: list[str] = []
    start = 0
    pos = 0
    while True:
        m = _SENTENCE_END_RE.search(paragraph, pos)
        if not m:
            break
        candidate = paragraph[start : m.start() + len(m.group(1))].strip()
        if m.group(1) == "." and _NON_SENTENCE_DOT_RE.search(candidate):
            pos = m.end()
            continue
        if candidate:
            parts.append(candidate)
        start = m.end()
        pos = start
    tail = paragraph[start:].strip()
    if tail:
        parts.append(tail)
    return parts


def _split_speak_chunks(text: str, max_len: int = 240) -> list[str]:
    """Splits read-aloud text into clean sentence-sized pieces so first audio arrives fast and
    micro-fragments (such as bare list numbers or punctuation) never reach TTS standalone."""
    raw_chunks: list[str] = []
    for para in re.split(r"\n+", text.strip()):
        cleaned = clean_for_speech(para)
        if not cleaned:
            continue
        for sent in _split_sentences_safe(cleaned):
            piece = " ".join(sent.split())
            if not piece:
                continue
            while len(piece) > max_len:
                cut = piece.rfind(" ", 0, max_len + 1)
                if cut < max_len // 2:
                    cut = max_len
                head = piece[:cut].strip()
                if head:
                    raw_chunks.append(head)
                piece = piece[cut:].strip()
            if piece:
                raw_chunks.append(piece)

    # Merge tiny non-sentence fragments onto a neighbor so autoregressive TTS never receives
    # bare "1." or 2-char snippets. Number/symbol-only fragments (e.g. a lone "1." line) prefix
    # the next sentence; short 1-word fragments attach to the previous chunk when it fits.
    out: list[str] = []
    pending_prefix = ""
    for piece in raw_chunks:
        if pending_prefix:
            piece = f"{pending_prefix} {piece}".strip()
            pending_prefix = ""
        if not _HAS_LETTER_RE.search(piece):
            pending_prefix = piece
            continue
        if len(piece) < 10 and " " not in piece:
            if out and len(out[-1]) + 1 + len(piece) <= max_len:
                out[-1] = f"{out[-1]} {piece}"
            else:
                pending_prefix = piece
            continue
        if len(piece) > max_len:
            cut = piece.rfind(" ", 0, max_len + 1)
            if cut < max_len // 2:
                cut = max_len
            out.append(piece[:cut].strip())
            tail = piece[cut:].strip()
            if tail:
                out.append(tail)
        else:
            out.append(piece)
    if pending_prefix and _HAS_LETTER_RE.search(pending_prefix):
        if out and len(out[-1]) + 1 + len(pending_prefix) <= max_len:
            out[-1] = f"{out[-1]} {pending_prefix}"
        else:
            out.append(pending_prefix)
    return out


async def _read_bounded_json(request: Request, model: type[BaseModel], limit: int = MAX_HTTP_REQ_BYTES) -> Any:
    """Enforces a strict raw byte limit on Content-Length and chunked bodies before JSON parsing."""
    cl = request.headers.get("content-length")
    if cl is not None:
        try:
            if int(cl) > limit:
                raise HTTPException(status_code=413, detail="request body too large")
        except ValueError:
            raise HTTPException(status_code=400, detail="invalid Content-Length header")
    buf = bytearray()
    async for chunk in request.stream():
        if len(buf) + len(chunk) > limit:
            raise HTTPException(status_code=413, detail="request body too large")
        buf.extend(chunk)
    try:
        return model.model_validate_json(bytes(buf))
    except ValidationError as exc:
        raise HTTPException(status_code=422, detail=exc.errors())


def _validated_speaker_embeddings(raw: Any) -> list[list[float]] | None:
    if not isinstance(raw, list) or not 1 <= len(raw) <= 16:
        return None
    embeddings: list[list[float]] = []
    dimension: int | None = None
    for values in raw:
        if not isinstance(values, list) or not values:
            return None
        try:
            vector = [float(value) for value in values]
        except (TypeError, ValueError):
            return None
        if dimension is None:
            dimension = len(vector)
        if len(vector) != dimension or not all(math.isfinite(value) for value in vector):
            return None
        embeddings.append(vector)
    return embeddings


def _validated_speaker_profile(raw: Any) -> dict[str, Any] | None:
    if not isinstance(raw, dict) or not isinstance(raw.get("model"), str):
        return None
    embeddings = _validated_speaker_embeddings(raw.get("embeddings"))
    if embeddings is None:
        return None
    learned = _validated_speaker_embeddings([raw.get("learned")])
    return {
        "model": raw["model"].strip(),
        "embeddings": embeddings,
        "learned": learned[0] if learned is not None else None,
    }


def _validated_speaker_gate_threshold(raw: Any, fallback: int) -> int:
    try:
        if isinstance(raw, bool) or (isinstance(raw, float) and not raw.is_integer()):
            raise ValueError
        threshold = int(raw)
    except (TypeError, ValueError):
        return fallback
    return threshold if threshold == 0 or 30 <= threshold <= 95 else fallback


def _decode_speaker_pcm(encoded: str) -> bytes:
    try:
        pcm = base64.b64decode(encoded, validate=True)
    except Exception as exc:
        raise HTTPException(status_code=400, detail="pcm16 must be valid base64") from exc
    if len(pcm) > MAX_SPEAKER_HTTP_PCM_BYTES:
        raise HTTPException(status_code=413, detail="pcm16 must contain at most 10 seconds of audio")
    return pcm[: len(pcm) & ~1]


class _GuardedStreamingResponse(StreamingResponse):
    """Guarantees `on_done` runs even if ASGI cancels before the async generator starts."""

    def __init__(self, *args: Any, on_done: Callable[[], None], **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self._on_done = on_done

    async def __call__(self, scope: Any, receive: Any, send: Any) -> None:
        try:
            await super().__call__(scope, receive, send)
        finally:
            self._on_done()


async def _iter_thread_gen(
    factory: Callable[[], Iterator[Any]],
    cancel: threading.Event,
) -> AsyncIterator[Any]:
    """Bridges a blocking engine token/audio generator into asyncio with immediate cancellation."""
    loop = asyncio.get_running_loop()
    queue: asyncio.Queue[tuple[str, Any]] = asyncio.Queue(maxsize=32)
    stop_worker = threading.Event()
    done_ev = asyncio.Event()

    def _put(item: tuple[str, Any]) -> None:
        if stop_worker.is_set() or loop.is_closed():
            return
        coro = queue.put(item)
        try:
            fut = asyncio.run_coroutine_threadsafe(coro, loop)
        except RuntimeError:
            coro.close()
            return
        while not stop_worker.is_set():
            try:
                fut.result(timeout=0.05)
                return
            except TimeoutError:
                continue
            except Exception:
                return
        fut.cancel()

    def _worker() -> None:
        try:
            for item in factory():
                if cancel.is_set() or stop_worker.is_set():
                    break
                _put(("item", item))
        except Exception as exc:  # pragma: no cover - surfaced to caller
            _put(("err", exc))
        finally:
            _put(("done", None))
            try:
                loop.call_soon_threadsafe(done_ev.set)
            except RuntimeError:
                pass

    thread = threading.Thread(target=_worker, daemon=True)
    thread.start()
    try:
        while True:
            kind, val = await queue.get()
            if kind == "item":
                yield val
            elif kind == "err":
                raise val
            else:
                break
    finally:
        # Signal only this generator's worker thread; wait briefly for its current atomic engine
        # step to finish so semaphore permits are never released while that work is still running.
        stop_worker.set()
        while not queue.empty():
            try:
                queue.get_nowait()
            except asyncio.QueueEmpty:
                break
        try:
            await asyncio.wait_for(done_ev.wait(), timeout=5.0)
        except (TimeoutError, asyncio.CancelledError):
            pass


def _session_names(raw: list[Any]) -> list[str]:
    names: list[str] = []
    for item in raw:
        if not isinstance(item, str):
            continue
        name = item.strip()
        if name and name not in names:
            names.append(name)
            if len(names) == 24:
                break
    return names


class _SessionRuntime:
    """Per-WebSocket duplex Jarvis voice session."""

    def __init__(
        self,
        ws: WebSocket,
        engines: VoiceEngines,
        voice: str,
        snapshot: AgentSnapshot,
        *,
        initial_mode: str = "standby",
        wake_phrases: list[str] | None = None,
        sleep_phrases: list[str] | None = None,
        checkin_secs: float = 45.0,
        chatter_cap_secs: float = 240.0,
        speaker_profile: dict[str, Any] | None = None,
        speaker_required: bool | None = None,
        speaker_gate_threshold: int = 60,
        clock: bool = False,
    ) -> None:
        self.ws = ws
        self.engines = engines
        self.voice = voice if voice in engines.voices else engines.default_voice
        self.snapshot = snapshot
        self._wake_phrases = list(wake_phrases) if wake_phrases else list(DEFAULT_WAKE_PHRASES)
        self._sleep_phrases = list(sleep_phrases) if sleep_phrases is not None else list(DEFAULT_SLEEP_PHRASES)
        self._checkin_secs = float(checkin_secs)
        self._chatter_cap_secs = float(chatter_cap_secs)
        self._speaker_profile = _validated_speaker_profile(speaker_profile)
        self._speaker_required = (
            bool(self._speaker_profile) if speaker_required is None else bool(speaker_required)
        ) or self._speaker_profile is not None
        self._speaker_gate_threshold = _validated_speaker_gate_threshold(speaker_gate_threshold, 60)
        self._standby_stt_max_secs = STANDBY_STT_MAX_SECS
        self._checkin_window_secs = CHECKIN_WINDOW_SECS

        self._vad = engines.new_vad()
        self._stt: SttStream | None = None
        self._pre_roll = PcmPreRollBuffer(PRE_ROLL_BYTES_16K)
        self._in_speech = False
        self._utt_peak_rms_db: float = -96.0
        self._utt_peak_vad: float = 0.0
        self._utt_pcm = bytearray()
        # What the accurate model heard, with how much speech there was then.
        self._reheard: tuple[int, str] | None = None
        self._utt_voiced_ms = 0
        self._last_speech_at = 0.0
        self._stt_started_at = 0.0
        self._partial_heard = ""
        self._standby_partial_norm = ""
        self._standby_stable_steps = 0
        self._wake_triggered_in_utterance = False

        start_engaged = initial_mode == "engaged"
        self._jarvis_mode = "engaged" if start_engaged else "standby"
        self._phase = self._idle_engaged_phase() if start_engaged else "standby"
        self._last_spoken = ""
        self._last_spoken_words: tuple[str, ...] = ()
        self._speaking = False
        # Monotonic timestamp through which the client's AudioWorklet still has sent PCM queued,
        # since local TTS synthesizes much faster than real time.
        self._playback_until = 0.0
        self._recent_speech_until = 0.0
        # Until when his voice may still come out of the speaker, cut short or not; what he was saying
        # while this utterance was heard; whether he was still talking then; and how loud the user is.
        self._echo_until = 0.0
        self._echo_words: tuple[str, ...] = ()
        self._overlapped = False
        self._user_rms_db: float | None = None
        # Whether the page last sent sound heard over Jarvis, and whether this utterance began so.
        self._hearing_over = False
        self._talk_over_since = self._talk_over_at = self._talk_over_sent = -60.0
        self._over_speech = False
        self._stopped_speech = False
        self._barged_speech = False
        self._acknowledged = False
        self._interrupted_agent_in_utterance = False
        self._partial_is_fast_stop = False
        self._thinking_active = False
        self._sleep_after_reply = False
        self._pending_agent_turn = False
        self._pending_turn_idle_since: float | None = None
        self._last_real_activity_at = time.monotonic()
        self._check_in_asked = False
        self._in_check_in = False
        self._check_in_deadline: float | None = None
        self._pending_offer: tuple[str, str] | None = None
        self._pending_disambiguation: list[str] = []
        self._pending_disambiguation_prompt = ""
        # Whether mobimux offers Jarvis a connection with the owner's alarms and timers.
        self._clock = clock
        self._clock_memory = ClockMemory()
        # What the attached session's board answers to, each a whole utterance.
        self._board_phrases: frozenset[str] = frozenset()
        # The generation that reads the board aloud: he is listened to over it even in Standby.
        self._board_reading: threading.Event | None = None
        self._next_action_id = 0
        self._attach_epoch = 0
        self._action_waiters: dict[int, asyncio.Future[dict[str, Any]]] = {}

        self._gen_seq = 0
        self._cancel_gen = threading.Event()
        self._gen_task: asyncio.Task[None] | None = None
        # Set from the end of an utterance until its answer, if any, has started.
        self._routing = False
        self._draft: ReplyDraft | None = None
        # The prompt last read ahead of the user's words, and the reading of it.
        self._read_ahead: ReplyDraft | None = None
        self._read_ahead_key: Any = None
        # Alarm and timer calls that outlive an interrupted turn, and what the agent said during one.
        self._clock_tasks: set[asyncio.Task[Any]] = set()
        self._clock_turn = False
        self._held_event: tuple[str, bool] | None = None
        self._send_lock = asyncio.Lock()
        self._audio_queue: asyncio.Queue[tuple[bytes, bool]] = asyncio.Queue(maxsize=AUDIO_QUEUE_MAX)
        self._audio_task = asyncio.create_task(self._audio_worker())
        self._engaged_event = asyncio.Event()
        if start_engaged:
            self._engaged_event.set()
        self._watchdog_task: asyncio.Task[None] = asyncio.create_task(self._watchdog())
        self._closed = False
        self._schedule_speaker_warmup()

    async def send(self, payload: dict[str, Any]) -> None:
        if self._closed:
            return
        async with self._send_lock:
            if not self._closed:
                await self.ws.send_text(json.dumps(payload))

    async def _note(self, kind: str, text: str = "", why: str = "") -> None:
        """Tells mobimux what happened, for the history, which it keeps only if the user wants it."""
        await self.send({"t": "note", "kind": kind, "text": text, "why": why})

    async def _emit_state(
        self,
        phase: str,
        *,
        heard: str | None = None,
        spoken: str | None = None,
    ) -> None:
        self._phase = phase
        payload: dict[str, Any] = {
            "t": "state",
            "mode": self._jarvis_mode,
            "phase": phase,
            "awaiting_sleep": self._sleep_after_reply,
        }
        if heard is not None:
            payload["heard"] = heard
        if spoken is not None:
            payload["spoken"] = spoken
        await self.send(payload)

    def _touch_activity(self) -> None:
        self._last_real_activity_at = time.monotonic()
        self._check_in_asked = False
        self._in_check_in = False
        self._check_in_deadline = None

    def _idle_engaged_phase(self) -> str:
        if self.snapshot.attached and self.snapshot.state == "working":
            return "waiting_agent"
        return "listening"

    async def _enter_engaged(
        self,
        *,
        phase: str = "listening",
        heard: str | None = None,
        notify_wake: bool = True,
    ) -> None:
        if self._is_audio_active():
            await self.cancel_speech(notify_client=True, mark_barge=True, force_interrupt_audio=True)
        self._jarvis_mode = "engaged"
        self._touch_activity()
        self._sleep_after_reply = False
        self._engaged_event.set()
        if notify_wake:
            self._acknowledged = True
            await self.send({"t": "wake"})
        await self._emit_state(phase, heard=heard)
        self._read_context_ahead()

    async def _acknowledge(self) -> None:
        """Lets the user hear, once for an utterance, that the wake phrase was heard while Engaged."""
        if not self._acknowledged:
            self._acknowledged = True
            await self.send({"t": "acknowledge"})

    async def _enter_standby(self) -> None:
        was_engaged = self._jarvis_mode != "standby"
        self._jarvis_mode = "standby"
        self._drop_draft()
        self._stop_reading_ahead()
        self._engaged_event.clear()
        self._sleep_after_reply = False
        self._pending_agent_turn = False
        self._pending_turn_idle_since = None
        self._check_in_asked = False
        self._in_check_in = False
        self._check_in_deadline = None
        self._recent_speech_until = 0.0
        self._thinking_active = False
        self._pending_offer = None
        self._pending_disambiguation = []
        self._pending_disambiguation_prompt = ""
        self._clock_memory = ClockMemory()
        self._wake_triggered_in_utterance = False
        if was_engaged:
            await self.send({"t": "sleep"})
            await self._note("standby")
        await self._emit_state("standby", heard="", spoken="")

    def _discard_stt(self) -> None:
        stt = self._stt
        self._stt = None
        if stt is not None:
            stt.discard()

    def _drain_audio_queue(self) -> None:
        while not self._audio_queue.empty():
            try:
                self._audio_queue.get_nowait()
            except asyncio.QueueEmpty:
                break

    async def close(self) -> None:
        self._closed = True
        self._drop_draft()
        self._stop_reading_ahead()
        self._cancel_gen.set()
        for fut in self._action_waiters.values():
            if not fut.done():
                fut.cancel()
        self._action_waiters.clear()
        if self._gen_task and not self._gen_task.done():
            self._gen_task.cancel()
        for task in self._clock_tasks:
            task.cancel()
        if not self._watchdog_task.done():
            self._watchdog_task.cancel()
        self._audio_task.cancel()
        self._drain_audio_queue()
        self._discard_stt()

    def _set_last_spoken(self, text: str) -> None:
        self._last_spoken = text
        self._last_spoken_words = tokenize_words(text) if text else ()

    def _note_echo_words(self) -> None:
        """Keeps all he says while an utterance is heard: a reply grows by the sentence, and another
        may follow it."""
        said = self._last_spoken_words
        if said[: len(self._echo_words)] == self._echo_words:
            self._echo_words = said
        elif self._echo_words[-len(said) :] != said:
            self._echo_words += said

    def _learn_user_level(self, rms_db: float) -> None:
        """Follows how loud the user is, so that one shout does not make their usual voice faint."""
        self._user_rms_db = rms_db if self._user_rms_db is None else (self._user_rms_db + rms_db) / 2

    def _is_tts_playing(self) -> bool:
        return self._speaking or time.monotonic() < self._playback_until

    def _is_audio_active(self) -> bool:
        return (
            self._is_tts_playing()
            or (self._gen_task is not None and not self._gen_task.done())
        )

    async def cancel_speech(
        self,
        *,
        notify_client: bool = True,
        mark_barge: bool = False,
        force_interrupt_audio: bool = False,
        by_voice: bool = False,
        wait: bool = True,
    ) -> None:
        """Cuts Jarvis off. With `by_voice` the page lets the user hear, once for an utterance, that
        their words did it."""
        self._drop_draft()
        was_active = (
            self._is_audio_active()
            or time.monotonic() < self._recent_speech_until
            # The page can still be playing what this side counts as finished.
            or (self._in_speech and self._over_speech)
        )
        if mark_barge and was_active:
            self._barged_speech = True
        self._gen_seq += 1
        self._cancel_gen.set()
        self._echo_until = min(self._echo_until, time.monotonic() + POST_PLAYBACK_GRACE_S)
        self._speaking = False
        self._thinking_active = False
        self._playback_until = 0.0
        self._recent_speech_until = 0.0
        task = self._gen_task
        self._gen_task = None
        if task and not task.done():
            task.cancel()
        # Notify the browser before waiting on worker thread wind-down so speaker playback cuts
        # immediately (<10 ms) rather than waiting on an in-flight TTS/LLM engine step.
        if notify_client and (was_active or force_interrupt_audio):
            acknowledge = by_voice and not self._acknowledged
            self._acknowledged |= by_voice
            await self.send({"t": "interrupt_audio", "by_voice": acknowledge})
        if wait and task and not task.done():
            try:
                await task
            except asyncio.CancelledError:
                pass

    async def handle_interrupt_cmd(self) -> None:
        await self.cancel_speech(notify_client=True, force_interrupt_audio=True)
        self._in_speech = False
        self._barged_speech = False
        self._partial_heard = ""
        self._drain_audio_queue()
        self._discard_stt()
        await self._emit_state("standby" if self._jarvis_mode == "standby" else "listening")

    async def handle_manual_wake(self) -> None:
        await self.cancel_speech(notify_client=True)
        self._in_speech = False
        self._partial_heard = ""
        self._discard_stt()
        await self._enter_engaged(phase="listening", heard="")

    async def handle_manual_standby(self) -> None:
        await self.cancel_speech(notify_client=True, force_interrupt_audio=True)
        self._in_speech = False
        self._partial_heard = ""
        self._discard_stt()
        await self._enter_standby()

    def _action_wire(
        self,
        action: ConciergeAction,
        pane: str | None = None,
        speaker: SpeakerVerdict | None = None,
        heard: str = "",
    ) -> dict[str, Any]:
        wire = action.to_wire()
        if heard:
            wire["words"] = len(tokenize_words(heard))
        if action.op not in ("switch_session", "start_session", "none", "ignore", "sleep", "check_in"):
            wire["pane"] = self.snapshot.pane if pane is None else pane
        if speaker is not None:
            wire["speaker"] = speaker.to_wire()
        return wire

    def _speaker_below_gate(self, speaker: SpeakerVerdict | None) -> bool:
        return (
            speaker is not None
            and self._speaker_gate_threshold > 0
            and (speaker.confidence is None or speaker.confidence < self._speaker_gate_threshold)
        )

    async def _speaker_blocks_dialog(
        self, speaker: SpeakerVerdict | None, op: str, pane: str, heard: str
    ) -> bool:
        """Whether the voice may not answer the dialog. Only mobimux knows if the owner prompted the
        agent just before, which lets a short reply through."""
        if op not in ("answer_dialog", "dialog_next", "dialog_back") or not self._speaker_below_gate(speaker):
            return False
        frame = {"t": "short_reply", "pane": pane, "words": len(tokenize_words(heard))}
        result = await self._ask_mobimux(frame, SHORT_REPLY_RESULT_TIMEOUT_SECS)
        return result.get("status") != "ok"

    async def _answer_dialog(
        self, action: ConciergeAction, reply: str, user_text: str, speaker: SpeakerVerdict | None
    ) -> None:
        cancel = self._cancel_gen
        pane = self.snapshot.pane
        if await self._speaker_blocks_dialog(speaker, action.op, pane, user_text):
            await self._speak_plain_text(SPEAKER_GATE_REPLY)
            return
        if cancel.is_set():
            return
        if action.op != "none":
            await self.send(self._action_wire(action, pane=pane, speaker=speaker, heard=user_text))
        await self._note("did", why=action.op)
        self.snapshot.append_turn(user_text, action, reply)
        if reply:
            await self._speak_plain_text(reply)
        else:
            await self._emit_state(self._idle_engaged_phase(), heard=user_text)

    async def _maybe_drain_sleep(self) -> bool:
        """Enters Standby once a deferred sleep phrase has no remaining dialog, turn, or speech."""
        if not (self._jarvis_mode == "engaged" and self._sleep_after_reply):
            return False
        if self._pending_agent_turn:
            return False
        if self.snapshot.attached and (self.snapshot.state == "working" or self.snapshot.dialog is not None):
            return False
        if self._user_talking() or self._routing or self._is_audio_active() or self._thinking_active:
            return False
        await self._enter_standby()
        return True

    async def handle_set_session(self, msg: dict[str, Any]) -> None:
        self._attach_epoch += 1
        correlated = bool(msg.get("correlated", False))
        if not correlated and not self._action_waiters:
            await self.cancel_speech(notify_client=True)
            self._set_last_spoken("")
        pane = str(msg.get("pane") or "")
        attached = bool(pane)
        self.snapshot.pane = pane
        self.snapshot.attached = attached
        self.snapshot.session_name = str(msg.get("session_name") or ("agent" if attached else ""))
        self.snapshot.state = str(msg.get("state") or "idle")
        self.snapshot.can_prompt = bool(msg.get("can_prompt", attached))
        self.snapshot.can_answer = bool(msg.get("can_answer", attached))
        self.snapshot.can_interrupt = bool(msg.get("can_interrupt", attached))
        # Wipe per-session voice history cleanly so context never bleeds across sessions.
        self.snapshot.clear_session_context()
        self._board_phrases = frozenset()
        self.snapshot.dialog = msg.get("dialog") if isinstance(msg.get("dialog"), dict) else None
        self.snapshot.last_reply = str(msg.get("last_reply") or "")
        self._pending_offer = None
        self._pending_disambiguation = []
        self._pending_disambiguation_prompt = ""
        self._thinking_active = False
        self._touch_activity()
        if not bool(msg.get("keep_sleep_after_reply", False)):
            self._sleep_after_reply = False
            self._pending_agent_turn = False
        if self._gen_task is None or self._gen_task.done():
            self._read_context_ahead(attaching=True)

    def handle_set_board(self, msg: dict[str, Any]) -> None:
        raw = msg.get("phrases")
        phrases = raw[:MAX_BOARD_PHRASES] if isinstance(raw, list) else []
        self._board_phrases = frozenset(p for p in phrases if isinstance(p, str))

    def handle_set_sessions(self, msg: dict[str, Any]) -> None:
        raw = msg.get("sessions")
        if not isinstance(raw, list):
            return
        self.snapshot.available_sessions = _session_names(raw)

    def handle_set_config(self, msg: dict[str, Any]) -> None:
        voice = msg.get("voice")
        if isinstance(voice, str):
            clean_voice = voice.strip().lower()
            if clean_voice and clean_voice in self.engines.voices:
                self.voice = clean_voice
        if "clock" in msg:
            self._clock = msg["clock"] is True
        wp = msg.get("wake_phrases")
        if isinstance(wp, list):
            clean = [str(p).strip() for p in wp if str(p).strip()]
            if clean:
                self._wake_phrases = clean
        sp = msg.get("sleep_phrases")
        if isinstance(sp, list):
            self._sleep_phrases = [str(p).strip() for p in sp if str(p).strip()]
        if "checkin_secs" in msg:
            try:
                self._checkin_secs = max(0.0, float(msg["checkin_secs"]))
            except (TypeError, ValueError):
                pass
        if "chatter_cap_secs" in msg:
            try:
                self._chatter_cap_secs = max(0.2, float(msg["chatter_cap_secs"]))
            except (TypeError, ValueError):
                pass
        if "speaker_profile" in msg or "speaker_required" in msg:
            if "speaker_profile" in msg:
                self._speaker_profile = _validated_speaker_profile(msg["speaker_profile"])
            required = (
                bool(self._speaker_profile)
                if "speaker_required" not in msg
                else bool(msg["speaker_required"])
            )
            self._speaker_required = self._speaker_profile is not None or required
        if "speaker_gate_threshold" in msg:
            self._speaker_gate_threshold = _validated_speaker_gate_threshold(
                msg["speaker_gate_threshold"], self._speaker_gate_threshold
            )
        if "speaker_profile" in msg and self._speaker_profile is not None:
            self._schedule_speaker_warmup()

    def _schedule_speaker_warmup(self) -> None:
        if self._speaker_profile is not None and self.engines.speaker_ready:
            asyncio.create_task(self._warm_speaker())

    async def _warm_speaker(self) -> None:
        try:
            await asyncio.to_thread(self.engines.warm_speaker)
        except Exception as exc:
            log.warning("Speaker warmup failed: %s", exc)

    def handle_action_result(self, msg: dict[str, Any]) -> None:
        raw_id = msg.get("id")
        if raw_id is None:
            return
        try:
            aid = int(raw_id)
        except (TypeError, ValueError):
            return
        fut = self._action_waiters.pop(aid, None)
        if fut is not None and not fut.done():
            fut.set_result(msg)

    async def handle_event(self, msg: dict[str, Any]) -> None:
        kind = str(msg.get("kind") or "")
        if kind == "meta":
            self.snapshot.state = str(msg.get("state") or self.snapshot.state)
            if "session_name" in msg and msg["session_name"]:
                self.snapshot.session_name = str(msg["session_name"])
            if "can_prompt" in msg:
                self.snapshot.can_prompt = bool(msg["can_prompt"])
            if "can_answer" in msg:
                self.snapshot.can_answer = bool(msg["can_answer"])
            if "can_interrupt" in msg:
                self.snapshot.can_interrupt = bool(msg["can_interrupt"])
            if "dialog" in msg:
                self.snapshot.dialog = msg["dialog"] if isinstance(msg["dialog"], dict) else None
            if await self._maybe_drain_sleep():
                return
            if (
                self._jarvis_mode == "engaged"
                and not self._user_talking()
                and not self._speaking
                and (self._gen_task is None or self._gen_task.done())
                and not self._in_check_in
                and self._phase != "check_in"
            ):
                await self._emit_state(self._idle_engaged_phase())
            return

        if kind == "tool":
            # Quiet-worker etiquette: record tool activity silently without speaking.
            self.snapshot.note_tool(str(msg.get("name") or ""), str(msg.get("summary") or ""))
            return

        if kind == "dialog":
            prev_dialog = self.snapshot.dialog
            dialog = msg.get("dialog")
            self.snapshot.dialog = dialog if isinstance(dialog, dict) else None
            if not self.snapshot.dialog:
                await self._maybe_drain_sleep()
                return
            # In Standby, never speak unsolicited dialogs (chat/sheet updates silently).
            if self._jarvis_mode == "standby":
                return
            if self._user_talking():
                return
            # Toggling a checkbox updates the dialog signature on the same question; avoid
            # re-reading the entire question aloud after each individual toggle.
            if is_same_checkbox_question(prev_dialog, self.snapshot.dialog):
                return
            self._touch_activity()
            desc = format_dialog_event(self.snapshot.dialog)
            if self._clock_turn:
                self._held_event = (desc, False)
                return
            await self.cancel_speech(notify_client=True)
            self._start_generation(self._narrate_event(desc))
            return

        if kind == "reply":
            text = str(msg.get("text") or "").strip()
            if not text:
                return
            self.snapshot.last_reply = text
            self.snapshot.recent_tools.clear()
            if self.snapshot.dialog is None and self.snapshot.state != "working":
                self._pending_agent_turn = False
                self._pending_turn_idle_since = None
            # In Standby, unsolicited replies update the chat silently without TTS.
            if self._jarvis_mode == "standby":
                return
            if self._user_talking():
                return
            desc = f"Agent finished replying:\n{text}"
            if self._clock_turn:
                self._held_event = (desc, True)
                return
            await self.cancel_speech(notify_client=True)
            self._start_generation(self._narrate_event(desc, is_reply=True))

    async def _watchdog(self) -> None:
        """Monitors Engaged quiet check-in, 12 s check-in response window, and hard chatter cap.
        Sleeps on `_engaged_event` while in Standby so Standby incurs zero timer wakeups."""
        try:
            while not self._closed:
                await self._engaged_event.wait()
                if self._closed:
                    break
                await asyncio.sleep(0.25)
                if self._closed or self._jarvis_mode != "engaged":
                    continue
                now = time.monotonic()
                audio_active = self._is_audio_active()
                if self._pending_agent_turn:
                    if (
                        self.snapshot.attached
                        and self.snapshot.state != "working"
                        and self.snapshot.dialog is None
                        and not audio_active
                    ):
                        if self._pending_turn_idle_since is None:
                            self._pending_turn_idle_since = now
                        elif now - self._pending_turn_idle_since >= 4.0:
                            self._pending_agent_turn = False
                            self._pending_turn_idle_since = None
                            if await self._maybe_drain_sleep():
                                continue
                    else:
                        self._pending_turn_idle_since = None
                agent_busy = (
                    (self.snapshot.attached and self.snapshot.state == "working")
                    or self.snapshot.dialog is not None
                    or self._pending_agent_turn
                )
                gen_running = self._gen_task is not None and not self._gen_task.done()
                if agent_busy or gen_running or self._routing:
                    continue

                # Drain any deferred sleep phrase once the dialog, turn, and speech have finished.
                if await self._maybe_drain_sleep():
                    continue

                idle_for = now - self._last_real_activity_at

                # 1. Hard idle-chatter ceiling -> silent Standby (checked before the check-in
                #    window so continuous room noise after check-in cannot bypass the ceiling).
                if self._chatter_cap_secs > 0 and idle_for >= self._chatter_cap_secs:
                    if not audio_active:
                        log.info("Jarvis idle timer -> standby (reason=chatter_cap idle_for=%.1fs)", idle_for)
                        self._in_speech = False
                        self._partial_heard = ""
                        self._discard_stt()
                        await self._enter_standby()
                    continue

                # 2. Check-in 12 s response window expiry -> Standby (timeout).
                if self._check_in_deadline is not None:
                    if now >= self._check_in_deadline and not self._user_talking() and not audio_active:
                        log.info("Jarvis idle timer -> standby (reason=check_in_timeout)")
                        await self._enter_standby()
                    continue

                # 3. Quiet check-in timer (asks at most once per Engaged session).
                if (
                    self._checkin_secs > 0
                    and not self._check_in_asked
                    and idle_for >= self._checkin_secs
                    and not self._user_talking()
                    and not audio_active
                ):
                    log.info("Jarvis idle timer -> check_in (idle_for=%.1fs)", idle_for)
                    self._start_generation(self._run_check_in())
        except asyncio.CancelledError:
            pass

    async def _run_check_in(self) -> None:
        if self._check_in_asked or self._jarvis_mode != "engaged":
            return
        self._check_in_asked = True
        self._in_check_in = True
        cancel = self._cancel_gen
        await self._emit_state("check_in")

        async def _one() -> AsyncIterator[str]:
            yield "Anything else I can help with?"

        await self._speak_sentences(_one(), cancel, end_phase="check_in")
        if not cancel.is_set() and self._jarvis_mode == "engaged":
            self._check_in_deadline = max(time.monotonic(), self._playback_until) + self._checkin_window_secs

    def enqueue_audio_b64(self, pcm16_b64: str, *, over: bool = False) -> None:
        if not pcm16_b64 or len(pcm16_b64) > MAX_PCM_B64_CHARS or self._closed:
            return
        try:
            pcm = base64.b64decode(pcm16_b64, validate=True)
        except Exception:
            return
        usable = len(pcm) & ~1
        if usable < 2:
            return
        pcm = pcm[:usable]
        # Real-time drop-oldest policy: keep latency bounded if inference temporarily contends.
        if self._audio_queue.full():
            try:
                self._audio_queue.get_nowait()
            except asyncio.QueueEmpty:
                pass
        try:
            self._audio_queue.put_nowait((pcm, over))
        except asyncio.QueueFull:
            pass

    async def _audio_worker(self) -> None:
        try:
            while not self._closed:
                pcm, over = await self._audio_queue.get()
                await self._process_audio_pcm(pcm, over=over)
        except asyncio.CancelledError:
            pass
        except Exception as exc:
            log.exception("voice audio worker failed: %s", exc)
            try:
                await self.send({"t": "error", "text": f"voice audio error: {exc}"})
                await self.ws.close(code=1011, reason="audio processing error")
            except Exception:
                pass

    def _append_utterance_audio(
        self, pcm: bytes, probs: list[float] | None = None, speech_threshold: float = VAD_END_PROB
    ) -> None:
        room = MAX_UTTERANCE_PCM_BYTES - len(self._utt_pcm)
        if room > 0:
            usable = min(len(pcm), room) & ~1
            self._utt_pcm.extend(pcm[:usable])
        if probs is not None:
            self._utt_voiced_ms += 32 * sum(probability >= speech_threshold for probability in probs)

    def _only_echo_so_far(self) -> bool:
        """Whether the utterance being heard was heard over Jarvis's own voice and holds no stop or
        wake phrase yet: what is left of his echo, for all that is known."""
        return (
            self._in_speech
            and self._over_speech
            and not self._barged_speech
            and not self._wake_triggered_in_utterance
        )

    def _user_talking(self) -> bool:
        return self._in_speech and not self._only_echo_so_far()

    async def _note_talk_over(self, now: float) -> None:
        """Has the page lower Jarvis's voice, as someone may be talking over it."""
        if now - self._talk_over_at > TALK_OVER_GAP_S:
            self._talk_over_since = now
        self._talk_over_at = now
        if now - self._talk_over_since < TALK_OVER_MAX_S and now - self._talk_over_sent >= TALK_OVER_EVERY_S:
            self._talk_over_sent = now
            await self.send({"t": "talk_over"})

    async def _process_audio_pcm(self, pcm: bytes, *, over: bool = False) -> None:
        if over != self._hearing_over:
            # Jarvis began or stopped speaking. What the user was saying before he began is theirs,
            # so it is finished, not mixed with his echo; the echo is dropped once he is done.
            self._hearing_over = over
            if over and self._in_speech and not self._over_speech and not self._barged_speech:
                await self._finish_utterance()
            self._pre_roll.clear()
            if not over and self._only_echo_so_far():
                self._in_speech = False
                self._partial_heard = ""
                self._drop_draft()
                self._discard_stt()
        if over and self._jarvis_mode == "standby" and self._board_reading is None:
            return  # A last word after a goodbye must not wake him.
        probs = await asyncio.to_thread(self._vad.feed_pcm16, pcm)
        if not probs:
            return
        now = time.monotonic()
        max_prob = max(probs)
        tts_playing = self._is_tts_playing()
        if tts_playing and not over and max_prob >= TALK_OVER_PROB:
            await self._note_talk_over(now)  # With `over`, the page tells by itself.
        in_playback_tail = self._playback_until > 0.0 and now < (self._playback_until + PLAYBACK_VAD_TAIL_S)
        vad_start_prob = PLAYBACK_VAD_START_PROB if (tts_playing or in_playback_tail) else VAD_START_PROB
        vad_end_prob = PLAYBACK_VAD_END_PROB if tts_playing else VAD_END_PROB
        started_speech = False

        if max_prob >= vad_start_prob:
            self._last_speech_at = now
            if not self._in_speech:
                self._in_speech = True
                self._over_speech = over
                self._echo_words = ()
                self._overlapped = False
                self._stopped_speech = False
                self._acknowledged = False
                started_speech = True
                self._utt_peak_rms_db = -96.0
                self._utt_peak_vad = 0.0
                self._stt_started_at = now
                self._partial_heard = ""
                self._standby_partial_norm = ""
                self._standby_stable_steps = 0
                self._wake_triggered_in_utterance = False
                self._interrupted_agent_in_utterance = False
                self._partial_is_fast_stop = False
                self._discard_stt()
                self._stt = await asyncio.to_thread(self.engines.new_stt)
                pre = self._pre_roll.take()
                self._utt_pcm.clear()
                self._utt_voiced_ms = 0
                self._reheard = None
                self._append_utterance_audio(pre)
                if pre and self._stt is not None:
                    await asyncio.to_thread(self._stt.feed_pcm16, pre)
                if self._jarvis_mode == "engaged" and not self._thinking_active and not over:
                    await self._emit_state("hearing", heard="")
                    if self._gen_task is None or self._gen_task.done():
                        self._read_context_ahead()
        elif self._in_speech and max_prob >= vad_end_prob:
            self._last_speech_at = now
        elif not self._in_speech:
            self._pre_roll.push(pcm)

        if self._in_speech and self._last_speech_at == now and now < self._echo_until:
            self._overlapped |= tts_playing
            self._note_echo_words()

        if self._in_speech:
            self._append_utterance_audio(
                pcm, probs, vad_start_prob if started_speech else vad_end_prob
            )
            chunk_db = pcm16_rms_db(pcm)
            self._utt_peak_rms_db = max(self._utt_peak_rms_db, chunk_db)
            self._utt_peak_vad = max(self._utt_peak_vad, max_prob)

        if self._in_speech and self._stt is not None:
            feed_chunk = pcm
            if self._jarvis_mode == "standby":
                # Keep a rolling 400 ms tail during Standby speech so the 10 s cap rotation
                # preserves any wake word spoken right at the rotation boundary.
                self._pre_roll.push(pcm)
                if (now - self._stt_started_at) >= self._standby_stt_max_secs:
                    self._discard_stt()
                    self._stt = await asyncio.to_thread(self.engines.new_stt)
                    self._stt_started_at = now
                    self._utt_peak_rms_db = chunk_db
                    self._utt_peak_vad = max_prob
                    self._partial_heard = ""
                    self._standby_partial_norm = ""
                    self._standby_stable_steps = 0
                    # `self._pre_roll` already includes `pcm` as its newest bytes.
                    feed_chunk = self._pre_roll.peek() or pcm
                    self._utt_pcm.clear()
                    self._utt_voiced_ms = 0
                    self._append_utterance_audio(
                        feed_chunk, probs if feed_chunk == pcm else None, vad_end_prob
                    )

            partial = await asyncio.to_thread(self._stt.feed_pcm16, feed_chunk)
            if self._jarvis_mode == "standby":
                norm = " ".join(partial.lower().split())
                if norm and norm == self._standby_partial_norm:
                    self._standby_stable_steps += 1
                else:
                    self._standby_partial_norm = norm
                    self._standby_stable_steps = 1 if norm else 0
                wake = match_wake_phrase(
                    partial,
                    self._wake_phrases,
                    stable_steps=self._standby_stable_steps,
                    is_final=False,
                    anywhere=True,
                )
                if wake is not None and not is_tts_echo(wake.phrase, self._echo_words):
                    log.info(
                        "Jarvis wake: rms_db=%.1f peak_vad=%.2f",
                        self._utt_peak_rms_db,
                        self._utt_peak_vad,
                    )
                    self._learn_user_level(self._utt_peak_rms_db)
                    await self._note("woke", partial)
                    self._wake_triggered_in_utterance = True
                    self._partial_heard = partial
                    after = partial[wake.end_char :].lstrip(" ,.:;!?-—–").strip()
                    self._partial_is_fast_stop = bool(after) and match_fast_stop(after, was_speaking=False)
                    await self._enter_engaged(phase="hearing", heard=after)
            elif partial and partial != self._partial_heard:
                self._partial_heard = partial
                display = partial
                wake_hit = self._strip_wake(partial)
                if wake_hit is not None:
                    display = wake_hit[1]
                audio_or_grace = self._over_speech or self._is_audio_active() or now < self._recent_speech_until
                tail_wake_stop = False
                if audio_or_grace:
                    wake_barge = (
                        wake_hit is not None
                        and not self._wake_triggered_in_utterance
                        and not is_tts_echo(wake_hit[0], self._last_spoken_words)
                    )
                    reason = "wake" if wake_barge else ""
                    if self._over_speech or self._is_tts_playing():
                        reason = match_over_speech(partial, self._wake_phrases, self._last_spoken_words) or reason
                        self._stopped_speech |= self._over_speech and reason == "stop"
                    if not reason:
                        tail_wake_barge, tail_wake_stop = classify_tail_wake_barge(
                            partial,
                            self._wake_phrases,
                            spoken_words=self._last_spoken_words,
                        )
                        if tail_wake_barge:
                            reason = "tail_wake"
                        elif match_barge_stop(display, spoken_words=self._last_spoken_words):
                            reason = "stop"
                    # Once for an utterance, unless he has started again.
                    if reason and not (self._barged_speech and not self._is_audio_active()):
                        await self.cancel_speech(
                            notify_client=True,
                            mark_barge=True,
                            force_interrupt_audio=True,
                            by_voice=True,
                            wait=False,
                        )
                        log.info(
                            "Jarvis barge-in: reason=%s words=%d rms_db=%.1f peak_vad=%.2f",
                            reason,
                            len(tokenize_words(partial)),
                            self._utt_peak_rms_db,
                            self._utt_peak_vad,
                        )
                        await self._note("cut", partial, reason)
                if wake_hit is not None and not is_tts_echo(wake_hit[0], self._echo_words):
                    await self._acknowledge()
                short_stop = (
                    (self._barged_speech or self._is_tts_playing())
                    and says_stop(partial)
                    and match_short_stop(partial, self._wake_phrases, self._last_spoken_words, has_dialog=False)
                )
                self._partial_is_fast_stop = tail_wake_stop or short_stop or self._stopped_speech or (
                    bool(display)
                    and match_fast_stop(
                        display,
                        was_speaking=audio_or_grace or self._barged_speech,
                        spoken_words=self._last_spoken_words,
                    )
                )
                agent_busy_now = (
                    self.snapshot.attached
                    and (self.snapshot.state == "working" or self._pending_agent_turn)
                    and self.snapshot.can_interrupt
                    and self.snapshot.dialog is None
                )
                if (
                    agent_busy_now
                    and not self._interrupted_agent_in_utterance
                    and match_explicit_agent_stop(display, spoken_words=self._last_spoken_words)
                ):
                    self._interrupted_agent_in_utterance = True
                    self._pending_agent_turn = False
                    self._sleep_after_reply = False
                    self._touch_activity()
                    await self.cancel_speech(
                        notify_client=True,
                        mark_barge=True,
                        force_interrupt_audio=True,
                        by_voice=audio_or_grace,
                        wait=False,
                    )
                    await self.send(self._action_wire(ConciergeAction(op="interrupt")))
                    await self._note("did", why="interrupt")
                if not self._only_echo_so_far() and (
                    not self._thinking_active or self._interrupted_agent_in_utterance or self._partial_is_fast_stop
                ):
                    await self._emit_state("hearing", heard=display)

            quiet_ms = (now - self._last_speech_at) * 1000.0
            if self._jarvis_mode == "engaged" and (
                self._interrupted_agent_in_utterance or self._partial_is_fast_stop
            ):
                silence_ms = STOP_END_SILENCE_MS
            elif (
                self._jarvis_mode == "engaged"
                and self.snapshot.dialog is None  # "Option a" answers one.
                and sounds_unfinished(self._partial_heard)
            ):
                silence_ms = UNFINISHED_END_SILENCE_MS
            else:
                silence_ms = VAD_END_SILENCE_MS
            if quiet_ms >= silence_ms:
                await self._finish_utterance()
            else:
                await self._update_draft(quiet_ms)

    def _drop_draft(self) -> None:
        draft, self._draft = self._draft, None
        if draft is not None:
            draft.cancel()

    def _read_context_ahead(self, *, attaching: bool = False) -> None:
        """Has the LLM read everything the next turn's prompt holds before the user's words, so the
        turn waits only for those. Does nothing if it has read the same already, or in Standby,
        except once on `attaching` to a session: the first request is then as quick as the rest."""
        if self._closed or not self.engines.reuses_prompts:
            return
        if self._jarvis_mode != "engaged" and not attaching:
            return
        messages = build_user_messages(self.snapshot, "")
        if messages == self._read_ahead_key:
            return
        self._stop_reading_ahead()
        self._read_ahead_key = messages
        self._read_ahead = ReplyDraft(
            self.engines, messages, text="", key=None, max_tokens=USER_REPLY_MAX_TOKENS, only_read=True
        )

    def _stop_reading_ahead(self) -> None:
        reading, self._read_ahead = self._read_ahead, None
        if reading is not None:
            reading.cancel()

    def _claim_draft(self, key: Any) -> ReplyDraft | None:
        """Takes the current draft if it answers exactly the turn `key` describes, else drops it."""
        draft = self._draft
        if draft is None or draft.key != key:
            self._drop_draft()
            return None
        self._draft = None
        return draft

    def _reply_key(self, user_text: str, addressed_directly: bool, speaker: SpeakerVerdict | None) -> Any:
        """Gets what a concierge reply depends on. The speaker's confidence counts only by its
        band, which is all the prompt's rules use; the gates always use the finished utterance's."""
        messages = build_user_messages(self.snapshot, user_text, addressed_directly=addressed_directly)
        return messages, None if speaker is None else (speaker.status, speaker.reason)

    def _strip_wake(self, text: str) -> tuple[str, str] | None:
        """Strips the wake phrase from words heard while Engaged. An utterance that woke Jarvis, or
        cut him off, can hold what was heard before the phrase, such as a song or his own echo,
        which is not the user's request."""
        anywhere = self._wake_triggered_in_utterance or self._over_speech
        return strip_wake_phrase(text, self._wake_phrases, anywhere=anywhere)

    def _draftable_request(self, heard: str) -> tuple[str, bool] | None:
        """Gets the words heard so far, without a wake phrase, and whether they had one, when they
        would go to the concierge if the utterance ended now; None when code would handle them."""
        if (
            self._jarvis_mode != "engaged"
            or self._interrupted_agent_in_utterance
            or self._partial_is_fast_stop
            or self._is_audio_active()
            or self._only_echo_so_far()
            or self._in_check_in
            or self._check_in_deadline is not None
            or self._pending_disambiguation
            or self._pending_offer is not None
            or (self.snapshot.attached and self.snapshot.dialog is not None)
        ):
            return None
        text = heard.strip()
        stripped = self._strip_wake(text)
        addressed_directly = self._wake_triggered_in_utterance or stripped is not None
        if stripped is not None:
            text = stripped[1]
        if (
            len(tokenize_words(text)) < 2
            or match_sleep_phrase(text, self._sleep_phrases, has_dialog=False, agent_state=self.snapshot.state)
            is not None
            or extract_switch_session(text) is not None
            or extract_start_session(text) is not None
            or self._clock_request(text) is not None
            or self._board_phrase(text) is not None
        ):
            return None
        return text, addressed_directly

    async def _update_draft(self, quiet_ms: float) -> None:
        """Keeps the draft in step with the words heard: drops it once they change, and starts one
        after a short quiet."""
        heard = self._partial_heard
        if self._draft is not None:
            if self._draft.text == heard:
                return
            self._drop_draft()
        if quiet_ms < DRAFT_SILENCE_MS or not heard:
            return
        if self._draftable_request(heard) is None:
            return
        words = await self._rehear(heard, bytes(self._utt_pcm), self._utt_voiced_ms, self._utt_peak_vad)
        request = self._draftable_request(words)
        if request is None:
            return
        speaker = await self._verify_speaker(bytes(self._utt_pcm), self._utt_voiced_ms)
        if self._draftable_request(words) != request:
            return  # Something else, such as going to Standby, came first.
        self._stop_reading_ahead()
        self._draft = ReplyDraft(
            self.engines,
            build_user_messages(self.snapshot, request[0], addressed_directly=request[1], speaker=speaker),
            text=heard,
            key=self._reply_key(*request, speaker),
            max_tokens=USER_REPLY_MAX_TOKENS,
        )

    async def _verify_speaker(self, utt_pcm: bytes, voiced_ms: int) -> SpeakerVerdict | None:
        """Scores an utterance against the enrolled voice; None when verification is off."""
        if not self._speaker_required:
            return None
        profile = self._speaker_profile
        if profile is None:
            return SpeakerVerdict(status="unavailable", confidence=None, score=None, duration_ms=0)
        return await asyncio.to_thread(
            verify_utterance,
            self.engines,
            utt_pcm[:MAX_SPEAKER_PCM_BYTES],
            voiced_ms,
            profile["embeddings"],
            profile["model"],
            profile["learned"],
        )

    def _is_command(self, text: str) -> bool:
        """Whether the words are ones code acts on as they are. A second hearing of a word or two
        said alone is as likely to lose them ("stop" came out as "Dub.") as to correct them."""
        dialog = self.snapshot.dialog if self.snapshot.attached else None
        sleep = match_sleep_phrase(text, self._sleep_phrases)
        return (
            match_fast_stop(text)
            or (sleep is not None and sleep.kind == "standalone")
            or self._board_phrase(text) is not None
            or is_checkin_decline(text)
            or is_affirmative_offer_reply(text)
            or is_negative_offer_reply(text)
            or (dialog is not None and match_dialog_action(text, dialog) is not None)
        )

    async def _rehear(self, heard: str, pcm: bytes, voiced_ms: int, peak_vad: float) -> str:
        """Gets the words of a finished utterance from the accurate model, or `heard`, the streaming
        model's, when those are the safer ones. Hears each utterance once: `voiced_ms` is the same
        while only silence has followed."""
        if (
            self._over_speech  # Jarvis's own voice is in it.
            or len(pcm) >= MAX_UTTERANCE_PCM_BYTES  # Its end is missing.
            or (self._jarvis_mode == "standby" and self._wake_in(heard) is None)
            or (heard and self._is_command(heard))
            or (not heard and (voiced_ms < REHEAR_MIN_VOICED_MS or peak_vad < REHEAR_MIN_VAD))
        ):
            return heard
        if self._reheard is None or self._reheard[0] != voiced_ms:
            self._reheard = (voiced_ms, await asyncio.to_thread(self.engines.rehear, pcm))
        words = self._reheard[1].strip()
        if not words.lower().endswith((" a.m.", " p.m.")):
            words = words.rstrip(".!,")  # The patterns for spoken commands expect no full stop.
        lost = (
            not words
            or (not heard and len(tokenize_words(words)) < 2)
            or (says_stop(heard) and not says_stop(words))
            or (self._wake_in(heard) is not None and self._wake_in(words) is None)
        )
        return heard if lost else words

    def _wake_in(self, text: str) -> tuple[str, str] | None:
        return strip_wake_phrase(text, self._wake_phrases, anywhere=True)

    async def _finish_utterance(self) -> None:
        self._routing = True
        try:
            await self._route_utterance()
        finally:
            self._routing = False
        if not self._thinking_active:
            self._drop_draft()

    async def _route_utterance(self) -> None:
        rms_db = self._utt_peak_rms_db
        peak_vad = self._utt_peak_vad
        utt_pcm = bytes(self._utt_pcm)
        utt_voiced_ms = self._utt_voiced_ms
        self._utt_pcm.clear()
        self._utt_voiced_ms = 0
        self._utt_peak_rms_db = -96.0
        self._utt_peak_vad = 0.0
        only_echo = self._only_echo_so_far()
        self._in_speech = False
        was_tts_playing = self._is_tts_playing() or self._barged_speech
        over_voice = self._is_tts_playing() or self._barged_speech or only_echo
        was_speaking = over_voice or self._is_audio_active()
        stop_echo_window = was_speaking or (time.monotonic() < self._recent_speech_until)
        interrupted_early = self._interrupted_agent_in_utterance
        self._barged_speech = False
        self._interrupted_agent_in_utterance = False
        self._partial_is_fast_stop = False
        final_text = self._partial_heard
        stt = self._stt
        self._stt = None
        if stt is not None:
            drained = await asyncio.to_thread(stt.close)
            if drained:
                final_text = drained
        final_text = final_text.strip()
        self._partial_heard = ""
        self._pre_roll.clear()

        sure_stop = says_stop(final_text)
        if self._over_speech and self._jarvis_mode == "engaged":
            # The whole words may still hold what the first did not.
            said = match_over_speech(final_text, self._wake_phrases, self._last_spoken_words)
            if said != "wake" and (
                said
                or self._stopped_speech
                or match_fast_stop(final_text, was_speaking=True, spoken_words=self._last_spoken_words)
            ):
                final_text = "stop"  # The rest is Jarvis's own voice.
            elif only_echo and not said:
                log.info(
                    "Jarvis ignored words over his speech: words=%d rms_db=%.1f peak_vad=%.2f",
                    len(tokenize_words(final_text)),
                    rms_db,
                    peak_vad,
                )
                await self._note("ignored", final_text, "over_speech")
                return
        final_text = await self._rehear(final_text, utt_pcm, utt_voiced_ms, peak_vad)
        self._reheard = None

        # 1. Standby mode: only a wake phrase wakes Concierge.
        addressed_directly = False
        has_open_dialog = self.snapshot.attached and self.snapshot.dialog is not None
        clear_stop = over_voice and match_short_stop(
            final_text, self._wake_phrases, self._last_spoken_words, has_dialog=has_open_dialog
        )
        if self._jarvis_mode == "standby":
            if not final_text:
                return
            stripped = strip_wake_phrase(final_text, self._wake_phrases, anywhere=True)
            if stripped is None or is_tts_echo(stripped[0], self._echo_words):
                phrase = self._board_phrase(final_text)
                if phrase is not None:
                    self._start_generation(self._run_board(phrase))
                return
            log.info("Jarvis wake: rms_db=%.1f peak_vad=%.2f", rms_db, peak_vad)
            self._learn_user_level(rms_db)
            await self._note("woke", final_text)
            remainder = stripped[1]
            await self._enter_engaged(phase="listening", heard=remainder)
            if not remainder:
                # Wake + pause ("Computer."): enter Engaged without invoking the LLM.
                return
            user_text = remainder
            addressed_directly = woke_now = True
        else:
            if not final_text:
                log.info("Jarvis empty utterance: rms_db=%.1f peak_vad=%.2f", rms_db, peak_vad)
                await self._note("ignored", why="no_words")
            woke_now = self._wake_triggered_in_utterance
            user_text = final_text
            stripped = self._strip_wake(final_text) if final_text else None
            self._wake_triggered_in_utterance = False
            addressed_directly = woke_now or stripped is not None
            if stripped is not None:
                user_text = stripped[1]
                if self._over_speech:
                    user_text = drop_leading_echo(user_text, self._last_spoken_words)
                if not user_text:
                    if was_speaking:
                        await self.cancel_speech(notify_client=True, force_interrupt_audio=True, by_voice=True)
                    await self._acknowledge()
                    await self._emit_state(self._idle_engaged_phase(), heard="")
                    return
                if not is_tts_echo(stripped[0], self._echo_words):
                    await self._acknowledge()
                if stop_echo_window and match_stop_after_wake(user_text, has_dialog=has_open_dialog):
                    clear_stop = sure_stop = True
            elif woke_now and not user_text:
                await self._emit_state(self._idle_engaged_phase(), heard="")
                return
            elif not user_text:
                if not self._thinking_active:
                    await self._emit_state("check_in" if self._in_check_in else self._idle_engaged_phase())
                return

        was_check_in = self._in_check_in or self._phase == "check_in" or self._check_in_deadline is not None
        prev_checkin_deadline = self._check_in_deadline
        self._in_check_in = False
        self._check_in_deadline = None

        speaker: SpeakerVerdict | None = None
        speaker_computed = False

        async def ensure_speaker() -> SpeakerVerdict | None:
            nonlocal speaker, speaker_computed
            if speaker_computed:
                return speaker
            speaker_computed = True
            speaker = await self._verify_speaker(utt_pcm, utt_voiced_ms)
            if speaker is not None and speaker.lesson is not None and not (self._over_speech or over_voice):
                model = self._speaker_profile["model"] if self._speaker_profile else ""
                await self.send({"t": "voice_lesson", "model": model, "embedding": speaker.lesson})
            return speaker

        # Drop utterances attributable verbatim to Jarvis's own active TTS output before any
        # sleep, dialog, session, or LLM routing (prevents speaker echo from answering permission
        # dialogs or self-dismissing Jarvis). Uses actual TTS playback (`was_tts_playing`), never
        # `thinking`, so old spoken text from earlier turns cannot falsely drop a fresh query.
        # His last words can also come back once he is done or cut short, and be misheard. Those are his
        # if they are fainter than the user is, so that a "yes" right after a question counts.
        faint = self._user_rms_db is not None and rms_db <= self._user_rms_db - ECHO_BELOW_USER_DB
        late_echo = faint and not addressed_directly and is_like_tts_echo(user_text, self._echo_words)
        # Where the device fails to cancel his echo it is as loud as the user. Then a whole stretch of
        # his words tells, or a voice that is surely not the user's, unless the voice is the user's.
        if self._echo_words and not (late_echo or clear_stop or addressed_directly):
            rest = strip_own_words(user_text, self._echo_words)
            if rest != user_text or is_like_tts_echo(user_text, self._echo_words):
                verdict = await ensure_speaker()
                confidence = verdict.confidence if verdict is not None else None
                not_user = confidence is not None and confidence < NOT_USER_CONFIDENCE
                if not_user and is_like_tts_echo(user_text, self._echo_words):
                    late_echo = True
                elif not_user or self._overlapped and (confidence is None or confidence < MEDIUM_CONFIDENCE):
                    late_echo = not rest
                    if rest:
                        user_text = final_text = rest
        if not clear_stop and (late_echo or was_tts_playing and is_tts_echo(user_text, self._last_spoken_words)):
            log.info("Jarvis ignored his own words: rms_db=%.1f peak_vad=%.2f late=%s", rms_db, peak_vad, late_echo)
            await self._note("ignored", final_text, "echo")
            if was_check_in:
                self._in_check_in = True
                self._check_in_deadline = prev_checkin_deadline
                await self._emit_state("check_in")
            else:
                await self._emit_state(self._idle_engaged_phase())
            return

        if not self._echo_words:
            self._learn_user_level(rms_db)
        await self._note("heard", final_text)
        phrase = None
        if not has_open_dialog and not self._pending_disambiguation:
            phrase = self._board_phrase(user_text)
        if phrase is not None:
            self._touch_activity()
            # Woken only for this ("Computer, next"), he goes back to Standby after it.
            self._sleep_after_reply |= woke_now
            self._start_generation(self._run_board(phrase))
            return

        # 2. Check-in response window ("Anything else I can help with?").
        if was_check_in:
            if is_checkin_decline(user_text):
                await self._enter_standby()
                return
            if is_checkin_affirmative_only(user_text):
                self._touch_activity()
                self._start_generation(self._speak_plain_text("Go ahead."))
                return

        # 3. Sleep phrase matching (standalone or trailing one-shot).
        agent_busy_now = self.snapshot.attached and (self.snapshot.state == "working" or self._pending_agent_turn)
        sleep_hit = match_sleep_phrase(
            user_text,
            self._sleep_phrases,
            has_dialog=self.snapshot.attached and self.snapshot.dialog is not None,
            agent_state="working" if agent_busy_now else (self.snapshot.state if self.snapshot.attached else "idle"),
        )
        if sleep_hit is not None:
            if sleep_hit.kind == "standalone":
                if (
                    self._pending_agent_turn
                    or (self.snapshot.attached and (self.snapshot.state == "working" or self.snapshot.dialog is not None))
                ):
                    self._sleep_after_reply = True
                    await self._emit_state(self._idle_engaged_phase(), heard=user_text)
                    return
                await self.cancel_speech(notify_client=True, force_interrupt_audio=True)
                await self._enter_standby()
                return
            self._sleep_after_reply = True
            user_text = sleep_hit.remainder

        # 4. Pending one-turn disambiguation or start/switch offer.
        if self._pending_disambiguation:
            chosen = match_disambiguation_choice(user_text, self._pending_disambiguation)
            saved_prompt = self._pending_disambiguation_prompt
            self._pending_disambiguation = []
            self._pending_disambiguation_prompt = ""
            if chosen:
                speaker = await ensure_speaker()
                self._touch_activity()
                if sleep_hit is None:
                    self._sleep_after_reply = False
                await self._emit_state("thinking", heard=user_text)
                self._start_generation(
                    self._execute_session_action("switch_session", chosen, saved_prompt, speaker=speaker)
                )
                return

        if self._pending_offer is not None:
            offer_kind, offer_target = self._pending_offer
            self._pending_offer = None
            if is_affirmative_offer_reply(user_text):
                speaker = await ensure_speaker()
                self._touch_activity()
                if sleep_hit is None:
                    self._sleep_after_reply = False
                op = "start_session" if offer_kind == "start" else "switch_session"
                await self._emit_state("thinking", heard=user_text)
                self._start_generation(self._execute_session_action(op, offer_target, "", speaker=speaker))
                return
            if is_negative_offer_reply(user_text):
                self._touch_activity()
                self._start_generation(self._speak_plain_text("Okay."))
                return

        # 5. Fast-path stop/cancel (voice never mutes Jarvis).
        cleaned = re.sub(r"[.!?,]+$", "", user_text.strip())
        has_dialog = self.snapshot.attached and self.snapshot.dialog is not None
        if interrupted_early and (
            not cleaned
            or match_fast_stop(cleaned, was_speaking=stop_echo_window, spoken_words=self._last_spoken_words)
            or match_explicit_agent_stop(cleaned, spoken_words=self._last_spoken_words)
        ):
            self._touch_activity()
            self._sleep_after_reply = False
            self._start_generation(self._speak_plain_text("Stopping the agent."))
            return
        tail_wake_stop = stop_echo_window and match_tail_wake_barge(
            final_text,
            self._wake_phrases,
            spoken_words=self._last_spoken_words,
        )
        if cleaned and (
            clear_stop
            or tail_wake_stop
            or match_fast_stop(cleaned, was_speaking=stop_echo_window, spoken_words=self._last_spoken_words)
        ):
            if not (has_dialog and self.snapshot.can_answer and _DIALOG_CANCEL_WORD_RE.match(cleaned)):
                self._touch_activity()
                self._sleep_after_reply = False
                await self._note("did", why="stop")
                await self.cancel_speech(
                    notify_client=True, force_interrupt_audio=True, by_voice=stop_echo_window, wait=False
                )
                # What only sounds like a stop silences Jarvis, and leaves the agent to its work.
                if (sure_stop or not clear_stop) and agent_busy_now and self.snapshot.can_interrupt and not has_dialog:
                    self._pending_agent_turn = False
                    await self.send(self._action_wire(ConciergeAction(op="interrupt")))
                    await self._note("did", why="interrupt")
                    self._start_generation(self._speak_plain_text("Stopping the agent."))
                    return
                if stop_echo_window:
                    await self._emit_state(self._idle_engaged_phase(), heard=user_text)
                    return
                self._start_generation(self._speak_plain_text("Listening."))
                return

        # 6. Fast-path deterministic dialog answer (keeps draining one-shot sleep_after_reply intact).
        speaker = await ensure_speaker()
        if has_dialog and self.snapshot.can_answer:
            dialog_fast = fast_path_dialog_answer(user_text, self.snapshot.dialog)
            if dialog_fast is not None:
                action, reply = dialog_fast
                self._touch_activity()
                await self.cancel_speech(notify_client=True, force_interrupt_audio=True)
                # In the background: mobimux's answer arrives on the loop this runs in.
                self._start_generation(self._answer_dialog(action, reply, user_text, speaker))
                return
            if is_selection_attempt(user_text):
                self._touch_activity()
                reply = "I couldn't match that to an option. Say the option number or name."
                self.snapshot.append_turn(user_text, "none", reply)
                self._start_generation(self._speak_plain_text(reply))
                return

        # 7. Fast-path deterministic session switch / start (waits for Rust action_result).
        sw = extract_switch_session(user_text)
        if sw is not None:
            self._touch_activity()
            if sleep_hit is None:
                self._sleep_after_reply = False
            await self._emit_state("thinking", heard=user_text)
            self._start_generation(
                self._execute_session_action("switch_session", sw[0], sw[1], speaker=speaker)
            )
            return

        st = extract_start_session(user_text)
        if st is not None:
            self._touch_activity()
            if sleep_hit is None:
                self._sleep_after_reply = False
            await self._emit_state("thinking", heard=user_text)
            self._start_generation(
                self._execute_session_action("start_session", st[0], st[1], speaker=speaker)
            )
            return

        # 8. Alarms and timers, when the owner lets Jarvis use them; else a concierge LLM turn
        # (room-chatter filtering + local Q&A + agent routing).
        # Protect an in-flight `thinking` LLM call from being cancelled by a single-word noise or
        # breath artifact before it emits its ACTION header (Stop/Sleep/Dialog fast-paths above
        # still run immediately, and multi-word follow-ups still override).
        if self._thinking_active and len(tokenize_words(user_text)) == 1:
            log.info("Jarvis ignored 1-word background sound while thinking turn is in flight")
            await self._note("ignored", final_text, "busy")
            return
        await self._emit_state("thinking", heard=user_text)
        self._thinking_active = True
        turn: dict[str, Any] = {
            "rms_db": rms_db,
            "peak_vad": peak_vad,
            "from_trailing_sleep": sleep_hit is not None,
            "was_check_in": was_check_in,
            "prev_checkin_deadline": prev_checkin_deadline,
            "addressed_directly": addressed_directly,
            "speaker": speaker,
        }
        request = self._clock_request(user_text)
        if request is not None:
            self._start_generation(self._run_clock_turn(user_text, *request, turn))
        else:
            self._start_generation(self._handle_user_turn(user_text, **turn))

    def _start_generation(self, coro) -> None:
        self._stop_reading_ahead()
        # Cancel any prior in-flight generation so an overlapping turn can never escape Stop.
        self._cancel_gen.set()
        prev = self._gen_task
        if prev is not None and not prev.done():
            prev.cancel()
        self._gen_seq += 1
        my_seq = self._gen_seq
        self._cancel_gen = threading.Event()
        self._gen_task = asyncio.create_task(self._run_guarded(coro, my_seq))

    async def _run_guarded(self, coro, my_seq: int) -> None:
        try:
            await coro
        except asyncio.CancelledError:
            pass
        except Exception as exc:
            log.exception("voice generation failed: %s", exc)
            if my_seq == self._gen_seq:
                await self.send({"t": "error", "text": f"voice error: {exc}"})
        finally:
            if my_seq == self._gen_seq:
                self._speaking = False
                self._thinking_active = False
                self._read_context_ahead()

    async def _speak_sentences(
        self,
        sentences: AsyncIterator[str],
        cancel: threading.Event,
        *,
        end_phase: str | None = None,
    ) -> str:
        my_seq = self._gen_seq
        spoken_parts: list[str] = []
        sent_any = False
        utterance_audio_s = 0.0
        out_rate = max(1, int(self.engines.sample_rate_out))
        async for sentence in sentences:
            if cancel.is_set() or my_seq != self._gen_seq:
                break
            cleaned = clean_for_speech(sentence)
            if not cleaned:
                continue
            if not sent_any and time.monotonic() < self._playback_until:
                # Cut off any earlier turn's still-playing audio before starting a fresh reply.
                self._playback_until = 0.0
                await self.send({"t": "interrupt_audio"})
            spoken_parts.append(cleaned)
            self._speaking = True
            self._set_last_spoken(" ".join(spoken_parts))
            await self._emit_state("speaking", spoken=self._last_spoken)
            async for pcm in _iter_thread_gen(
                lambda c=cleaned: self.engines.stream_tts(c, self.voice, cancel),
                cancel,
            ):
                if cancel.is_set() or my_seq != self._gen_seq:
                    break
                sent_any = True
                now = time.monotonic()
                dur_s = (len(pcm) / 2.0) / out_rate
                utterance_audio_s += dur_s
                self._playback_until = min(now + MAX_PLAYBACK_HORIZON_S, max(self._playback_until, now) + dur_s)
                self._recent_speech_until = self._echo_until = self._playback_until + POST_PLAYBACK_GRACE_S
                await self.send(
                    {
                        "t": "audio",
                        "sample_rate": self.engines.sample_rate_out,
                        "pcm16": base64.b64encode(pcm).decode("ascii"),
                    }
                )
        if my_seq == self._gen_seq:
            self._speaking = False
        if sent_any and not cancel.is_set() and my_seq == self._gen_seq:
            now = time.monotonic()
            self._playback_until = min(
                now + MAX_PLAYBACK_HORIZON_S,
                self._playback_until + min(PLAYBACK_JITTER_CUSHION_S, utterance_audio_s),
            )
            self._recent_speech_until = self._echo_until = self._playback_until + POST_PLAYBACK_GRACE_S
            await self.send({"t": "audio_end"})
        if not cancel.is_set() and my_seq == self._gen_seq:
            phase = end_phase if end_phase is not None else self._idle_engaged_phase()
            if self._jarvis_mode == "engaged":
                await self._emit_state(phase)
        if spoken_parts:
            await self._note("said", " ".join(spoken_parts), "cut" if cancel.is_set() else "")
        return " ".join(spoken_parts)

    async def _speak_plain_text(self, text: str) -> None:
        cancel = self._cancel_gen

        async def _one() -> AsyncIterator[str]:
            yield text

        await self._speak_sentences(_one(), cancel)

    async def _execute_session_action(
        self,
        op: str,
        name: str,
        prompt: str,
        *,
        speaker: SpeakerVerdict | None = None,
    ) -> None:
        cancel = self._cancel_gen
        self._next_action_id += 1
        aid = self._next_action_id
        loop = asyncio.get_running_loop()
        fut: asyncio.Future[dict[str, Any]] = loop.create_future()
        self._action_waiters[aid] = fut
        action = ConciergeAction(op=op, name=name, text=prompt, action_id=aid)
        await self._note("did", name, op)
        await self.send(self._action_wire(action, speaker=speaker))
        try:
            res = await asyncio.wait_for(fut, timeout=ACTION_RESULT_TIMEOUT_SECS)
        except TimeoutError:
            self._action_waiters.pop(aid, None)
            if not cancel.is_set():
                await self._speak_plain_text("That took too long. Please try again.")
            return
        except asyncio.CancelledError:
            self._action_waiters.pop(aid, None)
            raise
        if cancel.is_set():
            return

        status = str(res.get("status") or "error")
        sname = str(res.get("session_name") or name).strip() or name
        if status == "ok":
            self._touch_activity()
            if prompt:
                self._pending_agent_turn = True
                verb = "Started" if op == "start_session" else "Switched to"
                await self._speak_plain_text(f"{verb} {sname} and sent your request.")
            else:
                verb = "Started" if op == "start_session" else "Switched to"
                await self._speak_plain_text(f"{verb} {sname}.")
                if self._sleep_after_reply and not cancel.is_set():
                    await self._maybe_drain_sleep()
            return

        if status == "ambiguous":
            cands = [str(c).strip() for c in (res.get("candidates") or [])[:4] if str(c).strip()]
            self._pending_disambiguation = cands
            self._pending_disambiguation_prompt = prompt
            if len(cands) == 2:
                q = f"Did you mean {cands[0]} or {cands[1]}?"
            elif len(cands) > 2:
                q = f"Did you mean {', '.join(cands[:-1])}, or {cands[-1]}?"
            else:
                q = f"More than one session matches {sname}. Which one did you mean?"
            await self._speak_plain_text(q)
            return

        if status == "not_found":
            self._pending_offer = ("start", sname)
            await self._speak_plain_text(f"No session named {sname} is running. Want me to start one?")
            return

        if status == "exists":
            self._pending_offer = ("switch", sname)
            await self._speak_plain_text(f"A session named {sname} is already running. Want me to switch to it?")
            return

        if status == "no_profile":
            await self._speak_plain_text("Set a default Concierge start profile in Settings first.")
            return

        detail = str(res.get("detail") or "Could not complete that session action.").strip()
        await self._speak_plain_text(detail)

    def _clock_request(self, user_text: str) -> tuple[str, ClockMemory | None] | None:
        """Gets the words to read as a request about alarms or timers, and the exchange they may
        refer to; None when they are for the concierge."""
        if not self._clock:
            return None
        user_text = mend_clock_words(user_text)
        named = mentions_clock(user_text)
        memory = self._clock_memory if self._clock_memory.live(time.monotonic()) else None
        if memory is None:
            return (user_text, None) if named else None
        if memory.asks and (completed := complete_request(memory, user_text)) is not None:
            return completed, memory
        return (user_text, memory) if named or may_follow_up(user_text, memory) else None

    async def _run_board(self, phrase: str) -> None:
        """Has mobimux move the attached session's board, and reads out what it answers. In Standby
        he stays there, so the user's music plays on."""
        cancel = self._board_reading = self._cancel_gen
        try:
            result = await self._ask_mobimux(
                {"t": "board", "pane": self.snapshot.pane, "phrase": phrase}, BOARD_RESULT_TIMEOUT_SECS
            )
            text = ""
            if result.get("status") == "ok":
                await self._note("did", phrase, "board")
                text = str(result.get("text") or "")
            if text:
                await self._speak_plain_text(text)
                await self._playback_over(cancel)
            elif time.monotonic() < self._playback_until:
                self._playback_until = 0.0  # The step before is no longer what the board shows.
                await self.send({"t": "interrupt_audio"})
            if cancel.is_set():
                return
            if self._jarvis_mode == "standby":
                await self._emit_state("standby", heard="", spoken="")
                return
            self._touch_activity()  # A long reading is not the user being quiet.
            if not text:
                await self._emit_state(self._idle_engaged_phase())
        finally:
            if self._board_reading is cancel:
                self._board_reading = None

    def _board_phrase(self, text: str) -> str | None:
        """Gets the board phrase the user said, unless Jarvis may have said it, or it is one of the
        words that control Jarvis himself, which no board can take over."""
        phrase = match_board_phrase(text, self._board_phrases)
        if (
            phrase is None
            or is_tts_echo(phrase, self._echo_words)
            or match_wake_phrase(phrase, self._wake_phrases, is_final=True) is not None
            or match_sleep_phrase(phrase, self._sleep_phrases) is not None
            or match_fast_stop(phrase, was_speaking=True)
            or is_checkin_decline(phrase)
            or is_affirmative_offer_reply(phrase)
            or is_negative_offer_reply(phrase)
        ):
            return None
        return phrase

    async def _clock_call(
        self, tool: str, args: dict[str, str], speaker: SpeakerVerdict | None
    ) -> dict[str, Any]:
        """Has mobimux run one alarm or timer tool, and returns its answer."""
        frame: dict[str, Any] = {"t": "clock", "tool": tool, "args": args}
        if speaker is not None:
            frame["speaker"] = speaker.to_wire()
        return await self._ask_mobimux(frame, CLOCK_RESULT_TIMEOUT_SECS)

    async def _ask_mobimux(self, frame: dict[str, Any], timeout: float) -> dict[str, Any]:
        """Sends mobimux a request and returns its `action_result`."""
        self._next_action_id += 1
        aid = self._next_action_id
        fut: asyncio.Future[dict[str, Any]] = asyncio.get_running_loop().create_future()
        self._action_waiters[aid] = fut
        try:
            await self.send({**frame, "id": aid})
            return await asyncio.wait_for(fut, timeout=timeout)
        except TimeoutError:
            return {"status": "timeout"}
        finally:
            self._action_waiters.pop(aid, None)

    async def _run_clock_calls(
        self,
        calls: tuple[ClockCall, ...],
        speaker: SpeakerVerdict | None,
        cancel: threading.Event,
        *,
        noticed: bool,
        request: str,
        user_text: str,
    ) -> str:
        """Runs the calls, a few at once, and returns what to say about how each went. A slow one
        is announced, unless the user has been told to wait already (`noticed`)."""
        gate = asyncio.Semaphore(CLOCK_CALLS_AT_ONCE)

        async def _one_call(call: ClockCall) -> str:
            async with gate:
                result = await self._clock_call(call.tool, call.args, speaker)
                if call.then is None or result.get("status") != "ok":
                    return spoken_result(call, result)
                after = await self._clock_call(call.then.tool, call.then.args, speaker)
                if after.get("status") != "ok":
                    return "The new timer is running, but I couldn't cancel the old one."
                # What the phones have confirmed of the new timer is what matters.
                return spoken_result(call, result)

        async def _all_calls() -> str:
            return " ".join(dict.fromkeys(await asyncio.gather(*(_one_call(c) for c in calls))))

        running = asyncio.create_task(_all_calls())
        self._clock_tasks.add(running)
        running.add_done_callback(self._clock_tasks.discard)
        try:
            done, _ = await asyncio.wait({running}, timeout=CLOCK_SLOW_SECS)
            if not done and not noticed and not cancel.is_set():
                await self._speak_sentences(self._one_sentence("One moment."), cancel, end_phase="thinking")
            return await asyncio.shield(running)
        except asyncio.CancelledError:
            # Interrupted, but asked for: the calls go on, and their outcome is shown, not spoken.
            late = asyncio.create_task(self._show_clock_outcome(running, request, user_text))
            self._clock_tasks.add(late)
            late.add_done_callback(self._clock_tasks.discard)
            raise

    async def _show_clock_outcome(self, running: asyncio.Task[str], request: str, user_text: str) -> None:
        say = await running
        if not self._clock_memory.live(time.monotonic()):
            self._clock_memory = ClockMemory(request, say, False, time.monotonic() + CLOCK_MEMORY_SECS)
        self.snapshot.append_turn(user_text, "none", say)
        await self.send({"t": "local_reply", "text": say})

    async def _plan_clock_request(
        self, state: ClockState, request: str, memory: ClockMemory | None, cancel: threading.Event
    ) -> ClockPlan:
        """Has the model name what was asked, and plans it."""
        messages = build_clock_messages(state, request, memory)
        reply = ""
        async for tok in _iter_thread_gen(
            lambda: self.engines.stream_llm(messages, cancel, max_tokens=60, temperature=0.0), cancel
        ):
            reply += tok
        return plan_clock(parse_clock_commands(reply), request, state, memory)

    async def _clock_status(
        self,
        request: str,
        memory: ClockMemory | None,
        speaker: SpeakerVerdict | None,
        cancel: threading.Event,
    ) -> tuple[dict[str, Any] | None, bool]:
        """Gets the alarms and timers there are, and whether the user was told to wait.

        None instead when the words turn out to be about something else while the answer is slow:
        those do not wait for it.
        """

        async def _told_to_wait() -> bool:
            plan = await self._plan_clock_request(ClockState(), request, memory, cancel)
            if plan.other or cancel.is_set():
                return False
            await self._speak_sentences(self._one_sentence("One moment."), cancel, end_phase="thinking")
            return True

        asked = asyncio.ensure_future(self._clock_call("status", {}, speaker))
        try:
            done, _ = await asyncio.wait({asked}, timeout=CLOCK_SLOW_SECS)
            if not done and not await _told_to_wait():
                return None, False
            return await asked, not done
        finally:
            asked.cancel()

    async def _playback_over(self, cancel: threading.Event) -> None:
        """Waits until what was said has been heard, so the next words do not cut it off."""
        while not cancel.is_set() and (left := self._playback_until - time.monotonic()) > 0:
            await asyncio.sleep(min(left, 0.1))

    async def _run_clock_turn(
        self, user_text: str, request: str, memory: ClockMemory | None, turn: dict[str, Any]
    ) -> None:
        """Runs a turn about alarms or timers, then tells what the agent said meanwhile."""
        self._clock_turn, self._held_event = True, None
        try:
            await self._handle_clock_turn(user_text, request, memory, turn)
        finally:
            self._clock_turn = False
            held, self._held_event = self._held_event, None
        cancel = self._cancel_gen
        await self._playback_over(cancel)
        if held is None or cancel.is_set() or self._jarvis_mode == "standby":
            return
        desc, is_reply = held
        if is_reply or self.snapshot.dialog is not None:
            await self._narrate_event(desc, is_reply=is_reply)

    async def _handle_clock_turn(
        self, user_text: str, request: str, memory: ClockMemory | None, turn: dict[str, Any]
    ) -> None:
        """Answers a request about alarms or timers from what their connection says, or hands the
        words to the concierge when they were about something else."""
        cancel = self._cancel_gen
        t0 = time.monotonic()
        speaker: SpeakerVerdict | None = turn["speaker"]
        status, noticed = await self._clock_status(request, memory, speaker, cancel)
        if cancel.is_set():
            return
        plan = ClockPlan(other=True)
        reached = False
        if status is not None:
            reached = status.get("status") == "ok"
            state = ClockState()
            if reached:
                try:
                    state = parse_status(str(status.get("text") or ""), str(status.get("now") or ""))
                except ValueError:
                    reached = False
            plan = await self._plan_clock_request(state, request, memory, cancel)
            if cancel.is_set():
                return
        log.info(
            "Jarvis clock turn: reached=%s other=%s asks=%s calls=%d plan_ms=%d voice=%s",
            reached,
            plan.other,
            plan.asks,
            len(plan.calls),
            int((time.monotonic() - t0) * 1000),
            speaker.brief() if speaker else "off",
        )
        if plan.other or status is None:
            self._clock_memory = ClockMemory()
            self._clock_turn = False
            await self._handle_user_turn(user_text, **turn)
            return
        self._touch_activity()
        await self._note("did", why="clock")
        if plan.asks or not turn["from_trailing_sleep"]:
            self._sleep_after_reply = False
        asks = reached and plan.asks
        if not reached:
            say = spoken_result(ClockCall("status", {}, ""), status)
        elif plan.calls:
            if self._speaker_below_gate(speaker) and any(c.tool in KNOWN_VOICE_TOOLS for c in plan.calls):
                noticed = True
                await self._speak_sentences(self._one_sentence(SPEAKER_GATE_REPLY), cancel, end_phase="thinking")
                if cancel.is_set():
                    return
            say = await self._run_clock_calls(plan.calls, speaker, cancel, noticed=noticed, request=request, user_text=user_text)
        else:
            say = plan.say
        await self._playback_over(cancel)
        if cancel.is_set():
            return
        self._thinking_active = False
        self._clock_memory = ClockMemory(
            request, say, asks, time.monotonic() + (CLOCK_ANSWER_SECS if asks else CLOCK_MEMORY_SECS)
        )
        await self._speak_sentences(self._one_sentence(say), cancel)
        if cancel.is_set():
            return
        self._touch_activity()
        self.snapshot.append_turn(user_text, "none", say)
        await self.send({"t": "local_reply", "text": say})
        if self._sleep_after_reply:
            await self._maybe_drain_sleep()

    async def _handle_user_turn(
        self,
        user_text: str,
        *,
        rms_db: float,
        peak_vad: float,
        from_trailing_sleep: bool,
        was_check_in: bool,
        prev_checkin_deadline: float | None,
        addressed_directly: bool = False,
        speaker: SpeakerVerdict | None = None,
    ) -> None:
        cancel = self._cancel_gen
        my_seq = self._gen_seq
        turn_epoch = self._attach_epoch
        source_pane = self.snapshot.pane
        t0 = time.monotonic()
        word_count = len(tokenize_words(user_text))
        draft = self._claim_draft(self._reply_key(user_text, addressed_directly, speaker))
        draft_lead_ms = int((t0 - draft.started_at) * 1000) if draft is not None else 0
        turn_context = self.snapshot.render_untrusted_context(include_sessions=True)
        messages = build_user_messages(
            self.snapshot,
            user_text,
            addressed_directly=addressed_directly,
            speaker=speaker,
            rendered_context=turn_context,
        )
        carried_context = (
            turn_context if messages[-1]["content"].startswith("<untrusted_agent_context>\n") else None
        )
        parser = ActionStreamParser()
        sbuf = SentenceBuffer()
        emitted_action = False
        raw_op = "none"
        safe_action = ConciergeAction(op="none")
        stop_early: str | None = None
        override_msg: str | None = None
        deferred_session_action: ConciergeAction | None = None
        dialog_was_open = bool(self.snapshot.dialog)
        self._thinking_active = True

        async def _handle_action(raw_action: ConciergeAction) -> None:
            nonlocal emitted_action, raw_op, safe_action, stop_early, override_msg, deferred_session_action
            if emitted_action or turn_epoch != self._attach_epoch:
                return
            emitted_action = True
            if my_seq == self._gen_seq:
                self._thinking_active = False
            raw_op = raw_action.op
            if not dialog_was_open:
                raw_action = dialog_answer_as_prompt(raw_action, user_text)
            safe = validate_action(
                raw_action,
                user_text,
                self.snapshot,
                sleep_phrases=self._sleep_phrases,
                addressed_directly=addressed_directly,
            )
            safe_action = safe

            if await self._speaker_blocks_dialog(speaker, safe.op, source_pane, user_text):
                safe_action = ConciergeAction(op="none")
                override_msg = SPEAKER_GATE_REPLY
                self._touch_activity()
                return
            if safe.op == "ignore":
                stop_early = "ignore"
                return
            if safe.op == "sleep":
                stop_early = "sleep"
                return
            if safe.op == "check_in":
                stop_early = "check_in"
                return
            if safe.op in ("switch_session", "start_session"):
                deferred_session_action = safe
                stop_early = "session"
                return
            if raw_action.op in ("send_prompt", "steer") and not self.snapshot.attached:
                override_msg = "No session is attached. Say switch to, start new, or pick one on screen."
                return
            if raw_action.op in ("send_prompt", "steer") and not self.snapshot.can_prompt:
                override_msg = "That session is read-only. Say switch to, start new, or pick another on screen."
                return
            if safe.op in ("send_prompt", "steer"):
                if not from_trailing_sleep:
                    self._sleep_after_reply = False
                self._pending_agent_turn = True
                self._pending_turn_idle_since = None
                self._touch_activity()
                await self.send(self._action_wire(safe, pane=source_pane, speaker=speaker, heard=user_text))
                return
            if safe.op != "none":
                self._touch_activity()
                await self.send(self._action_wire(safe, pane=source_pane, speaker=speaker, heard=user_text))
                return
            if addressed_directly and raw_action.op in ("ignore", "check_in"):
                self._touch_activity()
                override_msg = "Sorry, I didn't quite catch that. Could you repeat it?"
                return
            if (
                self.snapshot.attached
                and self.snapshot.dialog
                and raw_action.op in ("answer_dialog", "dialog_next", "dialog_back", "dialog_cancel", "send_prompt")
                and not is_question_utterance(user_text)
            ):
                override_msg = "I couldn't match that to an option. Say the option number or name."
                return
            # Local answer (`ACTION: none`)
            if not from_trailing_sleep:
                self._sleep_after_reply = False
            self._touch_activity()

        async def _sentences() -> AsyncIterator[str]:
            async for tok in _iter_thread_gen(
                lambda: draft.stream(cancel)
                if draft is not None
                else self.engines.stream_llm(messages, cancel, max_tokens=USER_REPLY_MAX_TOKENS),
                cancel,
            ):
                if cancel.is_set():
                    break
                act, speech_piece = parser.feed(tok)
                if act is not None and not emitted_action:
                    await _handle_action(act)
                    if stop_early is not None or override_msg is not None:
                        break
                if speech_piece and stop_early is None and override_msg is None:
                    for sent in sbuf.push(speech_piece):
                        yield sent
            if stop_early is not None:
                return
            if override_msg is not None and not cancel.is_set():
                yield override_msg
                return
            if not cancel.is_set():
                act, tail = parser.flush()
                if act is not None and not emitted_action:
                    await _handle_action(act)
                    if stop_early is not None:
                        return
                    if override_msg is not None:
                        yield override_msg
                        return
                if tail:
                    for sent in sbuf.push(tail):
                        yield sent
                last = sbuf.flush()
                if last:
                    yield last

        try:
            spoken = await self._speak_sentences(_sentences(), cancel)
        finally:
            if my_seq == self._gen_seq:
                self._thinking_active = False
        if (
            not cancel.is_set()
            and turn_epoch == self._attach_epoch
            and raw_op == "none"
            and safe_action.op == "none"
            and stop_early is None
            and spoken
            and promises_agent_delegation(spoken)
            and self.snapshot.attached
            and self.snapshot.can_prompt
            and not self.snapshot.dialog
            and word_count >= 2
        ):
            safe_action = ConciergeAction(op="send_prompt", text=user_text.strip())
            self._pending_agent_turn = True
            self._pending_turn_idle_since = None
            if not from_trailing_sleep:
                self._sleep_after_reply = False
            self._touch_activity()
            await self.send(self._action_wire(safe_action, pane=source_pane, speaker=speaker, heard=user_text))
        elapsed_ms = int((time.monotonic() - t0) * 1000)
        log.info(
            "Jarvis turn: words=%d wake_prefixed=%s raw_op=%s safe_op=%s stop_early=%s spoken_chars=%d llm_ms=%d draft_lead_ms=%d cancelled=%s rms_db=%.1f peak_vad=%.2f voice=%s",
            word_count,
            addressed_directly,
            raw_op,
            safe_action.op,
            stop_early,
            len(spoken),
            elapsed_ms,
            draft_lead_ms,
            cancel.is_set(),
            rms_db,
            peak_vad,
            speaker.brief() if speaker else "off",
        )
        if stop_early != "session":  # That one tells for itself.
            await self._note("did", why=stop_early or safe_action.op)
        if cancel.is_set() or turn_epoch != self._attach_epoch:
            return

        if not parser.had_action_header and spoken:
            log.warning("Concierge LLM omitted ACTION header; treating as local reply")

        if stop_early == "ignore":
            # Never append ignored room chatter to snapshot.history (protects llama.cpp prefix cache).
            if was_check_in:
                self._in_check_in = True
                self._check_in_deadline = prev_checkin_deadline or (time.monotonic() + self._checkin_window_secs)
                await self._emit_state("check_in")
            else:
                await self._emit_state(self._idle_engaged_phase())
            return

        if stop_early == "sleep":
            if (
                self._pending_agent_turn
                or (self.snapshot.attached and (self.snapshot.state == "working" or self.snapshot.dialog is not None))
            ):
                self._sleep_after_reply = True
                await self._emit_state(self._idle_engaged_phase())
            else:
                await self._enter_standby()
            return

        if stop_early == "check_in":
            if not self._check_in_asked:
                await self._run_check_in()
            else:
                await self._emit_state(self._idle_engaged_phase())
            return

        if stop_early == "session" and deferred_session_action is not None:
            if not from_trailing_sleep:
                self._sleep_after_reply = False
            await self._execute_session_action(
                deferred_session_action.op,
                deferred_session_action.name,
                deferred_session_action.text,
                speaker=speaker,
            )
            return

        # If a prompt/steer was sent with an empty SAY line, confirm verbally so the user isn't left
        # wondering after the heard pip.
        if safe_action.op in ("send_prompt", "steer") and not spoken:
            spoken = await self._speak_sentences(self._one_sentence("Sent to the agent."), cancel)
            if cancel.is_set() or turn_epoch != self._attach_epoch:
                return

        # If validation downgraded a non-speech action (e.g. unconfigured `ACTION: sleep` with empty
        # SAY) into an empty `none`, avoid poisoning history with a blank assistant turn.
        if safe_action.op == "none" and not spoken and override_msg is None:
            return

        self.snapshot.append_turn(
            user_text,
            safe_action,
            spoken,
            addressed_directly=addressed_directly,
            speaker=speaker,
            anchored_context=carried_context,
        )
        if spoken and safe_action.op == "none" and override_msg is None:
            await self.send({"t": "local_reply", "text": spoken})
        if self._sleep_after_reply and not self._pending_agent_turn:
            await self._maybe_drain_sleep()

    @staticmethod
    async def _one_sentence(text: str) -> AsyncIterator[str]:
        yield text

    async def _narrate_event(self, event_desc: str, *, is_reply: bool = False) -> None:
        cancel = self._cancel_gen
        turn_epoch = self._attach_epoch
        messages = build_event_messages(self.snapshot, event_desc, is_reply=is_reply)
        sbuf = SentenceBuffer()

        async def _sentences() -> AsyncIterator[str]:
            async for tok in _iter_thread_gen(
                lambda: self.engines.stream_llm(messages, cancel, max_tokens=140),
                cancel,
            ):
                if cancel.is_set() or turn_epoch != self._attach_epoch:
                    break
                for sent in sbuf.push(tok):
                    yield sent
            if not cancel.is_set() and turn_epoch == self._attach_epoch:
                last = sbuf.flush()
                if last:
                    yield last

        await self._speak_sentences(_sentences(), cancel)
        if cancel.is_set() or turn_epoch != self._attach_epoch:
            return
        if is_reply:
            self._touch_activity()
            if self.snapshot.dialog is None and self.snapshot.state != "working":
                self._pending_agent_turn = False
                if self._sleep_after_reply and self._jarvis_mode == "engaged":
                    await self._maybe_drain_sleep()


def _check_headers(headers: Any, token: str | None) -> tuple[bool, int, str]:
    """Enforces loopback Host, rejects any browser Origin, and checks Bearer token if configured."""
    if headers.get("origin"):
        return False, 403, "cross-origin browser requests are not allowed"
    if not is_loopback_host_header(headers.get("host")):
        return False, 403, "non-loopback Host header rejected"
    if token:
        auth = headers.get("authorization") or ""
        if not auth.startswith("Bearer ") or not hmac.compare_digest(auth[7:], token):
            return False, 401, "missing or invalid voice service token"
    return True, 200, ""


def create_app(
    cfg: VoiceConfig | None = None,
    engines_factory: Callable[[VoiceConfig], VoiceEngines] | None = None,
) -> FastAPI:
    config = cfg or VoiceConfig.from_env()
    factory = engines_factory or load_engines
    state: dict[str, Any] = {"engines": None, "error": None}
    speak_test_sem = asyncio.Semaphore(1)
    speak_sem = asyncio.Semaphore(1)

    @asynccontextmanager
    async def lifespan(_app: FastAPI):
        try:
            state["engines"] = await asyncio.to_thread(factory, config)
        except Exception as exc:  # pragma: no cover
            log.exception("Failed to load voice engines: %s", exc)
            state["error"] = str(exc)
        yield

    app = FastAPI(
        title="mobimux-voice",
        docs_url=None,
        redoc_url=None,
        openapi_url=None,
        lifespan=lifespan,
    )

    @app.middleware("http")
    async def auth_gate(request: Request, call_next):
        # Enforce Host, Origin, and Bearer token before any FastAPI body parsing runs.
        ok, code, detail = _check_headers(request.headers, config.token)
        if not ok:
            return JSONResponse({"detail": detail}, status_code=code)
        return await call_next(request)

    @app.get("/health")
    async def health() -> dict[str, Any]:
        eng: VoiceEngines | None = state["engines"]
        ready = eng is not None and await asyncio.to_thread(eng.is_ready)
        return {
            "ok": ready,
            "ready": ready,
            "error": state["error"],
            "voices": eng.voices if eng else [],
            "default_voice": eng.default_voice if eng else config.engine.default_voice,
            "speaker_ready": eng.speaker_ready if eng else False,
            "speaker_model": eng.speaker_model if eng else "",
            "models": config.engine.models(),
            "engine": eng.status() if eng else {},
        }

    @app.post("/speak_test")
    async def speak_test(request: Request) -> dict[str, Any]:
        req: SpeakTestReq = await _read_bounded_json(request, SpeakTestReq)
        eng: VoiceEngines | None = state["engines"]
        if eng is None:
            raise HTTPException(status_code=503, detail=state["error"] or "voice models still loading")
        if speak_test_sem.locked():
            raise HTTPException(status_code=429, detail="another voice test is already running")
        voice = req.voice.strip().lower() or eng.default_voice
        if voice not in eng.voices:
            raise HTTPException(status_code=400, detail=f"unknown voice: {voice}")
        cancel = threading.Event()
        async with speak_test_sem:
            chunks: list[bytes] = []
            total_bytes = 0
            async for pcm in _iter_thread_gen(lambda: eng.stream_tts(req.text, voice, cancel), cancel):
                total_bytes += len(pcm)
                if total_bytes > MAX_SPEAK_TEST_PCM_BYTES:
                    cancel.set()
                    raise HTTPException(status_code=413, detail="voice preview exceeded maximum audio length")
                chunks.append(pcm)
        return {
            "sample_rate": eng.sample_rate_out,
            "pcm16": base64.b64encode(b"".join(chunks)).decode("ascii"),
        }

    async def voiced_audio(eng: VoiceEngines, pcm: bytes) -> tuple[bytes, int]:
        def extract() -> tuple[bytes, int]:
            return extract_voiced_pcm(eng.new_vad(), pcm)

        return await asyncio.to_thread(extract)

    @app.post("/speaker_embed")
    async def speaker_embed(request: Request) -> dict[str, Any]:
        req: SpeakerEmbedReq = await _read_bounded_json(
            request, SpeakerEmbedReq, limit=MAX_SPEAKER_HTTP_REQ_BYTES
        )
        eng: VoiceEngines | None = state["engines"]
        if eng is None:
            raise HTTPException(status_code=503, detail=state["error"] or "voice models still loading")
        if not eng.speaker_ready:
            raise HTTPException(status_code=503, detail="speaker verification model unavailable")
        pcm = _decode_speaker_pcm(req.pcm16)
        voiced_pcm, voiced_ms = await voiced_audio(eng, pcm)
        if voiced_ms < MIN_SPEAKER_AUDIO_MS:
            raise HTTPException(
                status_code=400, detail="Speak for at least 1 second so your voice can be learned."
            )
        embedding = await asyncio.to_thread(eng.extract_speaker_embedding, voiced_pcm)
        if embedding is None:
            raise HTTPException(status_code=503, detail="speaker embedding extraction unavailable")
        return {
            "model": eng.speaker_model,
            "dim": len(embedding),
            "duration_ms": voiced_ms,
            "embedding": embedding,
        }

    @app.post("/speaker_verify")
    async def speaker_verify(request: Request) -> dict[str, Any]:
        req: SpeakerVerifyReq = await _read_bounded_json(
            request, SpeakerVerifyReq, limit=MAX_SPEAKER_HTTP_REQ_BYTES
        )
        eng: VoiceEngines | None = state["engines"]
        if eng is None:
            raise HTTPException(status_code=503, detail=state["error"] or "voice models still loading")
        embeddings = _validated_speaker_embeddings(req.embeddings)
        if embeddings is None:
            raise HTTPException(
                status_code=422,
                detail="embeddings must contain 1 to 16 non-empty, finite vectors of equal length",
            )
        pcm = _decode_speaker_pcm(req.pcm16)
        voiced_pcm, voiced_ms = await voiced_audio(eng, pcm)
        verdict = await asyncio.to_thread(
            verify_utterance, eng, voiced_pcm, voiced_ms, embeddings, req.model, req.learned
        )
        if verdict is None:
            raise HTTPException(status_code=422, detail="at least one enrolled embedding is required")
        return {"model": eng.speaker_model, **verdict.to_wire()}

    @app.post("/speak")
    async def speak(request: Request) -> StreamingResponse:
        req: SpeakReq = await _read_bounded_json(request, SpeakReq)
        eng: VoiceEngines | None = state["engines"]
        if eng is None:
            raise HTTPException(status_code=503, detail=state["error"] or "voice models still loading")
        voice = req.voice.strip().lower() or eng.default_voice
        if voice not in eng.voices:
            raise HTTPException(status_code=400, detail=f"unknown voice: {voice}")
        pieces = _split_speak_chunks(req.text)
        if not pieces:
            raise HTTPException(status_code=400, detail="nothing to speak")
        try:
            await asyncio.wait_for(speak_sem.acquire(), timeout=2.0)
        except TimeoutError:
            raise HTTPException(status_code=429, detail="another read-aloud stream is already running")

        released = False

        def release_once() -> None:
            nonlocal released
            if not released:
                released = True
                speak_sem.release()

        async def _gen() -> AsyncIterator[bytes]:
            cancel = threading.Event()
            total_bytes = 0
            try:
                for piece in pieces:
                    if cancel.is_set():
                        break
                    async for pcm in _iter_thread_gen(
                        lambda p=piece: eng.stream_tts(p, voice, cancel),
                        cancel,
                    ):
                        if cancel.is_set():
                            break
                        total_bytes += len(pcm)
                        if total_bytes > MAX_SPEAK_STREAM_PCM_BYTES:
                            cancel.set()
                            return
                        yield pcm
            finally:
                cancel.set()
                release_once()

        try:
            return _GuardedStreamingResponse(
                _gen(),
                media_type="application/octet-stream",
                headers={"X-Sample-Rate": str(eng.sample_rate_out)},
                on_done=release_once,
            )
        except BaseException:
            release_once()
            raise

    @app.websocket("/session")
    async def session_ws(ws: WebSocket) -> None:
        ok, code, detail = _check_headers(ws.headers, config.token)
        if not ok:
            await ws.close(code=4401 if code == 401 else 4403, reason=detail)
            return
        await ws.accept()
        eng: VoiceEngines | None = state["engines"]
        if eng is None:
            await ws.send_text(json.dumps({"t": "error", "text": state["error"] or "voice models still loading"}))
            await ws.close(code=1013)
            return

        runtime: _SessionRuntime | None = None
        try:
            raw = await ws.receive_text()
            start = json.loads(raw)
            if start.get("t") != "start":
                await ws.send_text(json.dumps({"t": "error", "text": "expected start frame"}))
                await ws.close(code=1002)
                return
            pane = str(start.get("pane") or "")
            attached = bool(pane)
            initial_mode = "engaged" if start.get("initial_mode") == "engaged" else "standby"
            raw_sessions = start.get("sessions")
            available_sessions = _session_names(raw_sessions) if isinstance(raw_sessions, list) else []
            snap = AgentSnapshot(
                pane=pane,
                session_name=str(start.get("session_name") or ("agent" if attached else "")),
                attached=attached,
                state=str(start.get("state") or "idle"),
                can_prompt=bool(start.get("can_prompt", attached)),
                can_answer=bool(start.get("can_answer", attached)),
                can_interrupt=bool(start.get("can_interrupt", attached)),
                dialog=start.get("dialog") if isinstance(start.get("dialog"), dict) else None,
                last_reply=str(start.get("last_reply") or ""),
                available_sessions=available_sessions,
            )
            voice = str(start.get("voice") or eng.default_voice).strip().lower()
            raw_wake = start.get("wake_phrases")
            wake_phrases = (
                [str(p).strip() for p in raw_wake if str(p).strip()]
                if isinstance(raw_wake, list)
                else None
            )
            raw_sleep = start.get("sleep_phrases")
            sleep_phrases = (
                [str(p).strip() for p in raw_sleep if str(p).strip()]
                if isinstance(raw_sleep, list)
                else None
            )
            try:
                checkin_secs = max(0.0, float(start.get("checkin_secs", 45.0)))
            except (TypeError, ValueError):
                checkin_secs = 45.0
            try:
                chatter_cap_secs = max(1.0, float(start.get("chatter_cap_secs", 240.0)))
            except (TypeError, ValueError):
                chatter_cap_secs = 240.0
            runtime = _SessionRuntime(
                ws,
                eng,
                voice,
                snap,
                initial_mode=initial_mode,
                wake_phrases=wake_phrases,
                sleep_phrases=sleep_phrases,
                checkin_secs=checkin_secs,
                chatter_cap_secs=chatter_cap_secs,
                speaker_profile=(
                    start.get("speaker_profile") if isinstance(start.get("speaker_profile"), dict) else None
                ),
                speaker_required=start.get("speaker_required"),
                speaker_gate_threshold=start.get("speaker_gate_threshold", 60),
                clock=start.get("clock") is True,
            )
            log.info(
                "Jarvis session started: mode=%s attached=%s can_prompt=%s checkin_secs=%.0f chatter_cap_secs=%.0f",
                initial_mode,
                attached,
                snap.can_prompt,
                checkin_secs,
                chatter_cap_secs,
            )
            await runtime.send({"t": "ready"})
            await runtime._emit_state(runtime._phase)
            runtime._read_context_ahead(attaching=True)
            while True:
                msg = json.loads(await ws.receive_text())
                t = msg.get("t")
                if t == "audio":
                    runtime.enqueue_audio_b64(str(msg.get("pcm16") or ""), over=msg.get("over") is True)
                elif t == "event":
                    await runtime.handle_event(msg)
                elif t == "interrupt":
                    await runtime.handle_interrupt_cmd()
                elif t == "manual_wake":
                    await runtime.handle_manual_wake()
                elif t == "manual_standby":
                    await runtime.handle_manual_standby()
                elif t == "set_session":
                    await runtime.handle_set_session(msg)
                elif t == "set_sessions":
                    runtime.handle_set_sessions(msg)
                elif t == "set_board":
                    runtime.handle_set_board(msg)
                elif t == "set_config":
                    runtime.handle_set_config(msg)
                elif t == "action_result":
                    runtime.handle_action_result(msg)
                elif t == "stop":
                    break
        except WebSocketDisconnect:
            pass
        except Exception as exc:
            log.exception("voice websocket error: %s", exc)
            if runtime:
                try:
                    await runtime.send({"t": "error", "text": str(exc)})
                except Exception:
                    pass
        finally:
            if runtime:
                await runtime.close()

    return app


def _configure_logging(log_file: str | None) -> None:
    handlers: list[logging.Handler] = []
    if log_file:
        p = Path(log_file)
        p.parent.mkdir(parents=True, exist_ok=True)
        handlers.append(RotatingFileHandler(p, maxBytes=1_000_000, backupCount=2, encoding="utf-8"))
    else:
        handlers.append(logging.StreamHandler())
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
        handlers=handlers,
        force=True,
    )
    # httpx logs every request to the llama.cpp server at INFO.
    logging.getLogger("httpx").setLevel(logging.WARNING)
    logging.getLogger("httpcore").setLevel(logging.WARNING)


def main() -> None:
    import uvicorn

    cfg = VoiceConfig.from_env()
    _configure_logging(cfg.log_file)
    app = create_app(cfg)
    # access_log=False avoids idle disk writes on periodic /health polls.
    uvicorn.run(app, host=cfg.host, port=cfg.port, log_level="warning", access_log=False)


if __name__ == "__main__":
    main()
