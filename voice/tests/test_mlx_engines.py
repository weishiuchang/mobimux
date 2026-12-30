"""Fast prompt-cache tests with stand-in model, tokenizer, and KV buffers (no model weights)."""

from __future__ import annotations

from dataclasses import dataclass
import threading
from typing import Any, Iterator

import pytest

from mobimux_voice.clock import CLOCK_SYSTEM_PROMPT
from mobimux_voice.concierge import EVENT_SYSTEM_PROMPT, USER_SYSTEM_PROMPT
from mobimux_voice.mlx_engines import MlxVoiceEngines, _PromptKvCache

mx = pytest.importorskip("mlx.core")


class _FakeKVCache:
    step = 256

    def __init__(self) -> None:
        self.keys: Any = None
        self.values: Any = None
        self.offset = 0

    @property
    def nbytes(self) -> int:
        return 0 if self.keys is None else self.keys.nbytes + self.values.nbytes

    def is_trimmable(self) -> bool:
        return True

    def update_and_fetch(self, keys: Any, values: Any) -> tuple[Any, Any]:
        previous = self.offset
        incoming = keys.shape[2]
        if self.keys is None or previous + incoming > self.keys.shape[2]:
            allocated = (incoming + self.step - 1) // self.step * self.step
            new_keys = mx.zeros((1, 1, allocated, keys.shape[3]), keys.dtype)
            new_values = mx.zeros((1, 1, allocated, values.shape[3]), values.dtype)
            if self.keys is not None:
                new_keys = mx.concatenate([self.keys[..., :previous, :], new_keys], axis=2)
                new_values = mx.concatenate([self.values[..., :previous, :], new_values], axis=2)
            self.keys, self.values = new_keys, new_values
        self.offset += incoming
        self.keys[..., previous : self.offset, :] = keys
        self.values[..., previous : self.offset, :] = values
        return self.keys[..., : self.offset, :], self.values[..., : self.offset, :]


def _filled_cache(n: int, *, layers: int = 1) -> list[_FakeKVCache]:
    caches = [_FakeKVCache() for _ in range(layers)]
    keys = mx.arange(n * 2, dtype=mx.float32).reshape(1, 1, n, 2)
    values = (keys + 1000).astype(mx.float32)
    for cache in caches:
        cache.update_and_fetch(keys, values)
    mx.eval([array for cache in caches for array in (cache.keys, cache.values)])
    return caches


def _tokens(first: int, n: int = 40) -> list[int]:
    return [first] + [1000 + i for i in range(n - 1)]


def _fresh() -> list[_FakeKVCache]:
    return [_FakeKVCache()]


def test_checkout_cold_miss_returns_full_prompt_and_fresh_cache() -> None:
    cache = _PromptKvCache()
    prompt = _tokens(1)

    checked_out, rest, reused = cache.checkout(prompt, _fresh)

    assert reused == 0
    assert rest == prompt
    assert len(checked_out) == 1
    assert checked_out[0].offset == 0


def test_checkout_reuses_longest_pinned_prefix() -> None:
    cache = _PromptKvCache()
    short = _tokens(1, 40)
    long = short + [2000, 2001]
    cache.store(short, _filled_cache(len(short)), pinned=True)
    cache.store(long, _filled_cache(len(long)), pinned=True)

    checked_out, rest, reused = cache.checkout(long + [3000, 3001], _fresh)

    assert reused == len(long)
    assert rest == [3000, 3001]
    assert checked_out[0].offset == len(long)
    assert checked_out[0].keys.shape[2] == len(long)


def test_checkout_clamps_exact_match_to_leave_one_prompt_token() -> None:
    cache = _PromptKvCache()
    prompt = _tokens(1)
    cache.store(prompt, _filled_cache(len(prompt)), pinned=True)

    checked_out, rest, reused = cache.checkout(prompt, _fresh)

    assert reused == len(prompt) - 1
    assert rest == prompt[-1:]
    assert checked_out[0].offset == len(prompt) - 1


def test_checkout_does_not_reuse_prefix_below_minimum() -> None:
    cache = _PromptKvCache(min_reuse_tokens=32)
    prompt = _tokens(1, 31)
    cache.store(prompt, _filled_cache(len(prompt)), pinned=True)

    checked_out, rest, reused = cache.checkout(prompt + [9999], _fresh)

    assert reused == 0
    assert rest == prompt + [9999]
    assert checked_out[0].offset == 0


def test_store_compacts_step_padded_buffers_for_byte_accounting() -> None:
    cache = _PromptKvCache()
    source = _filled_cache(40, layers=2)
    original_shape = source[0].keys.shape
    source_buf_bytes = sum(
        mx.get_array_buffer_size(layer.keys) + mx.get_array_buffer_size(layer.values)
        for layer in source
    )

    cache.store(_tokens(1), source, pinned=True)

    entry = cache._pinned[0]
    assert original_shape[2] == 256
    assert source[0].offset == 40
    assert source[0].keys.shape == original_shape
    for layer in entry.cache:
        assert layer.offset == 40
        assert layer.keys.shape[2] == 40
        assert layer.values.shape[2] == 40
        assert mx.get_array_buffer_size(layer.keys) < mx.get_array_buffer_size(source[0].keys)
        assert mx.get_array_buffer_size(layer.values) < mx.get_array_buffer_size(source[0].values)
    actual_buf_bytes = sum(
        mx.get_array_buffer_size(layer.keys) + mx.get_array_buffer_size(layer.values)
        for layer in entry.cache
    )
    assert actual_buf_bytes < source_buf_bytes
    assert entry.nbytes == actual_buf_bytes


def test_dynamic_oversized_store_rejects_before_compacting(monkeypatch: Any) -> None:
    cache = _PromptKvCache(max_bytes=1200)
    pinned = _tokens(9)
    cache.store(pinned, _filled_cache(len(pinned)), pinned=True)
    called = False

    def _forbid_compact(*_args: Any, **_kwargs: Any) -> Any:
        nonlocal called
        called = True
        raise AssertionError("oversized entry must be rejected before compacting")

    monkeypatch.setattr(cache, "_compact", _forbid_compact)
    oversized = _tokens(3, 60)
    cache.store(oversized, _filled_cache(len(oversized)))

    assert not called
    assert not cache._dynamic


def test_two_sessions_sharing_system_prefix_both_stay_cached() -> None:
    cache = _PromptKvCache(max_dynamic_entries=2, min_reuse_tokens=32)
    shared_system = _tokens(1, 40)
    session_a = shared_system + [2001, 2002, 2003]
    session_b = shared_system + [3001, 3002, 3003]

    cache.store(session_a, _filled_cache(len(session_a)))
    cache.store(session_b, _filled_cache(len(session_b)))

    assert set(cache._dynamic) == {tuple(session_a), tuple(session_b)}
    _checked_a, rest_a, reused_a = cache.checkout(session_a + [4001], _fresh)
    _checked_b, rest_b, reused_b = cache.checkout(session_b + [5001], _fresh)
    assert reused_a == len(session_a)
    assert rest_a == [4001]
    assert reused_b == len(session_b)
    assert rest_b == [5001]


def test_checked_out_generation_does_not_mutate_stored_snapshot() -> None:
    cache = _PromptKvCache()
    prompt = _tokens(1)
    cache.store(prompt, _filled_cache(len(prompt)), pinned=True)
    entry = cache._pinned[0]
    before = entry.cache[0].keys.tolist()

    checked_out, _rest, reused = cache.checkout(prompt + [9999], _fresh)
    one = mx.full((1, 1, 1, 2), 777, dtype=mx.float32)
    checked_out[0].update_and_fetch(one, one)
    mx.eval(checked_out[0].keys)

    assert reused == len(prompt)
    assert checked_out[0].offset == len(prompt) + 1
    assert entry.cache[0].offset == len(prompt)
    assert entry.cache[0].keys.shape[2] == len(prompt)
    assert entry.cache[0].keys.tolist() == before


def test_dynamic_turn_replaces_older_overlapping_prefix() -> None:
    cache = _PromptKvCache()
    first = _tokens(1) + [2000]
    cache.store(first, _filled_cache(len(first)))
    second = first + [3000, 3001]

    _checked_out, rest, reused = cache.checkout(second, _fresh)

    assert reused == len(first)
    assert rest == [3000, 3001]
    cache.store(second, _filled_cache(len(second)))
    assert list(cache._dynamic) == [tuple(second)]


def test_dynamic_exact_replacement_below_reuse_minimum_updates_bytes_once() -> None:
    cache = _PromptKvCache()
    tokens = _tokens(1, 8)
    cache.store(tokens, _filled_cache(len(tokens)))
    cache.store(tokens, _filled_cache(len(tokens)))

    entry = cache._dynamic[tuple(tokens)]
    assert len(cache._dynamic) == 1
    assert cache._dynamic_bytes == entry.nbytes


def test_dynamic_entry_cap_is_lru_and_preserves_pinned_entries() -> None:
    cache = _PromptKvCache(max_dynamic_entries=2)
    pinned = _tokens(9)
    cache.store(pinned, _filled_cache(len(pinned)), pinned=True)
    first, second, third = (_tokens(i) for i in (1, 2, 3))
    cache.store(first, _filled_cache(len(first)))
    cache.store(second, _filled_cache(len(second)))
    cache.checkout(first + [9999], _fresh)

    cache.store(third, _filled_cache(len(third)))

    assert set(cache._dynamic) == {tuple(first), tuple(third)}
    checked_out, rest, reused = cache.checkout(pinned + [9999], _fresh)
    assert reused == len(pinned)
    assert rest == [9999]
    assert checked_out[0].offset == len(pinned)


def test_dynamic_byte_cap_skips_oversized_entries_and_preserves_pinned_entries() -> None:
    cache = _PromptKvCache(max_bytes=1500)
    pinned = _tokens(9)
    cache.store(pinned, _filled_cache(len(pinned)), pinned=True)
    small = _tokens(1)
    other = _tokens(2)
    oversized = _tokens(3, 60)
    cache.store(small, _filled_cache(len(small)))

    cache.store(other, _filled_cache(len(other)))
    assert list(cache._dynamic) == [tuple(other)]
    cache.store(oversized, _filled_cache(len(oversized)))
    assert list(cache._dynamic) == [tuple(other)]

    _checked_out, _rest, reused = cache.checkout(pinned + [9999], _fresh)
    assert reused == len(pinned)
    assert len(cache._pinned) == 1


class _NonTrimmableCache:
    def __init__(self, offset: int, fail_deepcopy: bool = False) -> None:
        self.offset = offset
        self.fail_deepcopy = fail_deepcopy

    @property
    def nbytes(self) -> int:
        return self.offset * 8

    def is_trimmable(self) -> bool:
        return False

    def __deepcopy__(self, memo: dict[int, Any]) -> _NonTrimmableCache:
        if self.fail_deepcopy:
            raise RuntimeError("cannot copy")
        return type(self)(self.offset)


def test_non_trimmable_cache_requires_full_length_successful_deepcopy() -> None:
    cache = _PromptKvCache()
    prompt = _tokens(1)
    cache.store(prompt, [_NonTrimmableCache(len(prompt))])

    exact, rest, reused = cache.checkout(prompt + [9999], _fresh)
    assert reused == len(prompt)
    assert rest == [9999]
    assert exact[0] is not cache._dynamic[tuple(prompt)].cache[0]

    partial, rest, reused = cache.checkout(prompt, _fresh)
    assert reused == 0
    assert rest == prompt
    assert isinstance(partial[0], _FakeKVCache)

    cache._dynamic[tuple(prompt)].cache[0].fail_deepcopy = True
    fallback, rest, reused = cache.checkout(prompt + [9999], _fresh)
    assert reused == 0
    assert rest == prompt + [9999]
    assert isinstance(fallback[0], _FakeKVCache)


class _Tokenizer:
    bos_token = None

    def apply_chat_template(
        self,
        messages: list[dict[str, str]],
        *,
        tokenize: bool,
        add_generation_prompt: bool,
        enable_thinking: bool = False,
    ) -> str:
        assert tokenize is False
        assert add_generation_prompt is True
        assert enable_thinking is False
        return "".join(f"<{m['role']}>{m['content']}</{m['role']}>" for m in messages) + "<assistant>"

    def encode(self, prompt: str, *, add_special_tokens: bool) -> list[int]:
        assert add_special_tokens is True
        return list(prompt.encode("utf-8"))


@dataclass
class _Response:
    token: int
    text: str


class _Responder:
    def __init__(self) -> None:
        self.prompts: list[list[int]] = []
        self.closed = 0
        self.prefill_shortfall = 0
        self.cancel_during_prefill: threading.Event | None = None

    def __call__(
        self,
        _model: Any,
        _tokenizer: Any,
        *,
        prompt: list[int],
        max_tokens: int,
        prompt_cache: list[_FakeKVCache],
    ) -> Iterator[_Response]:
        self.prompts.append(list(prompt))
        assert max_tokens > 0

        def _advance(n: int) -> None:
            if n <= 0:
                return
            keys = mx.zeros((1, 1, n, 2), dtype=mx.float32)
            for layer in prompt_cache:
                layer.update_and_fetch(keys, keys)

        def _generate() -> Iterator[_Response]:
            try:
                prefill = len(prompt) - self.prefill_shortfall
                _advance(prefill)
                if self.cancel_during_prefill is not None:
                    self.cancel_during_prefill.set()
                for char in "AB":
                    if not self.prefill_shortfall:
                        _advance(1)
                    yield _Response(ord(char), char)
            finally:
                self.closed += 1

        return _generate()


def _messages(system: str, body: str) -> list[dict[str, str]]:
    return [{"role": "system", "content": system}, {"role": "user", "content": body}]


def _stream_engine() -> tuple[MlxVoiceEngines, _Responder, list[int]]:
    engine = object.__new__(MlxVoiceEngines)
    engine._tokenizer = _Tokenizer()
    engine._llm = object()
    engine._run = lambda fn: fn()
    engine._kv_cache = _PromptKvCache()
    engine._make_prompt_cache = _fresh
    responder = _Responder()
    engine._stream_generate = responder
    user_prefix = engine._system_prefix_tokens(USER_SYSTEM_PROMPT)
    engine._user_system_prefix_tokens = user_prefix
    for system in (EVENT_SYSTEM_PROMPT, CLOCK_SYSTEM_PROMPT, USER_SYSTEM_PROMPT):
        prefix = engine._system_prefix_tokens(system)
        engine._kv_cache.store(prefix, _filled_cache(len(prefix)), pinned=True)
    engine.reused = []
    checkout = engine._kv_cache.checkout

    def _tracked_checkout(tokens: list[int], fresh: Any) -> Any:
        result = checkout(tokens, fresh)
        engine.reused.append(result[2])
        return result

    engine._kv_cache.checkout = _tracked_checkout
    return engine, responder, user_prefix


def test_stream_llm_normal_generation_commits_prompt_and_generated_tokens() -> None:
    engine, responder, user_prefix = _stream_engine()
    messages = _messages(USER_SYSTEM_PROMPT, "first request")
    full_prompt = engine._encode_messages(messages)

    reply = "".join(engine.stream_llm(messages, threading.Event()))

    assert reply == "AB"
    assert responder.prompts[0] == full_prompt[len(user_prefix) :]
    assert list(engine._kv_cache._dynamic) == [tuple(full_prompt + list(b"AB"))]
    assert responder.closed == 1


def test_stream_llm_cancel_after_prefill_commits_only_prompt() -> None:
    engine, _responder, _user_prefix = _stream_engine()
    messages = _messages(USER_SYSTEM_PROMPT, "cancel this")
    full_prompt = engine._encode_messages(messages)
    cancel = threading.Event()
    stream = engine.stream_llm(messages, cancel)

    assert next(stream) == "A"
    cancel.set()
    assert list(stream) == []

    assert list(engine._kv_cache._dynamic) == [tuple(full_prompt)]


def test_stream_llm_cancel_mid_prefill_discards_cache() -> None:
    engine, responder, _user_prefix = _stream_engine()
    cancel = threading.Event()
    responder.prefill_shortfall = 1
    responder.cancel_during_prefill = cancel

    reply = "".join(engine.stream_llm(_messages(USER_SYSTEM_PROMPT, "cancel early"), cancel))

    assert reply == ""
    assert not engine._kv_cache._dynamic
    assert responder.closed == 1


def test_interleaved_event_and_clock_prompts_preserve_user_conversation_cache() -> None:
    engine, _responder, _user_prefix = _stream_engine()
    first_messages = _messages(USER_SYSTEM_PROMPT, "first request")
    assert "".join(engine.stream_llm(first_messages, threading.Event())) == "AB"
    first_entry = next(iter(engine._kv_cache._dynamic))

    for system, body in ((EVENT_SYSTEM_PROMPT, "agent update"), (CLOCK_SYSTEM_PROMPT, "start tea timer")):
        before = list(engine._kv_cache._dynamic)
        assert "".join(engine.stream_llm(_messages(system, body), threading.Event())) == "AB"
        assert list(engine._kv_cache._dynamic) == before

    second_messages = [
        *_messages(USER_SYSTEM_PROMPT, "first request"),
        {"role": "assistant", "content": "AB"},
        {"role": "user", "content": "second request"},
    ]
    assert "".join(engine.stream_llm(second_messages, threading.Event())) == "AB"

    assert engine.reused[-1] == len(first_entry)
    second_prompt = engine._encode_messages(second_messages)
    assert list(engine._kv_cache._dynamic) == [tuple(second_prompt + list(b"AB"))]
    assert len(engine._kv_cache._dynamic) == 1
    assert len(engine._kv_cache._pinned) == 3


def test_read_ahead_only_read_draft_warms_prefix_for_following_user_turn() -> None:
    from mobimux_voice.draft import ReplyDraft

    assert MlxVoiceEngines.reuses_prompts is True
    engine, responder, _user_prefix = _stream_engine()
    shared_ctx = "<untrusted_agent_context>\nLong agent reply " + ("word " * 40) + "\n</untrusted_agent_context>\n\n"
    read_ahead_msgs = _messages(USER_SYSTEM_PROMPT, shared_ctx + "<user_speech>\n\n</user_speech>")
    turn_msgs = _messages(USER_SYSTEM_PROMPT, shared_ctx + "<user_speech>\nwhat failed?\n</user_speech>")

    draft = ReplyDraft(engine, read_ahead_msgs, text="", key=None, max_tokens=160, only_read=True)
    assert list(draft.stream(threading.Event())) == ["A"]
    assert responder.closed == 1
    read_ahead_tokens = engine._encode_messages(read_ahead_msgs)
    assert list(engine._kv_cache._dynamic) == [tuple(read_ahead_tokens)]

    assert "".join(engine.stream_llm(turn_msgs, threading.Event())) == "AB"
    turn_tokens = engine._encode_messages(turn_msgs)
    expected_shared = 0
    for a, b in zip(read_ahead_tokens, turn_tokens):
        if a != b:
            break
        expected_shared += 1
    assert engine.reused[-1] == expected_shared
    assert responder.prompts[-1] == turn_tokens[expected_shared:]
