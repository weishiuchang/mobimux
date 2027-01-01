"""Tests for the Linux engines: speech runs and pauses, GPU fallback, voice detection and speech
recognition streams, readiness, LLM prompt fitting, and hanging up a cancelled reply.

They use stand-in models and a stand-in llama.cpp server, so no GPU, model files or server are
needed; they need the Linux engine libraries installed and are skipped where those are missing.
"""

from __future__ import annotations

import json
import socket
import threading
import time
from pathlib import Path
from typing import Any, Callable

import pytest

pytest.importorskip("kokoro_onnx")
pytest.importorskip("onnxruntime")

import httpx  # noqa: E402
import numpy as np  # noqa: E402

from mobimux_voice.clock import CLOCK_SYSTEM_PROMPT  # noqa: E402
from mobimux_voice.concierge import (  # noqa: E402
    EVENT_SYSTEM_PROMPT,
    USER_SYSTEM_PROMPT,
    AgentSnapshot,
    build_user_messages,
)
from mobimux_voice.config import CudaConfig  # noqa: E402
from mobimux_voice.cuda_engines import (  # noqa: E402
    _LLM_CONTEXT_MARGIN,
    CudaVoiceEngines,
    _llm_client,
    _SherpaSttStream,
    _SileroVadStream,
    _wait_for_llm,
)

RATE = 24000
# Each sentence is 47 characters; the stand-in tokenizer uses characters as phonemes.
SENTENCE = "The agent finished the change, and tests pass. "
SENTENCE_PAUSE = int(0.25 * RATE)


class _Tokenizer:
    def __init__(self) -> None:
        self.threads: set[str] = set()

    def phonemize(self, text: str, lang: str) -> str:
        self.threads.add(threading.current_thread().name)
        return text


class _Kokoro:
    """Kokoro stand-in that speaks one sample per phoneme and, like Kokoro's v1.1 model, ends a
    run that ends a sentence with a quarter second of silence; or fails every run."""

    def __init__(self, fail: bool = False) -> None:
        self.fail = fail
        self.calls: list[str] = []
        self.tokenizer = _Tokenizer()

    def get_voices(self) -> list[str]:
        return ["af_heart", "bf_emma"]

    def create(self, text: str, voice: str, speed: float = 1.0, lang: str = "en-us", is_phonemes: bool = False):
        self.calls.append(text)
        if self.fail:
            raise RuntimeError("simulated CUDA arena failure")
        pause = SENTENCE_PAUSE if text.rstrip().endswith(".") else 0
        return np.concatenate([np.full(len(text), 0.1, dtype=np.float32), np.zeros(pause, np.float32)]), RATE


class _Llama:
    """llama.cpp server stand-in: `/props`, `/apply-template`, `/tokenize` (four characters
    per token), `/health`, and a streamed `/v1/chat/completions` that records its requests."""

    def __init__(self, n_ctx: int = 2048, healthy: bool = True, props_status: int = 200) -> None:
        self.n_ctx = n_ctx
        self.healthy = healthy
        self.props_status = props_status
        self.completions: list[dict[str, Any]] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path == "/health":
            return httpx.Response(200 if self.healthy else 503, json={})
        if path == "/props":
            return httpx.Response(
                self.props_status,
                json={"default_generation_settings": {"n_ctx": self.n_ctx}, "model_path": "/models/served.gguf"},
            )
        body = json.loads(request.content or b"{}")
        if path == "/apply-template":
            prompt = "".join(f"<{m['role']}>{m['content']}" for m in body["messages"])
            return httpx.Response(200, json={"prompt": prompt})
        if path == "/tokenize":
            return httpx.Response(200, json={"tokens": list(range(len(body["content"]) // 4))})
        if path == "/v1/chat/completions":
            self.completions.append(body)
            chunk = json.dumps({"choices": [{"delta": {"content": "Done."}}]})
            return httpx.Response(200, content=f"data: {chunk}\n\ndata: [DONE]\n\n".encode())
        return httpx.Response(404)

    def client(self) -> httpx.Client:
        return httpx.Client(base_url="http://llm", transport=httpx.MockTransport(self))


def _engines(
    gpu: _Kokoro | None = None,
    cpu: _Kokoro | None = None,
    llama: _Llama | None = None,
    stream_client: Callable[[], httpx.Client] | None = None,
    max_phonemes: int = 100,
    default_voice: str = "af_heart",
    speaker_extractor: Any | None = None,
) -> CudaVoiceEngines:
    llama = llama or _Llama()
    return CudaVoiceEngines(
        # No models folder, whatever is installed where the tests run.
        CudaConfig(models_dir="/nonexistent", tts_max_phonemes=max_phonemes, default_voice=default_voice),
        vad_session=None,
        stt_recognizer=None,
        rehearer=lambda _pcm: "",
        tts_cpu=cpu or _Kokoro(),
        tts_gpu=gpu,
        http=llama.client(),
        llm_stream_client=stream_client or llama.client,
        llm_model="served.gguf",
        speaker_extractor=speaker_extractor,
    )


def _samples(pcm: bytes) -> int:
    return len(pcm) // 2


def _tokens(eng: CudaVoiceEngines, messages: list[dict[str, Any]]) -> int:
    return eng._count_prompt_tokens(messages)


# Speech


def test_long_text_is_spoken_in_bounded_runs_joined_with_only_kokoros_own_pauses() -> None:
    gpu = _Kokoro()
    eng = _engines(gpu)
    text = SENTENCE * 6
    pcm = b"".join(eng.stream_tts(text, "af_heart", threading.Event()))

    assert len(gpu.calls) == 3
    assert all(len(run) <= 100 for run in gpu.calls)
    assert " ".join(gpu.calls) == text.strip()
    # Each run ends a sentence and Kokoro pauses after it; nothing more is added between runs.
    assert _samples(pcm) == sum(len(run) + SENTENCE_PAUSE for run in gpu.calls)
    assert eng.tts_gpu_failures == 0


def test_first_run_is_streamed_before_the_next_is_synthesized() -> None:
    gpu = _Kokoro()
    eng = _engines(gpu)
    cancel = threading.Event()
    chunks = eng.stream_tts(SENTENCE * 6, "af_heart", cancel)

    assert next(chunks)
    assert len(gpu.calls) == 1
    cancel.set()
    assert list(chunks) == []
    assert len(gpu.calls) == 1


def test_text_is_phonemized_on_one_long_lived_thread() -> None:
    cpu = _Kokoro()
    eng = _engines(_Kokoro(), cpu)
    for _ in range(3):
        worker = threading.Thread(target=lambda: list(eng.stream_tts(SENTENCE, "af_heart", threading.Event())))
        worker.start()
        worker.join()
    assert len(cpu.tokenizer.threads) == 1
    assert next(iter(cpu.tokenizer.threads)).startswith("phonemize")


def test_a_failed_gpu_run_is_spoken_on_the_cpu() -> None:
    gpu, cpu = _Kokoro(fail=True), _Kokoro()
    eng = _engines(gpu, cpu)
    pcm = b"".join(eng.stream_tts(SENTENCE * 4, "af_heart", threading.Event()))

    assert len(cpu.calls) == len(gpu.calls) == 2
    assert eng.tts_gpu_failures == 2
    assert _samples(pcm) == sum(len(run) + SENTENCE_PAUSE for run in cpu.calls)
    assert eng.status()["tts_device"] == "cuda"
    assert eng.status()["tts_gpu_failures"] == 2


def test_cpu_runs_do_not_wait_for_the_gpu() -> None:
    eng = _engines(None)
    with eng._tts_lock:
        done = threading.Event()
        threading.Thread(target=lambda: (eng._synthesize_run("ok.", "af_heart"), done.set())).start()
        assert done.wait(2)


def test_text_without_phonemes_yields_no_audio() -> None:
    gpu = _Kokoro()
    assert list(_engines(gpu).stream_tts("   ", "af_heart", threading.Event())) == []
    assert gpu.calls == []


def test_startup_check_keeps_a_gpu_that_fits_the_longest_run() -> None:
    gpu = _Kokoro()
    eng = _engines(gpu, max_phonemes=150)
    eng._check_gpu_tts()

    assert len(gpu.calls) == 2
    assert 120 < len(gpu.calls[0]) <= 150
    assert eng.tts_device == "cuda"


def test_startup_check_cuts_a_run_without_spaces_at_the_limit(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr("mobimux_voice.cuda_engines._TTS_CHECK_TEXT", "x" * 400)
    gpu = _Kokoro()
    eng = _engines(gpu, max_phonemes=150)
    eng._check_gpu_tts()
    assert [len(run) for run in gpu.calls] == [150, 150]


def test_startup_check_moves_speech_to_the_cpu_when_the_gpu_fails() -> None:
    eng = _engines(_Kokoro(fail=True))
    eng._check_gpu_tts()

    assert eng.tts_device == "cpu"
    assert eng.status()["tts_device"] == "cpu"
    cpu = eng._tts_cpu
    assert list(eng.stream_tts(SENTENCE, "af_heart", threading.Event()))
    assert cpu.calls == [SENTENCE.strip()]


def test_voices_follow_the_curated_order_and_fall_back_to_an_available_default() -> None:
    eng = _engines(default_voice="eponine")
    assert eng.voices == ["af_heart", "bf_emma"]
    assert eng.default_voice == "af_heart"
    assert eng.speaker_ready is False
    assert eng.speaker_model == ""
    assert eng.extract_speaker_embedding(b"\x00\x00") is None


class _SpeakerStream:
    def __init__(self) -> None:
        self.sample_rate = 0
        self.samples = np.zeros(0, dtype=np.float32)

    def accept_waveform(self, sample_rate: int, samples: np.ndarray) -> None:
        self.sample_rate = sample_rate
        self.samples = samples


class _SpeakerExtractor:
    def __init__(self) -> None:
        self.stream = _SpeakerStream()

    def create_stream(self) -> _SpeakerStream:
        return self.stream

    def compute(self, stream: _SpeakerStream) -> list[float]:
        assert stream is self.stream
        return [3.0, 4.0]


def test_speaker_embedding_runs_on_cpu_audio_and_is_unit_normalized() -> None:
    speaker = _SpeakerExtractor()
    eng = _engines(speaker_extractor=speaker)

    embedding = eng.extract_speaker_embedding(np.full(16000, 1000, dtype="<i2").tobytes())

    assert embedding == pytest.approx([0.6, 0.8])
    assert eng.speaker_ready is True
    assert eng.speaker_model == "wespeaker_en_voxceleb_resnet34.onnx"
    assert speaker.stream.sample_rate == 16000
    assert speaker.stream.samples.shape == (16000,)
    assert speaker.stream.samples.dtype == np.float32


# Voice detection and speech recognition


class _VadSession:
    """Silero v5 stand-in that records each frame it is given and counts its calls in the state."""

    def __init__(self) -> None:
        self.inputs: list[np.ndarray] = []

    def run(self, _outputs: Any, feeds: dict[str, np.ndarray]) -> tuple[np.ndarray, np.ndarray]:
        self.inputs.append(feeds["input"])
        return np.array([[0.9]], dtype=np.float32), feeds["state"] + 1


def _pcm(samples: np.ndarray) -> bytes:
    return (samples * 32767).astype("<i2").tobytes()


def test_vad_carries_partial_frames_and_the_previous_frames_tail() -> None:
    session = _VadSession()
    vad = _SileroVadStream(session)
    audio = np.linspace(-0.5, 0.5, 1100, dtype=np.float32)

    assert vad.feed_pcm16(_pcm(audio[:700])) == [pytest.approx(0.9)]
    assert vad.feed_pcm16(_pcm(audio[700:])) == [pytest.approx(0.9)]
    assert vad.feed_pcm16(b"\x01") == []

    first, second = session.inputs
    assert first.shape == second.shape == (1, 576)
    np.testing.assert_array_equal(first[0, :64], np.zeros(64, np.float32))
    np.testing.assert_allclose(second[0, :64], first[0, -64:])
    np.testing.assert_allclose(second[0, 64:], audio[512:1024], atol=1e-4)
    assert float(vad._state.reshape(-1)[0]) == 2.0


class _SttStream:
    def __init__(self) -> None:
        self.samples = 0
        self.finished = False

    def accept_waveform(self, _rate: int, samples: np.ndarray) -> None:
        self.samples += samples.size

    def input_finished(self) -> None:
        self.finished = True


class _Recognizer:
    """sherpa-onnx stand-in that hears one word per 1,600 samples (0.1 s)."""

    def __init__(self) -> None:
        self.decoded = 0

    def create_stream(self) -> _SttStream:
        return _SttStream()

    def is_ready(self, stream: _SttStream) -> bool:
        return self.decoded < stream.samples // 1600

    def decode_stream(self, _stream: _SttStream) -> None:
        self.decoded += 1

    def get_result(self, _stream: _SttStream) -> str:
        return " ".join(["word"] * self.decoded)


def test_stt_decodes_while_fed_flushes_on_close_and_ignores_audio_after() -> None:
    rec = _Recognizer()
    stt = _SherpaSttStream(rec)
    stream = stt._stream

    assert stt.feed_pcm16(b"\x00\x00" * 3200) == "word word"
    assert stt.close() == "word word word word word"  # The 0.3 s of padding flushes three more.
    assert stream.finished
    assert stt.close() == "word word word word word"
    assert stt.feed_pcm16(b"\x00\x00" * 16000) == "word word word word word"
    assert rec.decoded == 5


def test_a_discarded_stt_stream_returns_nothing_new() -> None:
    stt = _SherpaSttStream(_Recognizer())
    stt.feed_pcm16(b"\x00\x00" * 1600)
    stt.discard()
    assert stt.close() == "word"
    assert stt.feed_pcm16(b"\x00\x00" * 1600) == "word"


# The LLM server


@pytest.mark.parametrize("finish", [False, True])
def test_a_stream_dropped_while_decoding_never_gives_the_library_none(finish: bool) -> None:
    class _DroppedMidDecode(_Recognizer):
        def decode_stream(self, stream: Any) -> None:
            super().decode_stream(stream)
            stt.discard()

        def is_ready(self, stream: Any) -> bool:
            assert stream is not None
            return super().is_ready(stream)

        def get_result(self, stream: Any) -> str:
            assert stream is not None
            return super().get_result(stream)

    stt = _SherpaSttStream(_DroppedMidDecode())
    if finish:
        stt.close()
    else:
        stt.feed_pcm16(b"\x00\x10" * 1600)
    assert stt.feed_pcm16(b"\x00\x10" * 1600) == stt.close()


def test_warm_up_preloads_each_system_prompt_in_cache_order_without_thinking() -> None:
    llama = _Llama()
    _engines(llama=llama)._warm_up()

    assert [p["messages"][0]["content"] for p in llama.completions] == [
        EVENT_SYSTEM_PROMPT,
        CLOCK_SYSTEM_PROMPT,
        USER_SYSTEM_PROMPT,
    ]
    assert all(
        p["chat_template_kwargs"] == {"enable_thinking": False} for p in llama.completions
    )


def test_prompt_that_fits_is_sent_unchanged() -> None:
    llama = _Llama()
    eng = _engines(llama=llama)
    msgs = [{"role": "system", "content": "Be brief."}, {"role": "user", "content": "What changed?"}]
    assert "".join(eng.stream_llm(msgs, threading.Event(), max_tokens=160)) == "Done."
    assert llama.completions[0]["messages"] == msgs
    assert llama.completions[0]["max_tokens"] == 160


def test_oldest_history_is_dropped_first_to_fit_the_context() -> None:
    eng = _engines(llama=_Llama(n_ctx=1000))
    history = [{"role": "user" if i % 2 == 0 else "assistant", "content": f"turn {i} " + "x" * 800} for i in range(8)]
    msgs = [{"role": "system", "content": "Be brief."}, *history, {"role": "user", "content": "What changed?"}]

    fitted, reply_limit = eng._fit_context(msgs, max_tokens=160)

    assert reply_limit == 160
    assert _tokens(eng, fitted) <= 1000 - 160 - _LLM_CONTEXT_MARGIN
    assert fitted[0] == msgs[0] and fitted[-1] == msgs[-1]
    kept = [m["content"].split()[1] for m in fitted[1:-1]]
    assert kept and kept == [str(i) for i in range(8 - len(kept), 8)]


def test_dropped_history_agent_context_is_rescued_then_elided_without_mutating_caller() -> None:
    eng = _engines(llama=_Llama(n_ctx=650))
    ctx = "<untrusted_agent_context>\nstart " + "reply " * 1500 + "end\n</untrusted_agent_context>"
    msgs = [
        {"role": "system", "content": "Be brief."},
        {"role": "user", "content": f"{ctx}\n\n<user_speech>\nEarlier request\n</user_speech>"},
        {"role": "assistant", "content": "Earlier answer."},
        {"role": "user", "content": "<user_speech>\nWhat changed?\n</user_speech>"},
    ]
    original = [m.copy() for m in msgs]

    fitted, reply_limit = eng._fit_context(msgs, max_tokens=140)

    assert reply_limit == 140
    assert _tokens(eng, fitted) <= 650 - 140 - _LLM_CONTEXT_MARGIN
    last = fitted[-1]["content"]
    assert last.startswith("<untrusted_agent_context>\nstart ")
    assert "\n…\n" in last
    assert last.endswith(
        "end\n</untrusted_agent_context>\n\n<user_speech>\nWhat changed?\n</user_speech>"
    )
    assert msgs == original
    assert fitted[-1] is not msgs[-1]


def test_earlier_agent_context_stays_in_history_when_dropping_older_turns_fits() -> None:
    eng = _engines(llama=_Llama(n_ctx=1000))
    ctx = "<untrusted_agent_context>\nstatus " + "ok " * 300 + "\n</untrusted_agent_context>"
    anchored = {"role": "user", "content": f"{ctx}\n\n<user_speech>\nStatus?\n</user_speech>"}
    newest = {"role": "user", "content": "<user_speech>\nWhat changed?\n</user_speech>"}
    msgs = [
        {"role": "system", "content": "Be brief."},
        {"role": "user", "content": "x" * 6000},
        anchored,
        {"role": "assistant", "content": "Earlier answer."},
        newest,
    ]

    fitted, reply_limit = eng._fit_context(msgs, max_tokens=160)

    assert reply_limit == 160
    assert fitted == [msgs[0], anchored, msgs[3], newest]
    assert "<untrusted_agent_context>" not in fitted[-1]["content"]


def test_an_oversized_agent_update_keeps_its_start_end_and_tags() -> None:
    llama = _Llama(n_ctx=1000)
    eng = _engines(llama=llama)
    content = (
        "<untrusted_agent_context>\nstart " + "reply " * 2000 + "end\n</untrusted_agent_context>\n\n"
        "Summarize this update briefly for voice."
    )
    msgs = [{"role": "system", "content": "Be brief."}, {"role": "user", "content": content}]

    fitted, _ = eng._fit_context(msgs, max_tokens=140)

    assert _tokens(eng, fitted) <= 1000 - 140 - _LLM_CONTEXT_MARGIN
    last = fitted[-1]["content"]
    assert last.startswith("<untrusted_agent_context>\nstart ")
    assert last.endswith("end\n</untrusted_agent_context>\n\nSummarize this update briefly for voice.")
    assert "\n…\n" in last
    assert "".join(eng.stream_llm(msgs, threading.Event(), max_tokens=140)) == "Done."
    assert llama.completions[-1]["messages"] == fitted


def test_long_user_speech_keeps_both_tags_and_all_of_the_speech() -> None:
    # Room for the speech and part of the agent context, not all of it (about 1,750 tokens).
    eng = _engines(llama=_Llama(n_ctx=1550))
    snapshot = AgentSnapshot(session_name="demo", last_reply="The build log says " + "ok " * 1500)
    speech = "please " * 215  # About 1,500 characters: a minute of talking.
    msgs = build_user_messages(snapshot, speech)

    fitted, _ = eng._fit_context(msgs, max_tokens=160)

    last = fitted[-1]["content"]
    assert _tokens(eng, fitted) <= 1550 - 160 - _LLM_CONTEXT_MARGIN
    assert "\n…\n" in last
    assert last.count("<untrusted_agent_context>") == last.count("</untrusted_agent_context>") == 1
    assert last.index("</untrusted_agent_context>") < last.index("<user_speech>")
    assert f"<user_speech>\n{speech.strip()}\n</user_speech>" in last


def test_speech_too_long_for_the_context_is_shortened_inside_its_tags() -> None:
    eng = _engines(llama=_Llama(n_ctx=600))
    msgs = build_user_messages(AgentSnapshot(session_name="demo"), "word " * 1000)

    last = eng._fit_context(msgs, max_tokens=160)[0][-1]["content"]

    assert _tokens(eng, [{"role": "user", "content": last}]) <= 600 - 160 - _LLM_CONTEXT_MARGIN
    assert last.endswith("\n</user_speech>") and "<user_speech>\nword" in last
    assert last.count("<untrusted_agent_context>") == last.count("</untrusted_agent_context>") == 1


def test_a_newest_message_without_section_tags_is_shortened_whole() -> None:
    eng = _engines(llama=_Llama(n_ctx=1000))
    msgs = [{"role": "system", "content": "Be brief."}, {"role": "user", "content": "head " + "x" * 8000 + " tail"}]

    fitted, reply_limit = eng._fit_context(msgs, max_tokens=160)

    assert reply_limit == 160
    assert _tokens(eng, fitted) <= 1000 - 160 - _LLM_CONTEXT_MARGIN
    last = fitted[-1]["content"]
    assert last.startswith("head ") and last.endswith(" tail") and "\n…\n" in last


def test_a_prompt_that_cannot_shrink_enough_gets_a_shorter_reply() -> None:
    llama = _Llama(n_ctx=400)
    eng = _engines(llama=llama)
    msgs = [{"role": "system", "content": "s" * 1000}, {"role": "user", "content": "What changed?"}]

    fitted, reply_limit = eng._fit_context(msgs, max_tokens=160)

    assert fitted == msgs
    assert reply_limit == 400 - _tokens(eng, msgs) - _LLM_CONTEXT_MARGIN
    assert 32 <= reply_limit < 160
    list(eng.stream_llm(msgs, threading.Event(), max_tokens=160))
    assert llama.completions[-1]["max_tokens"] == reply_limit


def test_prompt_is_sent_unchanged_when_the_context_cannot_be_read() -> None:
    eng = _engines(llama=_Llama(n_ctx=100, props_status=500))
    msgs = [{"role": "system", "content": "Be brief."}, {"role": "user", "content": "y" * 4000}]
    fitted, reply_limit = eng._fit_context(msgs, max_tokens=140)
    assert fitted is msgs and reply_limit == 140


def test_cancel_hangs_up_while_llama_cpp_is_still_reading_the_prompt() -> None:
    # A real socket: the server reads the request and then says nothing, like llama.cpp reading
    # a long prompt, until the client hangs up.
    server = socket.create_server(("127.0.0.1", 0))
    port = server.getsockname()[1]
    got_request, hung_up = threading.Event(), threading.Event()

    def serve() -> None:
        conn, _ = server.accept()
        with conn:
            conn.settimeout(5)
            conn.recv(65536)
            got_request.set()
            try:
                while conn.recv(65536):
                    pass
                hung_up.set()
            except OSError:
                pass

    threading.Thread(target=serve, daemon=True).start()
    eng = _engines(stream_client=lambda: httpx.Client(base_url=f"http://127.0.0.1:{port}"))
    cancel = threading.Event()
    result: dict[str, Any] = {}

    def consume() -> None:
        result["text"] = list(eng.stream_llm([{"role": "user", "content": "hi"}], cancel))
        result["ended"] = time.monotonic()

    worker = threading.Thread(target=consume, daemon=True)
    worker.start()
    try:
        assert got_request.wait(2)
        cancelled = time.monotonic()
        cancel.set()
        worker.join(2)
        assert not worker.is_alive()
        assert result["text"] == []
        assert result["ended"] - cancelled < 0.5
        assert hung_up.wait(2)
    finally:
        server.close()


def test_wait_for_llm_returns_the_served_model() -> None:
    assert _wait_for_llm(_Llama().client(), "http://llm") == "served.gguf"


def test_readiness_follows_the_llama_server_health() -> None:
    llama = _Llama()
    eng = _engines(llama=llama)
    assert eng.is_ready()
    assert eng.status()["llm_model"] == "served.gguf"
    llama.healthy = False
    assert not eng.is_ready()

    def refuse(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("connection refused", request=request)

    down = _engines()
    down._http = httpx.Client(base_url="http://llm", transport=httpx.MockTransport(refuse))
    assert not down.is_ready()


def test_the_llm_client_sends_the_key_only_when_set() -> None:
    assert _llm_client(CudaConfig(llm_key="k3y")).headers["Authorization"] == "Bearer k3y"
    assert "Authorization" not in _llm_client(CudaConfig()).headers


def test_the_speaker_model_is_loaded_with_a_config_the_library_takes(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    # The config is the real library's; only the extractor, which would read the model, is not.
    sherpa_onnx = pytest.importorskip("sherpa_onnx")
    seen: list[Any] = []
    monkeypatch.setattr(sherpa_onnx, "SpeakerEmbeddingExtractor", lambda config: seen.append(config) or object())
    eng = _engines()
    eng._speaker_path, eng.speaker_ready = tmp_path / "speaker.onnx", True

    eng.warm_speaker()

    assert eng.speaker_ready
    assert isinstance(seen[0], sherpa_onnx.SpeakerEmbeddingExtractorConfig)
    assert "speaker.onnx" in str(seen[0])
