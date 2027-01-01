"""Pure MLX ReDimNet2-B6 speaker embedding extractor for Apple Silicon.

Adapted from `1rvyn/mlx-speakers` (Apache-2.0) and `PalabraAI/redimnet2` (MIT)
so `1rvyn/ReDimNet2-B6-Vox2-LM-MLX` runs on MLX with variable-length 16 kHz audio
and no additional runtime dependencies. See `THIRD-PARTY-LICENSES.txt` for
upstream copyright and NOTICE attributions.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any

import mlx.core as mx
from mlx.nn import gelu, relu
import numpy as np

from .config import split_hf_model_spec

SAMPLE_RATE = 16000
MIN_SAMPLES = 4000
EMBEDDING_DIM = 192
REDIMNET_SENTINEL_KEY = "spec.torchfbank.2.real_kernel_pt"


def resolve_safetensors_path(model_path: str | Path, *, revision: str | None = None) -> Path:
    """Resolves a local safetensors file, directory, or pinned Hugging Face repo id."""
    raw = str(model_path).strip()
    path = Path(raw).expanduser()
    if path.is_dir():
        candidate = path / "model.safetensors"
        if candidate.is_file():
            return candidate
        raise FileNotFoundError(candidate)
    if path.is_file():
        return path
    if path.is_absolute() or raw.startswith(("~", ".")):
        raise FileNotFoundError(path)
    repo_id, default_rev = split_hf_model_spec(raw)
    rev = revision or default_rev
    from huggingface_hub import hf_hub_download

    try:
        return Path(
            hf_hub_download(repo_id, "model.safetensors", revision=rev, local_files_only=True)
        )
    except Exception:
        return Path(hf_hub_download(repo_id, "model.safetensors", revision=rev))


def _stats(x: mx.array) -> tuple[mx.array, mx.array]:
    return x.mean(axis=1, keepdims=True), mx.sqrt(x.var(axis=1, ddof=1, keepdims=True) + 1e-7)


class ReDimNet2SpeakerExtractor:
    """Extracts unit-length 192-D speaker embeddings from variable-length mono 16 kHz PCM."""

    sample_rate = SAMPLE_RATE
    embedding_dimension = EMBEDDING_DIM

    def __init__(self, weights: dict[str, mx.array]) -> None:
        self.w = weights
        self.bn: dict[str, tuple[mx.array, mx.array]] = {}
        for key, mean in self.w.items():
            if key.endswith(".running_mean"):
                prefix = key.removesuffix(".running_mean")
                eps = 1e-6 if prefix.startswith("backbone.stage") and prefix.endswith(".1") else 1e-5
                scale = self.w[prefix + ".weight"] * mx.rsqrt(self.w[prefix + ".running_var"] + eps)
                self.bn[prefix] = (scale, self.w[prefix + ".bias"] - scale * mean)
        # Stage and final mixing softmaxes depend only on static checkpoint weights.
        self.mix: dict[str, mx.array] = {
            key.removesuffix(".w"): mx.softmax(val, axis=1)
            for key, val in self.w.items()
            if key.endswith(".w")
        }
        mx.eval(self.w, self.bn, self.mix)

    @classmethod
    def from_pretrained(
        cls,
        model_path: str | Path,
        *,
        revision: str | None = None,
    ) -> "ReDimNet2SpeakerExtractor":
        path = resolve_safetensors_path(model_path, revision=revision)
        weights = mx.load(str(path), format="safetensors")
        if not isinstance(weights, dict) or REDIMNET_SENTINEL_KEY not in weights:
            raise ValueError(f"{model_path!r} does not contain ReDimNet2 weights")
        return cls(weights)

    def _norm(self, x: mx.array, prefix: str) -> mx.array:
        if prefix in self.bn:
            scale, bias = self.bn[prefix]
            return x * scale + bias
        return mx.fast.layer_norm(x, self.w[prefix + ".weight"], self.w[prefix + ".bias"], 1e-6)

    def _linear(self, x: mx.array, prefix: str) -> mx.array:
        return x @ self.w[prefix + ".weight"].T + self.w[prefix + ".bias"]

    def _conv(
        self,
        x: mx.array,
        prefix: str,
        stride: int | tuple[int, int] = 1,
        pad: int = 0,
    ) -> mx.array:
        weight = self.w[prefix + ".weight"]
        groups = x.shape[-1] // weight.shape[-1]
        fn = mx.conv1d if x.ndim == 3 else mx.conv2d
        return fn(x, weight, stride=stride, padding=pad, groups=groups) + self.w.get(prefix + ".bias", 0)

    def _features(self, wave: np.ndarray) -> mx.array:
        x = mx.array(wave, dtype=mx.float32)
        x = (x - x.mean()) / (x.std() + 1e-10)
        x = x - 0.97 * mx.concatenate([x[1:2], x[:-1]])
        x = x[None, :, None]
        prefix = "spec.torchfbank.2."

        def project(name: str) -> mx.array:
            return mx.conv1d(x, self.w[prefix + name + "_kernel_pt"], stride=160, padding=80)

        power = mx.clip(project("real") ** 2 + project("image") ** 2, 1e-8, 1e8)
        mel = mx.conv1d(power, self.w[prefix + "melbanks_pt"])
        x = mx.log(mx.clip(mel, 1e-8, 1e8) + 1e-8)
        x = x - x.mean(axis=1, keepdims=True)
        # ReDimNet2 downsamples time by 4 across stages; trim trailing remainder frames.
        return x[:, : x.shape[1] // 4 * 4, :].transpose(0, 2, 1)[..., None]

    def _mix(self, history: list[mx.array], prefix: str) -> mx.array:
        weights = self.mix.get(prefix)
        if weights is None:
            weights = mx.softmax(self.w[prefix + ".w"], axis=1)
        return sum(h * weights[:, i, :, 0] for i, h in enumerate(history))

    def _temporal(self, x: mx.array, prefix: str) -> mx.array:
        skip = x
        x = self._norm(self._conv(x, prefix + "red_dim_conv.0"), prefix + "red_dim_conv.1")
        for i in range(4):
            k = prefix + f"tcm.{i}."
            pad = int(self.w[k + "dwconvs.0.weight"].shape[1]) // 2
            h = self._conv(x, k + "dwconvs.0", pad=pad)
            x = x + self._conv(gelu(self._norm(h, k + "norm")), k + "pwconv1")
        k = prefix + "tcm.4."
        b, t, c = x.shape

        def heads(letter: str) -> mx.array:
            y = self._linear(x, k + "attention." + letter + "_proj")
            return y.reshape(b, t, 4, c // 4).transpose(0, 2, 1, 3)

        h = mx.fast.scaled_dot_product_attention(
            heads("q"), heads("k"), heads("v"), scale=(c // 4) ** -0.5
        )
        h = h.transpose(0, 2, 1, 3).reshape(b, t, c)
        x = self._norm(x + self._linear(h, k + "attention.out_proj"), k + "layer_norm")
        h = self._linear(x, k + "feed_forward.intermediate_dense")
        h = 0.5 * h * (1 + mx.tanh(0.7978845608 * (h + 0.044715 * h**3)))
        x = self._norm(x + self._linear(h, k + "feed_forward.output_dense"), k + "final_layer_norm")
        return skip + self._conv(x, prefix + "exp_dim_conv")

    def _stage(self, history: list[mx.array], idx: int, freq: int, depth: int) -> mx.array:
        prefix = f"backbone.stage{idx}."
        x = self._mix(history, prefix + "0")
        x = x.reshape(1, x.shape[1], freq, -1).transpose(0, 2, 1, 3)
        stride = (int(self.w[prefix + "2.weight"].shape[1]), int(self.w[prefix + "2.weight"].shape[2]))
        x = self._conv(x, prefix + "2", stride)
        for j in range(3, 3 + depth):
            k = prefix + f"{j}.conv_block."
            h = self._conv(self._conv(x, k + "conv1", pad=1), k + "conv1pw")
            h = self._norm(relu(h), k + "bn1")
            h = self._conv(self._conv(h, k + "conv2", pad=1), k + "conv2pw")
            x = relu(x + self._norm(h, k + "bn2"))
        j = 3 + depth
        if prefix + f"{j}.0.weight" in self.w:
            x = self._norm(self._conv(x, prefix + f"{j}.0"), prefix + f"{j}.1")
            j += 1
        x = x.transpose(0, 2, 1, 3).flatten(2)
        x = self._temporal(x, prefix + f"{j + 1}.")
        return mx.repeat(x, stride[1], axis=1)

    def encode(self, audio: Any, sample_rate: int = SAMPLE_RATE) -> mx.array:
        if sample_rate != self.sample_rate:
            raise ValueError(f"Expected {self.sample_rate} Hz audio, got {sample_rate}")
        wave = np.asarray(audio, dtype=np.float32)
        if wave.ndim != 1 or wave.size < 1600:
            raise ValueError("Expected at least 0.1 seconds of mono audio")
        if not np.all(np.isfinite(wave)) or float(np.ptp(wave)) == 0.0:
            raise ValueError("Audio must be finite and non-constant")
        if wave.size < MIN_SAMPLES:
            wave = np.pad(wave, (0, MIN_SAMPLES - wave.size))
        x = self._conv(self._features(wave), "backbone.stem.0", pad=1)
        x = self._norm(x, "backbone.stem.1")
        history = [x.transpose(0, 2, 1, 3).flatten(2)]
        for idx, (freq, depth) in enumerate(((72, 3), (72, 4), (36, 5), (36, 5), (18, 4), (18, 3))):
            history.append(self._stage(history, idx, freq, depth))
        x = self._mix(history, "backbone.fin_wght1d").reshape(1, -1, 9, 512)
        x = self._conv(x, "backbone.head").transpose(0, 1, 3, 2).flatten(2)
        context = mx.concatenate([x, *(mx.broadcast_to(a, x.shape) for a in _stats(x))], axis=-1)
        alpha = mx.softmax(
            self._conv(mx.tanh(self._conv(context, "pool.linear1")), "pool.linear2"),
            axis=1,
        )
        mean = (alpha * x).sum(axis=1)
        std = mx.sqrt(mx.maximum((alpha * x**2).sum(axis=1) - mean**2, 1e-7))
        emb = self._linear(self._norm(mx.concatenate([mean, std], axis=-1), "bn"), "linear")[0]
        return emb / mx.maximum(mx.linalg.norm(emb), 1e-12)


def load_mlx_speaker_extractor(model_path: str | Path) -> Any:
    """Loads a ReDimNet2 or SpeechBrain ECAPA MLX speaker extractor from its weights."""
    path = resolve_safetensors_path(model_path)
    weights = mx.load(str(path), format="safetensors")
    if isinstance(weights, dict) and REDIMNET_SENTINEL_KEY in weights:
        return ReDimNet2SpeakerExtractor(weights)
    del weights
    from mlx_audio.codec.models.ecapa_tdnn.speaker import EcapaSpeakerEmbeddingExtractor

    return EcapaSpeakerEmbeddingExtractor.from_pretrained(path)
