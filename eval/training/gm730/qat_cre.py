"""Fake quantisation of CodeRankEmbed (a NomicBertModel) that emulates gm703's int8 recipe
"s7" (export_coderankembed.QUANTIZE_ARGS: ORT quantize_dynamic, QInt8 weights per channel,
reduce_range) on the unsmoothed fp32 graph (docs/design/GM-737-cre-finetune.md, section 5;
GM-736 section 1.3).

What the s7 file quantises (ORT 1.19.2: 60 MatMulInteger, 48 DynamicQuantizeLinear, 2
quantised Gather tables), and what `wrap` emulates in torch:
  - the 60 MatMuls with a constant weight, per layer attn.Wqkv, attn.out_proj, mlp.fc11,
    mlp.fc12, mlp.fc2: weights per output channel, symmetric, reduce_range QInt8
    (fq_weight_s7: s = maxabs / 64, q = clamp(round(w / s), -64, 64)); inputs by
    DynamicQuantizeLinear (fq_act; fc11 and fc12 read one quantised input, which equals
    quantising the same tensor twice);
  - the word and token-type tables: per tensor, symmetric QUInt8 (fq_table_u8:
    s = 2 maxabs / 255, zero point 128).
The attention MatMuls (Q K^T, probabilities x V), LayerNorm, rotary, softmax, SwiGLU and the
biases stay fp32, as in the s7 file.

Padding (design M8): the Q-D measurement (gm703/parity.cls_vectors, run by gm736/recipe.qd
and parity.check_qd) runs ORT on one text per call, unpadded, so each DynamicQuantizeLinear
range is that text's alone; parity.BATCH (8, padded) is only the fp32 check P1b. fq_act gives
each batch row one range with its padded positions zeroed; since the range always contains 0,
that equals the range of the text run alone (up to fp32 rounding, see qat.py). Every quantised
Linear input of NomicBert is [B, S, H], so the [B, S] attention mask applies to all of them.

Forward values are the quantised ones exactly (`deq + (x - x.detach())`); gradients pass
straight through (STE). fp32 only: under bf16 autocast x / s would round before the grid.

The wrappers keep the original Parameter objects under the original names, so
trainable_state / load_trainable / params_sha256 of a wrapped model equal the plain model's.
"""

import torch
import torch.nn.functional as F

import qat as Q

S7_QMAX = 64.0      # ORT reduce_range QInt8: [-64, 64], zero point 0
TABLE_LEVELS = 255.0
TABLE_ZP = 128.0    # ORT's symmetric QUInt8 zero point, round((0 + 255) / 2)

LINEARS = ("attn.Wqkv", "attn.out_proj", "mlp.fc11", "mlp.fc12", "mlp.fc2")
TABLES = ("embeddings.word_embeddings", "embeddings.token_type_embeddings")

fq_act = Q.fq_act
is_wrapped = Q.is_wrapped
enabled = Q.enabled
bypass = Q.bypass
mask_context = Q.mask_context


def targets(model):
    """(linear module paths, table module paths) of a NomicBertModel: the 60 Linears (5 per
    layer) and 2 tables the s7 recipe quantises."""
    n = len(model.encoder.layers)
    lin = [f"encoder.layers.{i}.{s}" for i in range(n) for s in LINEARS]
    return lin, list(TABLES)


def _tiny_to_one(s):
    """ORT's guard: a scale below the fp32 tiny becomes 1."""
    return torch.where(s < torch.finfo(torch.float32).tiny, torch.ones_like(s), s)


def fq_weight_s7(w):
    """ORT's reduce_range QInt8 symmetric weight per output channel (dim 0 of a Linear
    weight), dequantised: s = fp32((2 maxabs) / 128) computed in float64 as ORT does,
    q = clamp(round(w / s), -127, 127) (|q| <= 64 by construction), value q s; gradient
    identity."""
    with torch.no_grad():
        dims = tuple(range(1, w.dim()))
        maxabs = w.abs().amax(dim=dims, keepdim=True)
        s = _tiny_to_one(((2.0 * maxabs).double() / (2.0 * S7_QMAX)).float())
        q = torch.clamp(torch.round(w / s), -127.0, 127.0)
        deq = q * s
    return deq + (w - w.detach())


def fq_table_u8(w):
    """ORT's symmetric QUInt8 per-tensor initializer quantisation of a Gather table,
    dequantised: s = fp32((2 maxabs) / 255) computed in float64, zero point 128 (0 when s
    falls back to 1), q = clamp(round(w / s) + zp, 0, 255), value (q - zp) s; gradient
    identity."""
    with torch.no_grad():
        maxabs = w.abs().amax()
        s = ((2.0 * maxabs).double() / TABLE_LEVELS).float()
        tiny = s < torch.finfo(torch.float32).tiny
        s = _tiny_to_one(s)
        zp = torch.where(tiny, torch.zeros_like(s), torch.full_like(s, TABLE_ZP))
        q = torch.clamp(torch.round(w / s) + zp, 0.0, 255.0)
        deq = (q - zp) * s
    return deq + (w - w.detach())


class FakeQuantLinear(torch.nn.Module):
    """F.linear(fq_act(x), fq_weight_s7(W), b); holds the Linear's own weight and bias."""

    def __init__(self, linear, state):
        super().__init__()
        self.weight = linear.weight
        self.bias = linear.bias
        self.in_features, self.out_features = linear.in_features, linear.out_features
        object.__setattr__(self, "_orig", linear)
        object.__setattr__(self, "_state", state)

    def forward(self, x):
        if not self._state.on:
            return F.linear(x, self.weight, self.bias)
        return F.linear(fq_act(x, self._state.seq_mask(x)), fq_weight_s7(self.weight), self.bias)


class FakeQuantEmbedding(torch.nn.Module):
    """F.embedding over fq_table_u8(table); holds the Embedding's own weight."""

    def __init__(self, emb, state):
        super().__init__()
        self.weight = emb.weight
        self.padding_idx = emb.padding_idx
        self.num_embeddings, self.embedding_dim = emb.num_embeddings, emb.embedding_dim
        object.__setattr__(self, "_orig", emb)
        object.__setattr__(self, "_state", state)

    def forward(self, ids):
        w = fq_table_u8(self.weight) if self._state.on else self.weight
        return F.embedding(ids, w, self.padding_idx)


def wrap(model):
    """Install the fake quantisers on a NomicBertModel in place; returns it."""
    if getattr(model, "_qat_state", None) is not None:
        raise RuntimeError("qat_cre: model is already wrapped")
    if any(isinstance(m, (FakeQuantLinear, FakeQuantEmbedding, Q.FakeQuantLinear, Q.FakeQuantEmbedding))
           for m in model.modules()):
        raise RuntimeError("qat_cre: model already holds fake-quant modules")
    lin, tables = targets(model)
    for p in lin:
        if not isinstance(Q._get(model, p), torch.nn.Linear):
            raise RuntimeError(f"qat_cre: {p} is not a Linear")
    for p in tables:
        if not isinstance(Q._get(model, p), torch.nn.Embedding):
            raise RuntimeError(f"qat_cre: {p} is not an Embedding")
    st = Q._State()
    for p in lin:
        Q._set(model, p, FakeQuantLinear(Q._get(model, p), st))
    for p in tables:
        Q._set(model, p, FakeQuantEmbedding(Q._get(model, p), st))

    saved = []

    def pre(module, args, kwargs):
        saved.append(st.mask)
        if kwargs.get("attention_mask") is not None:
            st.mask = kwargs["attention_mask"]

    def post(module, args, kwargs, output):
        st.mask = saved.pop() if saved else None

    hooks = [model.register_forward_pre_hook(pre, with_kwargs=True),
             model.register_forward_hook(post, with_kwargs=True, always_call=True)]
    object.__setattr__(model, "_qat_state", st)
    object.__setattr__(model, "_qat_hooks", hooks)
    return model


def unwrap(model):
    """Remove what wrap installed; the model is the plain one again (same Parameters)."""
    if getattr(model, "_qat_state", None) is None:
        return model
    for h in model._qat_hooks:
        h.remove()
    lin, tables = targets(model)
    for p in lin + tables:
        Q._set(model, p, Q._get(model, p)._orig)
    object.__delattr__(model, "_qat_state")
    object.__delattr__(model, "_qat_hooks")
    return model
