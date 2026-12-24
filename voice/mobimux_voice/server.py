"""FastAPI loopback server for the optional mobimux local voice concierge."""

from __future__ import annotations

import asyncio
import base64
import hmac
import json
import logging
from logging.handlers import RotatingFileHandler
import re
import threading
import time
from collections.abc import AsyncIterator, Callable, Iterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

from fastapi import FastAPI, HTTPException, Request, WebSocket, WebSocketDisconnect
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel, Field, ValidationError

from .concierge import (
    _NON_SENTENCE_DOT_RE,
    ActionStreamParser,
    AgentSnapshot,
    ConciergeAction,
    SentenceBuffer,
    build_event_messages,
    build_user_messages,
    clean_for_speech,
    fast_path_command,
    fast_path_dialog_answer,
    format_dialog_event,
    is_question_utterance,
    is_same_checkbox_question,
    is_selection_attempt,
    validate_user_action,
)
from .config import VoiceConfig, is_loopback_host_header
from .engines import SttStream, VoiceEngines, load_engines

log = logging.getLogger("mobimux_voice")

MAX_PCM_B64_CHARS = 128 * 1024  # ~96 KB raw (~3 s @ 16 kHz) per frame safety cap
MAX_HTTP_REQ_BYTES = 32 * 1024  # 32 KiB raw JSON body limit before parsing (covers 8,000-char UTF-8)
MAX_SPEAK_TEST_PCM_BYTES = 1_200_000  # ~25 s @ 24 kHz int16, well under Rust's 2 MiB response cap
MAX_SPEAK_STREAM_PCM_BYTES = 24 * 1024 * 1024  # ~8.7 min @ 24 kHz int16 read-aloud cap
AUDIO_QUEUE_MAX = 16  # ~0.5-1.0 s of buffered mic chunks; drop oldest when overloaded
VAD_START_PROB = 0.55
VAD_END_PROB = 0.35
VAD_END_SILENCE_MS = 650
BARGE_IN_FRAMES = 3  # ~96 ms of speech while TTS is playing triggers barge-in
_SENTENCE_END_RE = re.compile(r"([.!?…]+)\s+")
_HAS_LETTER_RE = re.compile(r"[A-Za-z]")


class SpeakTestReq(BaseModel):
    voice: str = ""
    text: str = Field(default="This is your hands-free voice. Pull request forty two is ready.", max_length=240)


class SpeakReq(BaseModel):
    voice: str = Field(default="", max_length=64)
    text: str = Field(..., min_length=1, max_length=8000)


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
        fut = asyncio.run_coroutine_threadsafe(queue.put(item), loop)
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


class _SessionRuntime:
    """Per-WebSocket duplex voice concierge session."""

    def __init__(self, ws: WebSocket, engines: VoiceEngines, voice: str, snapshot: AgentSnapshot) -> None:
        self.ws = ws
        self.engines = engines
        self.voice = voice if voice in engines.voices else engines.default_voice
        self.snapshot = snapshot
        self._vad = engines.new_vad()
        self._stt: SttStream | None = None
        self._in_speech = False
        self._speech_frames = 0
        self._last_speech_at = 0.0
        self._partial_heard = ""
        self._last_spoken = ""
        self._speaking = False
        self._barged_speech = False
        self._cancel_gen = threading.Event()
        self._gen_task: asyncio.Task[None] | None = None
        self._send_lock = asyncio.Lock()
        self._audio_queue: asyncio.Queue[bytes] = asyncio.Queue(maxsize=AUDIO_QUEUE_MAX)
        self._audio_task = asyncio.create_task(self._audio_worker())
        self._closed = False

    async def send(self, payload: dict[str, Any]) -> None:
        if self._closed:
            return
        async with self._send_lock:
            if not self._closed:
                await self.ws.send_text(json.dumps(payload))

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
        self._cancel_gen.set()
        if self._gen_task and not self._gen_task.done():
            self._gen_task.cancel()
        self._audio_task.cancel()
        self._drain_audio_queue()
        self._discard_stt()

    async def cancel_speech(self, *, notify_client: bool = True, mark_barge: bool = False) -> None:
        was_active = self._speaking or (self._gen_task is not None and not self._gen_task.done())
        if mark_barge and was_active:
            self._barged_speech = True
        self._cancel_gen.set()
        if self._gen_task and not self._gen_task.done():
            self._gen_task.cancel()
            try:
                await self._gen_task
            except asyncio.CancelledError:
                pass
        self._gen_task = None
        self._speaking = False
        if notify_client and was_active:
            await self.send({"t": "interrupt_audio"})

    async def handle_interrupt_cmd(self) -> None:
        await self.cancel_speech(notify_client=True)
        self._in_speech = False
        self._speech_frames = 0
        self._barged_speech = False
        self._partial_heard = ""
        self._drain_audio_queue()
        self._discard_stt()
        await self.send({"t": "status", "phase": "listening"})

    async def handle_replay(self) -> None:
        if not self._last_spoken:
            return
        await self.cancel_speech(notify_client=True)
        self._start_generation(self._speak_plain_text(self._last_spoken))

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
            return

        if kind == "tool":
            # Quiet-worker etiquette: record tool activity silently without speaking.
            self.snapshot.note_tool(str(msg.get("name") or ""), str(msg.get("summary") or ""))
            return

        if kind == "dialog":
            prev_dialog = self.snapshot.dialog
            dialog = msg.get("dialog")
            self.snapshot.dialog = dialog if isinstance(dialog, dict) else None
            if not self.snapshot.dialog or self._in_speech:
                return
            # Toggling a checkbox updates the dialog signature on the same question; avoid
            # re-reading the entire question aloud after each individual toggle.
            if is_same_checkbox_question(prev_dialog, self.snapshot.dialog):
                return
            desc = format_dialog_event(self.snapshot.dialog)
            await self.cancel_speech(notify_client=True)
            self._start_generation(self._narrate_event(desc))
            return

        if kind == "reply":
            text = str(msg.get("text") or "").strip()
            if not text:
                return
            self.snapshot.last_reply = text
            self.snapshot.recent_tools.clear()
            if self._in_speech:
                return
            await self.cancel_speech(notify_client=True)
            self._start_generation(self._narrate_event(f"Agent finished replying:\n{text}", is_reply=True))

    def enqueue_audio_b64(self, pcm16_b64: str) -> None:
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
            self._audio_queue.put_nowait(pcm)
        except asyncio.QueueFull:
            pass

    async def _audio_worker(self) -> None:
        try:
            while not self._closed:
                pcm = await self._audio_queue.get()
                await self._process_audio_pcm(pcm)
        except asyncio.CancelledError:
            pass
        except Exception as exc:
            log.exception("voice audio worker failed: %s", exc)
            try:
                await self.send({"t": "error", "text": f"voice audio error: {exc}"})
                await self.ws.close(code=1011, reason="audio processing error")
            except Exception:
                pass

    async def _process_audio_pcm(self, pcm: bytes) -> None:
        probs = await asyncio.to_thread(self._vad.feed_pcm16, pcm)
        if not probs:
            return
        now = time.monotonic()
        max_prob = max(probs)

        if max_prob >= VAD_START_PROB:
            self._last_speech_at = now
            self._speech_frames += sum(1 for p in probs if p >= VAD_START_PROB)
            if (self._speaking or (self._gen_task and not self._gen_task.done())) and self._speech_frames >= BARGE_IN_FRAMES:
                await self.cancel_speech(notify_client=True, mark_barge=True)
            if not self._in_speech:
                self._in_speech = True
                self._partial_heard = ""
                self._discard_stt()
                self._stt = await asyncio.to_thread(self.engines.new_stt)
                await self.send({"t": "status", "phase": "hearing", "heard": ""})
        elif self._in_speech and max_prob >= VAD_END_PROB:
            self._last_speech_at = now

        if self._in_speech and self._stt is not None:
            partial = await asyncio.to_thread(self._stt.feed_pcm16, pcm)
            if partial and partial != self._partial_heard:
                self._partial_heard = partial
                await self.send({"t": "status", "phase": "hearing", "heard": partial})
            if (now - self._last_speech_at) * 1000.0 >= VAD_END_SILENCE_MS:
                await self._finish_utterance()

    async def _finish_utterance(self) -> None:
        self._in_speech = False
        self._speech_frames = 0
        was_speaking = self._speaking or self._barged_speech
        self._barged_speech = False
        final_text = self._partial_heard
        stt = self._stt
        self._stt = None
        if stt is not None:
            drained = await asyncio.to_thread(stt.close)
            if drained:
                final_text = drained
        final_text = final_text.strip()
        self._partial_heard = ""
        if not final_text:
            await self.send({"t": "status", "phase": "listening"})
            return
        await self.send({"t": "status", "phase": "thinking", "heard": final_text})

        fast = fast_path_command(
            final_text,
            was_speaking=was_speaking,
            agent_state=self.snapshot.state,
            has_dialog=self.snapshot.dialog is not None,
        )
        if fast is not None:
            action, reply = fast
            if action.op == "exit":
                if reply:
                    # Use a fresh cancellation event so barging in with "stop hands free" still
                    # speaks the farewell before closing.
                    self._cancel_gen = threading.Event()
                    await self._speak_plain_text(reply)
                await self.send({"t": "exit"})
                return
            if action.op != "none":
                await self.send(action.to_wire())
            if reply:
                self._start_generation(self._speak_plain_text(reply))
            else:
                await self.send({"t": "status", "phase": "listening"})
            return

        if self.snapshot.dialog and self.snapshot.can_answer:
            dialog_fast = fast_path_dialog_answer(final_text, self.snapshot.dialog)
            if dialog_fast is not None:
                action, reply = dialog_fast
                if action.op != "none":
                    await self.send(action.to_wire())
                self.snapshot.append_history("user", final_text)
                if reply:
                    self.snapshot.append_history("assistant", reply)
                    self._start_generation(self._speak_plain_text(reply))
                else:
                    await self.send({"t": "status", "phase": "listening"})
                return
            if is_selection_attempt(final_text):
                # Deterministically reject unmatched selection attempts ("pick purple", "option 9")
                # without invoking the LLM so it can never hallucinate a false confirmation even
                # when emitting ACTION: none.
                reply = "I couldn't match that to an option. Say the option number or name."
                self.snapshot.append_history("user", final_text)
                self.snapshot.append_history("assistant", reply)
                self._start_generation(self._speak_plain_text(reply))
                return

        self._start_generation(self._handle_user_turn(final_text))

    def _start_generation(self, coro) -> None:
        self._cancel_gen = threading.Event()
        self._gen_task = asyncio.create_task(self._run_guarded(coro))

    async def _run_guarded(self, coro) -> None:
        try:
            await coro
        except asyncio.CancelledError:
            pass
        except Exception as exc:
            log.exception("voice generation failed: %s", exc)
            await self.send({"t": "error", "text": f"voice error: {exc}"})
        finally:
            self._speaking = False

    async def _speak_sentences(self, sentences: AsyncIterator[str], cancel: threading.Event) -> str:
        spoken_parts: list[str] = []
        sent_any = False
        async for sentence in sentences:
            if cancel.is_set():
                break
            cleaned = clean_for_speech(sentence)
            if not cleaned:
                continue
            spoken_parts.append(cleaned)
            self._speaking = True
            self._last_spoken = " ".join(spoken_parts)
            await self.send({"t": "status", "phase": "speaking", "spoken": self._last_spoken})
            async for pcm in _iter_thread_gen(
                lambda c=cleaned: self.engines.stream_tts(c, self.voice, cancel),
                cancel,
            ):
                if cancel.is_set():
                    break
                sent_any = True
                await self.send(
                    {
                        "t": "audio",
                        "sample_rate": self.engines.sample_rate_out,
                        "pcm16": base64.b64encode(pcm).decode("ascii"),
                    }
                )
        self._speaking = False
        if sent_any and not cancel.is_set():
            await self.send({"t": "audio_end"})
        if not cancel.is_set():
            phase = "waiting" if self.snapshot.state == "working" else "listening"
            await self.send({"t": "status", "phase": phase})
        return " ".join(spoken_parts)

    async def _speak_plain_text(self, text: str) -> None:
        cancel = self._cancel_gen

        async def _one() -> AsyncIterator[str]:
            yield text

        await self._speak_sentences(_one(), cancel)

    async def _handle_user_turn(self, user_text: str) -> None:
        cancel = self._cancel_gen
        messages = build_user_messages(self.snapshot, user_text)
        parser = ActionStreamParser()
        sbuf = SentenceBuffer()
        emitted_action = False
        rejected_dialog_msg: str | None = None

        async def _emit_validated(raw_action: ConciergeAction) -> None:
            nonlocal emitted_action, rejected_dialog_msg
            if emitted_action:
                return
            emitted_action = True
            safe = validate_user_action(raw_action, user_text, self.snapshot)
            if safe.op != "none":
                await self.send(safe.to_wire())
            elif (
                self.snapshot.dialog
                and raw_action.op in ("answer_dialog", "dialog_next", "dialog_back", "dialog_cancel", "send_prompt")
                and not is_question_utterance(user_text)
            ):
                # Never speak an LLM confirmation ("Got it, picking option 2") after rejecting the
                # action; replace it with an explicit clarification prompt.
                rejected_dialog_msg = "I couldn't match that to an option. Say the option number or name."

        async def _sentences() -> AsyncIterator[str]:
            async for tok in _iter_thread_gen(
                lambda: self.engines.stream_llm(messages, cancel, max_tokens=160),
                cancel,
            ):
                if cancel.is_set():
                    break
                act, speech_piece = parser.feed(tok)
                if act is not None and not emitted_action:
                    await _emit_validated(act)
                    if rejected_dialog_msg is not None:
                        break
                if speech_piece:
                    for sent in sbuf.push(speech_piece):
                        yield sent
            if rejected_dialog_msg is not None and not cancel.is_set():
                yield rejected_dialog_msg
                return
            if not cancel.is_set():
                act, tail = parser.flush()
                if act is not None and not emitted_action:
                    await _emit_validated(act)
                    if rejected_dialog_msg is not None:
                        yield rejected_dialog_msg
                        return
                if tail:
                    for sent in sbuf.push(tail):
                        yield sent
                last = sbuf.flush()
                if last:
                    yield last

        spoken = await self._speak_sentences(_sentences(), cancel)
        if not cancel.is_set():
            self.snapshot.append_history("user", user_text)
            if spoken:
                self.snapshot.append_history("assistant", spoken)

    async def _narrate_event(self, event_desc: str, *, is_reply: bool = False) -> None:
        cancel = self._cancel_gen
        messages = build_event_messages(self.snapshot, event_desc, is_reply=is_reply)
        sbuf = SentenceBuffer()

        async def _sentences() -> AsyncIterator[str]:
            async for tok in _iter_thread_gen(
                lambda: self.engines.stream_llm(messages, cancel, max_tokens=140),
                cancel,
            ):
                if cancel.is_set():
                    break
                for sent in sbuf.push(tok):
                    yield sent
            if not cancel.is_set():
                last = sbuf.flush()
                if last:
                    yield last

        spoken = await self._speak_sentences(_sentences(), cancel)
        if not cancel.is_set() and spoken:
            self.snapshot.append_history("assistant", spoken)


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
            "sample_rate_in": eng.sample_rate_in if eng else 16000,
            "sample_rate_out": eng.sample_rate_out if eng else 24000,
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
            "voice": voice,
            "sample_rate": eng.sample_rate_out,
            "pcm16": base64.b64encode(b"".join(chunks)).decode("ascii"),
        }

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
                headers={
                    "X-Sample-Rate": str(eng.sample_rate_out),
                    "X-Voice": voice,
                },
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
            snap = AgentSnapshot(
                pane=str(start.get("pane") or ""),
                session_name=str(start.get("session_name") or "agent"),
                state=str(start.get("state") or "idle"),
                can_prompt=bool(start.get("can_prompt", True)),
                can_answer=bool(start.get("can_answer", True)),
                can_interrupt=bool(start.get("can_interrupt", True)),
                dialog=start.get("dialog") if isinstance(start.get("dialog"), dict) else None,
                last_reply=str(start.get("last_reply") or ""),
            )
            voice = str(start.get("voice") or eng.default_voice).strip().lower()
            runtime = _SessionRuntime(ws, eng, voice, snap)
            await runtime.send(
                {
                    "t": "ready",
                    "voice": runtime.voice,
                    "sample_rate_in": eng.sample_rate_in,
                    "sample_rate_out": eng.sample_rate_out,
                }
            )
            while True:
                msg = json.loads(await ws.receive_text())
                t = msg.get("t")
                if t == "audio":
                    runtime.enqueue_audio_b64(str(msg.get("pcm16") or ""))
                elif t == "event":
                    await runtime.handle_event(msg)
                elif t == "interrupt":
                    await runtime.handle_interrupt_cmd()
                elif t == "replay":
                    await runtime.handle_replay()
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
