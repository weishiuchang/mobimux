"""Linux engines for the voice concierge daemon: ONNX Runtime on the CPU and an NVIDIA GPU, and
the official llama.cpp CUDA server for the concierge LLM.

- VAD (CPU): Silero VAD v5 ONNX (<1 ms per 32 ms frame, 0 VRAM).
- STT (CPU): Sherpa-ONNX streaming NeMo FastConformer 80 ms INT8 (~45 ms drain, 0 VRAM).
- LLM (GPU): Official ghcr.io/ggml-org/llama.cpp:server-cuda serving Qwen3-4B-Instruct-2507 Q4_K_M.
- TTS (GPU): Kokoro-82M ONNX on ONNX Runtime CUDA (bounded arena, ~265 ms per sentence), split
  into runs that fit the arena, with the same model on the CPU for any run the GPU cannot finish.
- Speaker verification (CPU, optional): WeSpeaker ResNet34 embeddings through sherpa-onnx.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import importlib.util
import json
import logging
from pathlib import Path
import re
import socket
import threading
import time
from typing import Any, Callable, Iterator

import httpx
from kokoro_onnx.chunker import split_phonemes
import numpy as np
import onnxruntime as ort

from .config import DEFAULT_SAMPLE_RATE_IN, DEFAULT_SAMPLE_RATE_OUT, CudaConfig
from .engines import SttStream, VadStream, strip_think_stream

log = logging.getLogger(__name__)

# Curated English voices (female-first, matching Kokoro v1.0 voice packs).
_KOKORO_VOICE_ORDER = (
    "af_heart",
    "af_bella",
    "af_sarah",
    "af_nicole",
    "af_sky",
    "bf_emma",
    "bf_isabella",
    "am_michael",
    "am_fenrir",
    "bm_george",
)

# 200 ms PCM16 frame size at 24 kHz (4,800 samples * 2 bytes) for smooth playback + fast barge-in.
_TTS_CHUNK_SAMPLES = 4800

# Long, slow prose for the startup check that the longest allowed run fits the GPU arena.
_TTS_CHECK_TEXT = (
    "The agent finished refactoring the server, and all forty two tests pass, so the next step "
    "is to decide whether to commit the change now or keep going with the remaining work, which "
    "still needs a careful review before it ships, and then we can look at the documentation, "
    "because several of the examples are out of date and the setup guide skips a step that new "
    "users always ask about."
)

# Tokens kept free in llama.cpp's context beyond the reply's max_tokens.
_LLM_CONTEXT_MARGIN = 16
# The shortest reply worth asking for when a prompt leaves less room than the reply's max_tokens.
_LLM_MIN_REPLY_TOKENS = 32

# The tagged sections of a concierge prompt that may be shortened to fit llama.cpp's context, most
# expendable first. Only their insides are shortened, so the tags themselves always survive.
_ELIDABLE_SECTIONS = ("untrusted_agent_context", "user_speech")
# Marks where text was left out; a section is not shortened below this many characters.
_ELISION = "\n…\n"
_MIN_SECTION_CHARS = 200


def _section_body(content: str, tag: str) -> re.Match[str] | None:
    """Finds the inside of the first `<tag>` section of `content`, between its tag lines."""
    return re.search(rf"(?<=<{tag}>\n).*?(?=\n</{tag}>)", content, re.DOTALL)


def _elide_middle(text: str, keep: int) -> str:
    """Returns `keep` characters of `text`: two thirds from its start and one third from its end,
    joined by `_ELISION`."""
    room = max(0, keep - len(_ELISION))
    head = room * 2 // 3
    return text[:head] + _ELISION + text[len(text) - (room - head) :]


class _SileroVadStream:
    """Silero VAD v5 ONNX streaming detector on CPU (512-sample / 32 ms hop @ 16 kHz)."""

    FRAME_SAMPLES = 512
    CONTEXT_SAMPLES = 64

    def __init__(self, session: ort.InferenceSession) -> None:
        self._sess = session
        self._state = np.zeros((2, 1, 128), dtype=np.float32)
        self._context = np.zeros(self.CONTEXT_SAMPLES, dtype=np.float32)
        self._sr = np.array(DEFAULT_SAMPLE_RATE_IN, dtype=np.int64)
        self._buf = np.zeros(0, dtype=np.float32)

    def feed_pcm16(self, pcm16: bytes) -> list[float]:
        usable = len(pcm16) & ~1
        if usable == 0:
            return []
        samples = np.frombuffer(pcm16[:usable], dtype=np.int16).astype(np.float32) / 32768.0
        if self._buf.size:
            samples = np.concatenate([self._buf, samples])
        probs: list[float] = []
        offset = 0
        n = samples.size
        while offset + self.FRAME_SAMPLES <= n:
            frame = samples[offset : offset + self.FRAME_SAMPLES]
            offset += self.FRAME_SAMPLES
            inp = np.concatenate([self._context, frame])[None, :]
            self._context = frame[-self.CONTEXT_SAMPLES :]
            out, self._state = self._sess.run(
                None, {"input": inp, "state": self._state, "sr": self._sr}
            )
            probs.append(float(out.reshape(-1)[0]))
        self._buf = samples[offset:] if offset < n else np.zeros(0, dtype=np.float32)
        return probs


class _SherpaSttStream:
    """Streaming CPU transducer STT using Sherpa-ONNX (decodes live while user speaks)."""

    TAIL_PAD_SAMPLES = 4800  # 0.3 s of silence on close to flush trailing phoneme frames

    def __init__(self, recognizer: Any) -> None:
        self._recognizer = recognizer
        self._stream = recognizer.create_stream()
        self._text = ""
        self._lock = threading.Lock()

    def feed_pcm16(self, pcm16: bytes) -> str:
        usable = len(pcm16) & ~1
        with self._lock:
            stream = self._stream
            if stream is None or usable == 0:
                return self._text
            samples = np.frombuffer(pcm16[:usable], dtype=np.int16).astype(np.float32) / 32768.0
            stream.accept_waveform(DEFAULT_SAMPLE_RATE_IN, samples)
            return self._decode(stream)

    def close(self) -> str:
        with self._lock:
            stream, self._stream = self._stream, None
            if stream is None:
                return self._text
            stream.accept_waveform(
                DEFAULT_SAMPLE_RATE_IN,
                np.zeros(self.TAIL_PAD_SAMPLES, dtype=np.float32),
            )
            stream.input_finished()
            return self._decode(stream)

    def discard(self) -> None:
        # Called from the event loop while a thread may still be decoding, so it does not wait.
        self._stream = None

    def _decode(self, stream: Any) -> str:
        """Decodes what `stream` holds. Takes the stream as an argument because `discard` may clear
        `self._stream` meanwhile, and sherpa-onnx crashes the process when it is given None."""
        while self._recognizer.is_ready(stream):
            self._recognizer.decode_stream(stream)
        txt = self._recognizer.get_result(stream).strip()
        if txt:
            self._text = txt
        return self._text


def _float_audio_to_pcm16(audio: Any) -> bytes:
    arr = np.asarray(audio, dtype=np.float32).reshape(-1)
    if arr.size == 0:
        return b""
    # Kokoro FP32 averages ~0.058 RMS (-24 dBFS); apply +7 dB speech gain with a C1-smooth
    # soft limiter above 0.72 so mobile playback matches native loudness without clipping.
    boosted = arr * 2.2
    mag = np.abs(boosted)
    over = mag > 0.72
    if np.any(over):
        excess = mag[over] - 0.72
        boosted = boosted.copy()
        boosted[over] = np.sign(boosted[over]) * (0.72 + 0.26 * np.tanh(excess / 0.26))
    clipped = np.clip(boosted, -1.0, 1.0)
    return (clipped * 32767.0).astype("<i2").tobytes()


def _find_onnx(directory: Path, prefix: str) -> Path:
    """Finds int8 or fp32 ONNX component inside a Sherpa-ONNX model directory."""
    for pattern in (f"{prefix}*.int8.onnx", f"{prefix}*.onnx"):
        matches = sorted(directory.glob(pattern))
        if matches:
            return matches[0]
    raise FileNotFoundError(f"missing {prefix}*.onnx in {directory}")


def _resolve_model_path(models_root: Path, subdir: str, name: str) -> Path:
    p = Path(name)
    if p.is_absolute():
        return p
    return models_root / subdir / name


def _reply_text(lines: Iterator[str], cancel: threading.Event) -> Iterator[str]:
    """Yields the text of a streamed llama.cpp chat completion from its server-sent event lines,
    leaving out any `<think>` section, until the stream ends or `cancel` is set."""

    def _deltas() -> Iterator[str]:
        for line in lines:
            if cancel.is_set():
                return
            if not line or not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                break
            try:
                chunk = json.loads(data)
            except json.JSONDecodeError:
                continue
            choices = chunk.get("choices") or []
            if not choices:
                continue
            delta = choices[0].get("delta") or {}
            piece = str(delta.get("content") or "")
            if piece:
                yield piece

    yield from strip_think_stream(_deltas(), cancel)


def _llm_client(cfg: CudaConfig) -> httpx.Client:
    """Creates the client for the llama.cpp server, sending its API key when one is set."""
    return httpx.Client(
        base_url=cfg.llm_url,
        headers={"Authorization": f"Bearer {cfg.llm_key}"} if cfg.llm_key else None,
        timeout=httpx.Timeout(connect=5.0, read=60.0, write=10.0, pool=5.0),
    )


def _wait_for_llm(http: httpx.Client, url: str) -> str:
    """Waits, however long it takes, until the llama.cpp server answers its health check, and
    returns the file name of the model it serves.

    The daemon is of no use without the server, and on a first start the server can spend a minute
    compiling GPU kernels, so there is no deadline; the wait is logged every 30 seconds.
    """
    started = time.monotonic()
    next_log = started + 30.0
    while True:
        try:
            r = http.get("/health", timeout=2.0)
            if r.status_code == 200:
                break
            last_err = f"HTTP {r.status_code}"
        except httpx.HTTPError as exc:
            last_err = str(exc)
        if time.monotonic() >= next_log:
            log.warning(
                "Still waiting for the llama.cpp server at %s after %.0fs: %s",
                url,
                time.monotonic() - started,
                last_err,
            )
            next_log += 30.0
        time.sleep(0.5)
    try:
        props = http.get("/props", timeout=5.0)
        props.raise_for_status()
        return Path(str(props.json()["model_path"])).name
    except (httpx.HTTPError, KeyError, ValueError) as exc:
        log.warning("llama.cpp did not say which model it serves: %s", exc)
        return ""


def _load_vad(path: Path) -> ort.InferenceSession:
    opts = ort.SessionOptions()
    opts.intra_op_num_threads = 1
    opts.inter_op_num_threads = 1
    opts.log_severity_level = 3
    return ort.InferenceSession(str(path), sess_options=opts, providers=["CPUExecutionProvider"])


def _load_stt(folder: Path, threads: int) -> Any:
    import sherpa_onnx

    return sherpa_onnx.OnlineRecognizer.from_transducer(
        tokens=str(folder / "tokens.txt"),
        encoder=str(_find_onnx(folder, "encoder")),
        decoder=str(_find_onnx(folder, "decoder")),
        joiner=str(_find_onnx(folder, "joiner")),
        num_threads=threads,
        sample_rate=DEFAULT_SAMPLE_RATE_IN,
        feature_dim=80,
        decoding_method="greedy_search",
        model_type="nemo_transducer",
        provider="cpu",
    )


class _Rehearer:
    """The accurate CPU model that hears a whole utterance at once, one at a time: about 0.2 s for a
    sentence on four threads of a Ryzen 7 3700X."""

    def __init__(self, folder: Path, threads: int) -> None:
        import sherpa_onnx

        self._recognizer = sherpa_onnx.OfflineRecognizer.from_transducer(
            tokens=str(folder / "tokens.txt"),
            encoder=str(_find_onnx(folder, "encoder")),
            decoder=str(_find_onnx(folder, "decoder")),
            joiner=str(_find_onnx(folder, "joiner")),
            num_threads=threads,
            model_type="nemo_transducer",
            provider="cpu",
        )
        self._lock = threading.Lock()

    def __call__(self, pcm16: bytes) -> str:
        samples = np.frombuffer(pcm16[: len(pcm16) & ~1], dtype="<i2").astype(np.float32) / 32768.0
        if samples.size == 0:
            return ""
        with self._lock:
            stream = self._recognizer.create_stream()
            stream.accept_waveform(DEFAULT_SAMPLE_RATE_IN, samples)
            self._recognizer.decode_stream(stream)
            return stream.result.text.strip()


class HearingEngines:
    """Only what hears, for playing a saved clip back: every request is answered the same way."""

    voices = ["none"]
    default_voice = "none"
    sample_rate_out = 24_000
    reuses_prompts = False
    speaker_ready = False
    speaker_model = ""

    def __init__(self, cfg: CudaConfig) -> None:
        root = Path(cfg.models_dir)
        self._vad = _load_vad(_resolve_model_path(root, "vad", cfg.vad_model))
        self._stt = _load_stt(_resolve_model_path(root, "stt", cfg.stt_model), cfg.stt_threads)
        self.rehear = _Rehearer(_resolve_model_path(root, "stt", cfg.stt_final_model), cfg.stt_threads)

    def new_vad(self) -> VadStream:
        return _SileroVadStream(self._vad)

    def new_stt(self) -> SttStream:
        return _SherpaSttStream(self._stt)

    def warm_speaker(self) -> None:
        pass

    def stream_llm(self, *_args: Any, **_kwargs: Any) -> Iterator[str]:
        yield "ACTION: send_prompt\nSAY: Asking."

    def stream_tts(self, *_args: Any, **_kwargs: Any) -> Iterator[bytes]:
        yield from ()


class CudaVoiceEngines:
    """Loads and keeps warm the four Linux engines: VAD and STT on the CPU, Kokoro TTS on the GPU
    with a CPU copy for fallback, and a client for the llama.cpp server that runs the LLM.

    Create them with `load`, which loads the models named in a `CudaConfig`.
    """

    reuses_prompts = True

    def __init__(
        self,
        cfg: CudaConfig,
        *,
        vad_session: Any,
        stt_recognizer: Any,
        rehearer: Callable[[bytes], str],
        tts_cpu: Any,
        tts_gpu: Any | None,
        http: httpx.Client,
        llm_stream_client: Callable[[], httpx.Client],
        llm_model: str,
        speaker_extractor: Any | None = None,
    ) -> None:
        """Creates the engines from loaded models.

        Args:
            cfg: The Linux engine settings.
            vad_session: The Silero VAD ONNX Runtime session.
            stt_recognizer: The sherpa-onnx streaming recognizer.
            rehearer: Hears a finished utterance again, more accurately.
            tts_cpu: Kokoro on the CPU, which also turns text into phonemes and speaks any run the
                GPU cannot finish.
            tts_gpu: Kokoro on the GPU, or None to speak on the CPU only.
            http: A client whose base URL is the llama.cpp server, for short requests.
            llm_stream_client: Creates a client like `http` for one streamed reply, on its own
                connection, so that cancelling the reply can hang up that connection.
            llm_model: The file name of the model the llama.cpp server serves, as it reports it.
        """
        self.cfg = cfg
        self.sample_rate_in = DEFAULT_SAMPLE_RATE_IN
        self.sample_rate_out = DEFAULT_SAMPLE_RATE_OUT
        # Runs the GPU failed and the CPU spoke instead, since startup.
        self.tts_gpu_failures = 0
        self._tts_lock = threading.Lock()
        self._vad_sess = vad_session
        self._stt_rec = stt_recognizer
        self.rehear = rehearer
        self._tts_cpu = tts_cpu
        self._tts_gpu = tts_gpu
        self._http = http
        self._llm_stream_client = llm_stream_client
        self.llm_model = llm_model
        self._speaker_extractor = speaker_extractor
        self._speaker_path = _resolve_model_path(Path(cfg.models_dir), "speaker", cfg.speaker_model)
        self._speaker_lock = threading.Lock()
        self._speaker_load_failed = False
        self.speaker_ready = speaker_extractor is not None or (
            bool(cfg.speaker_model)
            and importlib.util.find_spec("sherpa_onnx") is not None
            and self._speaker_path.is_file()
        )
        self.speaker_model = cfg.speaker_model if self.speaker_ready else ""
        # phonemizer keeps one espeak backend per thread, costing ~13 ms to set up, so text is
        # phonemized on one thread for the daemon's life.
        self._phonemizer = ThreadPoolExecutor(max_workers=1, thread_name_prefix="phonemize")
        available = {str(v).lower() for v in tts_cpu.get_voices()}
        ordered = [v for v in _KOKORO_VOICE_ORDER if v in available]
        self.voices = ordered or sorted(available)
        self.default_voice = cfg.default_voice if cfg.default_voice in self.voices else self.voices[0]

    @classmethod
    def load(cls, cfg: CudaConfig) -> "CudaVoiceEngines":
        """Loads the models named in `cfg`, waits for the llama.cpp server, checks that the
        longest allowed speech run fits the GPU, warms every engine, and returns them."""
        t0 = time.monotonic()
        root = Path(cfg.models_dir)
        http = _llm_client(cfg)

        # Preload the pip-installed CUDA 13 and cuDNN 9 libraries for onnxruntime-gpu.
        ort.preload_dlls()
        # Session options do not reach ONNX Runtime's default logger, which would otherwise log a
        # warning for every convolution of every speech run, and phonemizer logs every sentence.
        ort.set_default_logger_severity(3)
        logging.getLogger("phonemizer").setLevel(logging.ERROR)

        # 1. Silero VAD v5 on CPU (<1 ms/frame, 0 VRAM)
        vad_path = _resolve_model_path(root, "vad", cfg.vad_model)
        log.info("Loading VAD model %s (CPU)", vad_path)
        vad_session = _load_vad(vad_path)

        # 2. Sherpa-ONNX streaming FastConformer transducer on CPU (0 VRAM)
        stt_dir = _resolve_model_path(root, "stt", cfg.stt_model)
        log.info("Loading streaming STT model %s (CPU, threads=%d)", stt_dir, cfg.stt_threads)
        stt_recognizer = _load_stt(stt_dir, cfg.stt_threads)
        final_dir = _resolve_model_path(root, "stt", cfg.stt_final_model)
        log.info("Loading accurate STT model %s (CPU, threads=%d)", final_dir, cfg.stt_threads)
        rehearer = _Rehearer(final_dir, cfg.stt_threads)

        # 3. Wait for the llama.cpp CUDA server container to finish loading the LLM on the GPU.
        log.info("Waiting for llama.cpp CUDA server at %s", cfg.llm_url)
        llm_model = _wait_for_llm(http, cfg.llm_url)

        # 4. Kokoro-82M ONNX on the GPU via ONNX Runtime CUDA (bounded arena), and the same model
        # on the CPU for runs the GPU cannot finish (on a GTX 1650 with 8 Ryzen 7 3700X threads,
        # about 2.2x slower than the GPU and still ~5x real time).
        tts_path = _resolve_model_path(root, "tts", cfg.tts_model)
        voices_path = tts_path.parent / "voices-v1.0.bin"
        log.info(
            "Loading TTS model %s (CUDA, arena cap=%d MiB, runs of <=%d phonemes; CPU fallback, %d threads)",
            tts_path,
            cfg.tts_gpu_mem_mb,
            cfg.tts_max_phonemes,
            cfg.tts_cpu_threads,
        )
        from kokoro_onnx import Kokoro

        cpu_opts = ort.SessionOptions()
        cpu_opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        cpu_opts.log_severity_level = 3
        cpu_opts.intra_op_num_threads = cfg.tts_cpu_threads
        cpu_sess = ort.InferenceSession(
            str(tts_path), sess_options=cpu_opts, providers=["CPUExecutionProvider"]
        )
        tts_cpu = Kokoro.from_session(cpu_sess, str(voices_path))
        tts_gpu = None
        if "CUDAExecutionProvider" in ort.get_available_providers():
            gpu_opts = ort.SessionOptions()
            gpu_opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
            gpu_opts.log_severity_level = 3
            cuda_opts = {
                "device_id": 0,
                "arena_extend_strategy": "kSameAsRequested",
                # Measured 13-16% faster than "HEURISTIC" here, with the same arena needs.
                "cudnn_conv_algo_search": "DEFAULT",
                "do_copy_in_default_stream": True,
                "gpu_mem_limit": cfg.tts_gpu_mem_mb * 1024 * 1024,
            }
            gpu_sess = ort.InferenceSession(
                str(tts_path),
                sess_options=gpu_opts,
                providers=[("CUDAExecutionProvider", cuda_opts), "CPUExecutionProvider"],
            )
            if gpu_sess.get_providers()[0] == "CUDAExecutionProvider":
                tts_gpu = Kokoro.from_session(gpu_sess, str(voices_path))

        engines = cls(
            cfg,
            vad_session=vad_session,
            stt_recognizer=stt_recognizer,
            rehearer=rehearer,
            tts_cpu=tts_cpu,
            tts_gpu=tts_gpu,
            http=http,
            llm_stream_client=lambda: _llm_client(cfg),
            llm_model=llm_model,
        )
        engines._warm_up()
        log.info(
            "All voice engines warm in %.1fs (default_voice=%s, voices=%s, out_rate=%d, tts_device=%s, llm=%s)",
            time.monotonic() - t0,
            engines.default_voice,
            ",".join(engines.voices),
            engines.sample_rate_out,
            engines.tts_device,
            llm_model or cfg.llm_url,
        )
        return engines

    def _warm_up(self) -> None:
        """Runs both Kokoro sessions, the phonemizer for both accents, and llama.cpp's prompt cache,
        so the first request answers as fast as later ones."""
        for lang in ("en-us", "en-gb"):
            self._phonemize("Ready.", lang)
        self.rehear(bytes(2 * self.sample_rate_in))
        with self._tts_lock:
            _samples, sr = self._tts_cpu.create(
                "Ready.", voice=self.default_voice, speed=1.0, lang="en-us"
            )
            self.sample_rate_out = int(sr)
            if self._tts_gpu is not None:
                self._check_gpu_tts()
        from .clock import CLOCK_SYSTEM_PROMPT
        from .concierge import EVENT_SYSTEM_PROMPT, USER_SYSTEM_PROMPT

        for system_prompt in (EVENT_SYSTEM_PROMPT, CLOCK_SYSTEM_PROMPT, USER_SYSTEM_PROMPT):
            try:
                self._http.post(
                    "/v1/chat/completions",
                    json={
                        "messages": [
                            {"role": "system", "content": system_prompt},
                            {"role": "user", "content": "Ready."},
                        ],
                        "max_tokens": 1,
                        "temperature": 0.0,
                        "chat_template_kwargs": {"enable_thinking": False},
                        "stream": False,
                    },
                    timeout=30.0,
                )
            except httpx.HTTPError as exc:
                log.warning("LLM warmup skipped: %s", exc)

    @property
    def tts_device(self) -> str:
        """Gets where speech is synthesized: "cuda", or "cpu" when the GPU is unavailable."""
        return "cuda" if self._tts_gpu is not None else "cpu"

    def _check_gpu_tts(self) -> None:
        """Synthesizes the longest allowed run twice on the GPU, and moves all speech to the CPU if
        that fails, so a cap too small for the run limit shows at startup rather than mid-reply.

        Call with `_tts_lock` held.
        """
        phonemes = self._phonemize(_TTS_CHECK_TEXT, "en-us")
        limit = self.cfg.tts_max_phonemes
        word_end = phonemes.rfind(" ", 0, limit + 1)
        longest = phonemes[: word_end if word_end > 0 else limit]
        try:
            for _ in range(2):
                self._tts_gpu.create(longest, voice=self.default_voice, speed=1.0, is_phonemes=True)
        except Exception as exc:
            log.error(
                "Kokoro cannot synthesize a %d-phoneme run on the GPU within %d MiB; speaking on the CPU: %s",
                len(longest),
                self.cfg.tts_gpu_mem_mb,
                exc,
            )
            self._tts_gpu = None

    def _phonemize(self, text: str, lang: str) -> str:
        """Turns text into Kokoro's phonemes on the phonemizer thread and returns them, with
        whitespace collapsed."""
        phonemes = self._phonemizer.submit(self._tts_cpu.tokenizer.phonemize, text, lang).result()
        return " ".join(phonemes.split())

    def _synthesize_run(self, phonemes: str, voice: str) -> np.ndarray:
        """Synthesizes one run on the GPU, or on the CPU if the GPU is unavailable or fails, and
        returns its float32 samples.

        GPU runs take turns, since the arena is sized for one run at a time; CPU runs do not
        wait for them.
        """
        gpu = self._tts_gpu
        if gpu is not None:
            with self._tts_lock:
                try:
                    samples, _sr = gpu.create(phonemes, voice=voice, speed=1.0, is_phonemes=True)
                    return np.asarray(samples, dtype=np.float32).reshape(-1)
                except Exception as exc:
                    self.tts_gpu_failures += 1
                    log.warning(
                        "Kokoro failed a %d-phoneme run on the GPU (failure %d since start); "
                        "speaking it on the CPU: %s",
                        len(phonemes),
                        self.tts_gpu_failures,
                        exc,
                    )
        samples, _sr = self._tts_cpu.create(phonemes, voice=voice, speed=1.0, is_phonemes=True)
        return np.asarray(samples, dtype=np.float32).reshape(-1)

    def _count_prompt_tokens(self, messages: list[dict[str, str]]) -> int:
        """Renders the messages with the served model's chat template and returns their token
        count, as llama.cpp itself counts them."""
        prompt = self._http.post("/apply-template", json={"messages": messages}, timeout=5.0)
        prompt.raise_for_status()
        tokens = self._http.post(
            "/tokenize", json={"content": prompt.json()["prompt"]}, timeout=5.0
        )
        tokens.raise_for_status()
        return len(tokens.json()["tokens"])

    def _fit_context(
        self, messages: list[dict[str, str]], max_tokens: int
    ) -> tuple[list[dict[str, str]], int]:
        """Drops the oldest history, moving a dropped turn's agent context to the newest message,
        then shortens that context and its user speech (or, if it has neither, the whole message),
        until the prompt leaves `max_tokens` free in llama.cpp's context, and returns the fitted
        messages with the reply's token limit.

        llama.cpp refuses a prompt longer than its context with HTTP 400, which would leave the
        concierge silent. A section is shortened by leaving out its middle, keeping its tags, so
        untrusted agent text stays enclosed and apart from the user's words. The context size is
        read from the server on every call, so a changed `--ctx-size` applies without a restart.
        If the server cannot be asked, the messages are returned unchanged.

        Args:
            messages: The chat messages, system prompt first and newest message last.
            max_tokens: The reply's token limit.

        Returns:
            The messages that fit, or the given messages if they already fit, and `max_tokens`. If
            shortening every section is not enough, the shortest prompt it could make, with the
            reply limited to the room left.
        """
        try:
            props = self._http.get("/props", timeout=5.0)
            props.raise_for_status()
            n_ctx = int(props.json()["default_generation_settings"]["n_ctx"])
            budget = n_ctx - max_tokens - _LLM_CONTEXT_MARGIN
            fitted = list(messages)
            n_tokens = self._count_prompt_tokens(fitted)
            if n_tokens <= budget:
                return fitted, max_tokens
            original = n_tokens
            while n_tokens > budget and len(fitted) > 2:
                dropped = fitted.pop(1)
                ctx = re.search(
                    r"<untrusted_agent_context>.*?</untrusted_agent_context>",
                    dropped.get("content", ""),
                    re.DOTALL,
                )
                if ctx and "<untrusted_agent_context>" not in fitted[-1]["content"]:
                    fitted[-1] = {
                        **fitted[-1],
                        "content": f"{ctx.group()}\n\n{fitted[-1]['content']}",
                    }
                n_tokens = self._count_prompt_tokens(fitted)
            # A newest message without section tags has none to keep, so all of it may shrink.
            tags = [t for t in _ELIDABLE_SECTIONS if _section_body(fitted[-1]["content"], t)]
            for tag in tags or [None]:
                while n_tokens > budget:
                    content = fitted[-1]["content"]
                    body = _section_body(content, tag) if tag else re.fullmatch(".*", content, re.DOTALL)
                    if body is None or len(body.group()) <= _MIN_SECTION_CHARS:
                        break
                    chars_per_token = sum(len(m["content"]) for m in fitted) / max(1, n_tokens)
                    excess_chars = int((n_tokens - budget) * chars_per_token * 1.2) + len(_ELISION)
                    keep = max(_MIN_SECTION_CHARS, len(body.group()) - excess_chars)
                    content = (
                        content[: body.start()]
                        + _elide_middle(body.group(), keep)
                        + content[body.end() :]
                    )
                    fitted[-1] = {**fitted[-1], "content": content}
                    n_tokens = self._count_prompt_tokens(fitted)
            log.warning(
                "Concierge prompt of %d tokens trimmed to %d for llama.cpp's %d-token context "
                "(%d of %d messages kept)",
                original,
                n_tokens,
                n_ctx,
                len(fitted),
                len(messages),
            )
            if n_tokens <= budget:
                return fitted, max_tokens
            room = n_ctx - n_tokens - _LLM_CONTEXT_MARGIN
            if room >= _LLM_MIN_REPLY_TOKENS:
                log.warning("Concierge reply limited to %d tokens to fit llama.cpp's context", room)
                return fitted, room
            log.error(
                "Concierge prompt of %d tokens leaves no room for a reply in llama.cpp's %d-token "
                "context; raise its --ctx-size",
                n_tokens,
                n_ctx,
            )
            return fitted, max_tokens
        except (httpx.HTTPError, KeyError, ValueError) as exc:
            log.warning("Could not check the concierge prompt against llama.cpp's context: %s", exc)
            return messages, max_tokens

    def is_ready(self) -> bool:
        """Checks whether the llama.cpp server answers its health check."""
        try:
            return self._http.get("/health", timeout=1.0).status_code == 200
        except httpx.HTTPError:
            return False

    def status(self) -> dict[str, Any]:
        """Gets engine details for `/health`: the model llama.cpp serves, where speech is
        synthesized, how often the GPU has failed a run since start, and the run and arena
        limits."""
        return {
            "backend": "cuda",
            "llm_model": self.llm_model,
            "tts_device": self.tts_device,
            "tts_gpu_failures": self.tts_gpu_failures,
            "tts_max_phonemes": self.cfg.tts_max_phonemes,
            "tts_gpu_mem_mb": self.cfg.tts_gpu_mem_mb,
        }

    def new_vad(self) -> VadStream:
        return _SileroVadStream(self._vad_sess)

    def new_stt(self) -> SttStream:
        return _SherpaSttStream(self._stt_rec)

    def _load_speaker_extractor(self) -> Any | None:
        if self._speaker_extractor is not None:
            return self._speaker_extractor
        if not self.speaker_ready or self._speaker_load_failed:
            return None
        with self._speaker_lock:
            if self._speaker_extractor is not None:
                return self._speaker_extractor
            if not self.speaker_ready or self._speaker_load_failed:
                return None
            try:
                import sherpa_onnx

                config = sherpa_onnx.SpeakerEmbeddingExtractorConfig(
                    model=str(self._speaker_path), num_threads=2, provider="cpu"
                )
                speaker = sherpa_onnx.SpeakerEmbeddingExtractor(config)
                if not speaker:
                    raise RuntimeError(f"could not load {self._speaker_path}")
                self._speaker_extractor = speaker
                log.info("Loaded speaker verification model %s (CPU)", self._speaker_path)
                return speaker
            except Exception as exc:
                log.warning("Speaker verification unavailable: %s", exc)
                self._speaker_load_failed = True
                self.speaker_ready = False
                self.speaker_model = ""
                return None

    def warm_speaker(self) -> None:
        self._load_speaker_extractor()

    def extract_speaker_embedding(self, pcm16: bytes) -> list[float] | None:
        speaker = self._load_speaker_extractor()
        if speaker is None:
            return None
        usable = len(pcm16) & ~1
        samples = np.frombuffer(pcm16[:usable], dtype="<i2").astype(np.float32) / 32768.0
        try:
            stream = speaker.create_stream()
            stream.accept_waveform(DEFAULT_SAMPLE_RATE_IN, samples)
            embedding = np.asarray(speaker.compute(stream), dtype=np.float32).reshape(-1)
            norm = float(np.linalg.norm(embedding))
            if embedding.size == 0 or norm <= 1e-12 or not np.all(np.isfinite(embedding)):
                return None
            return (embedding / norm).tolist()
        except Exception as exc:
            log.warning("Speaker embedding extraction failed: %s", exc)
            return None

    def stream_llm(
        self,
        messages: list[dict[str, str]],
        cancel: threading.Event,
        max_tokens: int = 180,
        temperature: float = 0.35,
    ) -> Iterator[str]:
        """Streams the concierge's reply from llama.cpp, without any thinking, and hangs up as
        soon as `cancel` is set.

        llama.cpp sends nothing until it has read the whole prompt, which can take seconds, and
        stops working on a request only when its connection closes. So the reply gets its own
        connection, closed on cancel even while the prompt is still being read; otherwise a stop
        would wait for the prompt, and the next request would wait behind it.
        """
        if cancel.is_set():
            return
        fitted, reply_limit = self._fit_context(messages, max_tokens)
        payload = {
            "messages": fitted,
            "max_tokens": reply_limit,
            "temperature": temperature,
            "top_p": 0.9,
            "repeat_penalty": 1.05,
            "chat_template_kwargs": {"enable_thinking": False},
            "stream": True,
        }
        sockets: list[socket.socket] = []

        def note_socket(event: str, info: dict[str, Any]) -> None:
            if event == "connection.connect_tcp.complete":
                sock = info["return_value"].get_extra_info("socket")
                if sock is not None:
                    sockets.append(sock)

        finished = threading.Event()

        def hang_up_on_cancel() -> None:
            while not finished.wait(0.05):
                if cancel.is_set():
                    for sock in sockets:
                        try:
                            sock.shutdown(socket.SHUT_RDWR)
                        except OSError:
                            pass
                    return

        threading.Thread(target=hang_up_on_cancel, name="llm-hang-up", daemon=True).start()
        try:
            with self._llm_stream_client() as client, client.stream(
                "POST", "/v1/chat/completions", json=payload, extensions={"trace": note_socket}
            ) as resp:
                resp.raise_for_status()
                yield from _reply_text(resp.iter_lines(), cancel)
        except httpx.TransportError:
            if not cancel.is_set():
                raise
        finally:
            finished.set()

    def stream_tts(
        self,
        text: str,
        voice: str,
        cancel: threading.Event,
    ) -> Iterator[bytes]:
        """Synthesizes the text in runs of at most `tts_max_phonemes` phonemes and yields 16-bit PCM
        chunks as each run finishes.

        Kokoro itself leaves the pause each sentence or clause mark calls for, including the one
        that ends a run, so runs are joined as they are.
        """
        if cancel.is_set():
            return
        lang = "en-gb" if voice.startswith("b") else "en-us"
        phonemes = self._phonemize(text, lang)
        for run in split_phonemes(phonemes, self.cfg.tts_max_phonemes):
            if cancel.is_set():
                return
            arr = self._synthesize_run(run, voice)
            for start in range(0, arr.size, _TTS_CHUNK_SAMPLES):
                if cancel.is_set():
                    return
                pcm = _float_audio_to_pcm16(arr[start : start + _TTS_CHUNK_SAMPLES])
                if pcm:
                    yield pcm
