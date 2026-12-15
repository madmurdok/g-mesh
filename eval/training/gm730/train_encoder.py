#!/usr/bin/env python3
"""Routes J and R3: fine-tune jina-v2-base-code (full or LoRA) or the gte-small
student (docs/design/GM-730-gpu-training-routes.md, sections 1.2, 1.3, 2, 6 S4
and 9.1 M7/M9).

Vectors: mean pooling over the last hidden state, L2-normalised; queries
truncated to --max-len-query, node structured texts to --max-len-doc.

--model cre (GM-737, docs/design/GM-737-cre-finetune.md, sections 3 and 5): CodeRankEmbed
(NomicBert, its pinned remote code run after gm703's sha256 check). Vectors are the [CLS]
position's hidden state, L2-normalised, in training, dev, the ORT dev eval and C-P; every
query text (train, dev, absent rows) starts with gm703's QUERY_PREFIX, added once when the
data is loaded, docs never do. --grad-checkpoint wraps NomicBert's encoder.layers.

Loss per batch of --batch train queries:
    InfoNCE(query; its gold positive, --docs-per-query - 1 GM-456 hard negatives,
            every other in-batch query's docs) at temperature --tau
    + alpha * KL(softmax(teacher / tau_t) || softmax(cos / tau)) over the query's
      window (RR-T gte-mb scores, $GM730_TEACHER), for queries that have a window.
A column that is one of the query's positives counts as a positive (multi-positive
log-sum-exp); its answersAlso columns are left out of its softmax (gm436 R1).
The hard negatives of a query in an epoch are drawn with the generator
(seed, epoch, query index); batches are length-bucketed (trainlib.bucketed_batches)
and every forward runs in length-sorted chunks. AdamW, 5% linear warmup, linear
decay; --bf16 autocasts the training forward (dev vectors are fp32).

--mode lora: peft LoRA of rank --rank on --lora-targets (module names),
lora_alpha = 2 * rank, no dropout; only the adapters train and are checkpointed.
jina's default targets are its six Linear names; --model cre needs --lora-targets given
explicitly, a subset of NomicBert's CRE_LORA_TARGETS (jina's names match nothing there).
A final run's export merges the adapters (merge_and_unload) before the weights, the ONNX
and C-P, and its weights/model.safetensors then holds every parameter of the merged
model, as a full fine-tune's does.

--grad-checkpoint: non-reentrant activation checkpointing of every encoder layer
(grad_checkpoint): a training forward keeps only each layer's input and the layer is
recomputed in backward, so a step's activation memory no longer grows with ~12 layers
of saved tensors per doc (route J's teacher steps: ~970 docs, up to 58k padded tokens). Same
loss and gradients (RNG state preserved); slower step. Not part of the config.

Dev: every dev query ranked against every node of its repo (texts.jsonl order,
ties to the earlier node; gm436 dev_metric.repo_eval) by torch fp32 vectors;
epoch 0 is the untrained model (the base row); best epoch by dev MRR, epoch 0
included.

--control shuffled: train labels deranged across targets (gm436
data.shuffle_pairs, seed: positives, answersAlso and hard negatives of another
target; that target is the gold doc) and the teacher scores permuted within each
window.

Outputs in --out: result.json (freeze.py's format), train.json, checkpoint.pt
(GM-457 contract, trainlib). --stage final also: the best epoch's weights (LoRA
merged) exported to onnx-fp32/; for jina onnx-int8/ (export.quantize "jina");
export.json with C-P (torch vs fp32 ONNX, 1,000 dev node texts) and, for jina,
C-P2 (dev MRR of the int8 ONNX on the CPU vs the fp32 torch dev MRR, against the
base's own fp32-vs-int8 gap + 0.01). For cre (Q0): onnx-fp32/ is gm703's export
(rotary tables pre-built) with an EXPORT.json that gm736/recipe.py --fp32-dir accepts;
onnx-int8/ is gm736's R1 (smoothing alpha Q0_ALPHA, weights Q0_WEIGHTS, calibrated on
gm736/calib_sample.jsonl) through recipe.py --export; C-P2 is computed the same way (the
base through the same export and R1) but is a signal only: the exit status follows C-P
alone. weights/model.safetensors holds the exported (best) parameters for a QAT start.

GM-738 absent term (docs/design/GM-738-absent-negatives.md, sections 2 and 2.4; every
flag off by default, and then the step, the config sha256 and result.json are J's):
--absent-dir DIR (train.jsonl, dev.jsonl, manifest.json of absent.py; sha256s checked)
loads absent rows: a query text, its repo Y and Y's nodes judged not to answer it.
With --absent-weight lambda > 0 each step adds --absent-per-step A rows (a per-epoch
permutation from the generator (seed, epoch, 2), A consecutive rows per step) with
--absent-docs k of their candidates each (generator (seed, epoch, 1, row index)), in
forwards of their own, so the positive batch, its hard negatives and their vectors are
exactly J's. With s_abs(a) = max cos(a, a's own candidates) and s_pos(q) = cos(q, gold):
    + lambda * mean over same-language (a, q) pairs of softplus((s_abs - s_pos) / tau_p) * tau_p
(tau_p = --absent-tau; no pair, no term). lambda 0 forwards no absent row.
Dev, per epoch: per language the floor is shipped_floor_rates.fit_floor at 3% over the
top cosine of the dev positives whose top hit is right; CW-absent = share of dev absent
rows whose max cosine over all dev nodes of their own repo clears it (`cwAbsent`, pooled
= mean of the languages). --select absent: among epochs >= 1 with dev MRR >= ref -
--mrr-band (ref = --mrr-ref, else the run's best epoch >= 1 MRR) the lowest pooled
CW-absent, ties to the higher MRR, then the earlier epoch; --select mrr is J's rule.
A final stage with --select absent needs --mrr-ref (the epoch is then chosen online).

--model cre --stage final: the S2 probe's job ETA also counts the time outside the training
steps: this process's elapsed time, the load and epoch-0 dev time again for each later step
of the job, --epochs dev evaluations at the epoch-0 dev time and --export-minutes (the CPU
export, C-P and Q0 of one step) for this step and each later one.

GM-761 name rows (docs/design/GM-761-round2.md, section 4; off by default, and then the
config sha256 is the one before them): --names-dir DIR (train.jsonl, dev.jsonl,
manifest.json of gm761/names.py; sha256s checked). Train rows (a bare name, the nodes
carrying it as positives, mechanical hard negatives) get the query prefix and join the
train queries; under --control shuffled their labels are deranged among the name rows by
the same gm436 data.shuffle_pairs. Dev rows stay apart (`names_dev`): each epoch's dev
eval ranks them over the dev nodes of their own repo, recorded as nameMrr / nameTop1 in the
history; the NL dev MRR is over the NL dev queries alone. --select name: among epochs >= 1
with dev MRR >= --mrr-ref - --mrr-band the highest nameMrr, ties to the higher MRR, then
the earlier epoch (trainlib.select_epoch "name"); needs --names-dir and --mrr-ref, chosen
online like --select absent, with the best-MRR epoch as the fallback when none is in the band.

--stage qat (--model cre only; GM-737 section 5, Q3): quantization-aware self-distillation of
a fine-tuned CRE. The trainable parameters of --init-weights (a final run's
weights/model.safetensors; $VARs expanded) are loaded after their trainlib.params_sha256 is
checked against --init-sha256. The texts are every GM-456 train node's structured text (at
--max-len-doc) and every train query with the prefix (at --max-len-query); their fp32 CLS
vectors under the loaded weights (the teacher) are computed once per process, before the
fake quantisers are installed. The student is the same model wrapped by qat_cre (s7
emulation, STE) and trained in eval mode (no dropout, so at step 0 with the quantisers
bypassed it is the teacher), fp32, for --steps steps of --batch texts (length-bucketed
passes, generator (seed, pass)), AdamW, linear warmup and decay:
    loss = mean(1 - cos(student CLS, teacher CLS)) + QAT_MSE_WEIGHT * MSE(student CLS, teacher CLS)
The last parameters are exported as a final's Q0 without the int8: weights/, onnx-fp32/ with
EXPORT.json, C-P; export.json and train.json, no result.json. The S2 probe adds the process's
elapsed time and --export-minutes to the job ETA.

usage: train_encoder.py --model jina|gte-small|cre --stage grid|final --lr X --tau X --alpha X --out DIR
                        [--mode full|lora --rank R --lora-targets a,b] [--control shuffled]
                        [--grad-checkpoint] [--absent-dir DIR --absent-weight L --select absent]
                        [--names-dir DIR --select name --mrr-ref X] [options]
       train_encoder.py --model cre --stage qat --init-weights F --init-sha256 H --steps N --lr X --out DIR [options]
"""

import argparse
import json
import os
import shutil
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import trainlib as L  # noqa: E402

D, DM = L.D, L.DM
# --model -> (route, snapshot, export.py model key)
MODELS = {"jina": ("jina", "jina", "jina"), "gte-small": ("gte", "gte-small", "gte"), "cre": ("cre", "cre", "cre")}
PARITY_N = 1000
CP2_MARGIN = 0.01
# cre's Q0 int8: GM-736's R1 recipe as shipped for the base model
Q0_ALPHA = 0.7
Q0_WEIGHTS = "s7"
# --stage qat: weight of the MSE term next to 1 - cos
QAT_MSE_WEIGHT = 0.1
# argparse dests of --stage qat, dropped from other stages' args so their config is unchanged
QAT_ARGS = ("init_weights", "init_sha256", "steps", "export_minutes")
# --mode lora targets: jina's six Linear names (the default) and NomicBert's five (cre, given explicitly)
JINA_LORA_TARGETS = "query,key,value,dense,up_gated_layer,down_layer"
CRE_LORA_TARGETS = ("Wqkv", "out_proj", "fc11", "fc12", "fc2")


def pooling_of(model_name):
    """"cls" or "mean": how the vectors of --model `model_name` are pooled."""
    return L.export_module().pooling(MODELS[model_name][2])


def query_prefix(model_name):
    """The text every query of --model `model_name` starts with; "" for all but cre."""
    if MODELS[model_name][2] != "cre":
        return ""
    return L.export_module().cre_module().QUERY_PREFIX


def load_model(model_name, a, device):
    X = L.export_module()
    _, snap, key = MODELS[model_name]
    m = X.load_torch(key, L.S.path_of(snap))
    if a.mode == "lora":
        from peft import LoraConfig, get_peft_model
        cfg = LoraConfig(r=a.rank, lora_alpha=2 * a.rank, lora_dropout=0.0, bias="none",
                         target_modules=lora_targets(a))
        m = get_peft_model(m, cfg)
    return m.to(device)


def lora_targets(a):
    return [t for t in a.lora_targets.split(",") if t]


def encoder_layers(model):
    """The transformer blocks of a BertModel / JinaBertModel (encoder.layer) or a NomicBertModel
    (encoder.layers), LoRA-wrapped or not."""
    base = model.get_base_model() if hasattr(model, "get_base_model") else model
    enc = base.encoder
    return list(enc.layer if hasattr(enc, "layer") else enc.layers)


def grad_checkpoint(model, on=True):
    """Turn per-layer activation checkpointing on (or off) by overriding each encoder
    layer's forward on the instance, so module names and state_dict keys are unchanged.
    Only a forward in training mode with grad enabled checkpoints; dev eval and the ONNX
    export run the plain layer. torch.utils.checkpoint with use_reentrant=False: inputs
    need not require grad (LoRA, frozen embeddings), autocast and the RNG state are
    replayed in the recompute. Not transformers' gradient_checkpointing_enable: jina's
    remote code has the old _set_gradient_checkpointing(module, value) signature, for
    which transformers 4.48 drops gradient_checkpointing_kwargs and the remote encoder
    calls the reentrant checkpoint (no gradient to LoRA adapters behind frozen inputs)."""
    import torch
    from torch.utils.checkpoint import checkpoint
    for layer in encoder_layers(model):
        layer.__dict__.pop("forward", None)
        if not on:
            continue

        def forward(*args, _f=layer.forward, _m=layer, **kwargs):
            if _m.training and torch.is_grad_enabled():
                return checkpoint(_f, *args, use_reentrant=False, **kwargs)
            return _f(*args, **kwargs)
        layer.forward = forward


def embed_fn(model, autocast, pooling="mean"):
    """feed -> L2-normalised vectors: the masked mean of the last hidden state, or with
    pooling "cls" its first ([CLS]) position."""
    import torch
    import torch.nn.functional as F

    def f(feed):
        with autocast:
            h = model(input_ids=feed["input_ids"], attention_mask=feed["attention_mask"]).last_hidden_state
        h = h.float()
        if pooling == "cls":
            return F.normalize(h[:, 0], dim=-1)
        m = feed["attention_mask"].unsqueeze(-1).to(h.dtype)
        return F.normalize((h * m).sum(1) / m.sum(1).clamp_min(1.0), dim=-1)
    return f


class Data:
    def __init__(self, a):
        vdir = L.gm456_version_dir()
        train_repos = set(a.train_repos) if a.train_repos else None
        dev_repos = set(a.dev_repos) if a.dev_repos else None
        self.train_q = L.subset_by_repo(D.load_queries(vdir, "train"), train_repos, a.max_train_queries)
        self.dev_q = L.subset_by_repo(D.load_queries(vdir, "dev"), dev_repos, a.max_dev_queries)
        if a.control == "shuffled":
            self.train_q = D.shuffle_pairs(self.train_q, a.seed)
        tw, _, _ = L.load_split("train")
        self.texts = {t["key"]: t["structured"] for split in ("train", "dev") for t in L.texts_in_order(split)}
        self.dev_nodes = [t for t in L.texts_in_order("dev") if dev_repos is None or t["repo"] in dev_repos]
        self.windows = {}
        if a.alpha > 0:
            teacher = L.load_teacher("train", tw, permute_seed=a.seed if a.control == "shuffled" else None)
            want = {q["id"] for q in self.train_q}
            self.windows = {w["id"]: (w["keys"], teacher[w["id"]]) for w in tw if w["id"] in want}
        self.dropped = {"noGoldText": 0, "negativesWithoutText": 0}
        keep = []
        for q in self.train_q:
            gold = q.get("labelsOf", q["target"])
            if gold not in self.texts:
                self.dropped["noGoldText"] += 1
                continue
            n0 = len(q["negatives"])
            q = dict(q, gold=gold, negatives=[k for k in q["negatives"] if k in self.texts])
            self.dropped["negativesWithoutText"] += n0 - len(q["negatives"])
            keep.append(q)
        self.train_q = keep
        if not self.train_q or not self.dev_q:
            raise SystemExit("no train or dev queries left")
        self.query_prefix = query_prefix(a.model)
        if self.query_prefix:
            self.train_q = [dict(q, text=self.query_prefix + q["text"]) for q in self.train_q]
            self.dev_q = [dict(q, text=self.query_prefix + q["text"]) for q in self.dev_q]
        self.absent_train, self.absent_dev, self.absent_info = [], [], None
        if a.absent_dir:
            self.load_absent(a)
        self.names_dev, self.names_info = [], None
        if getattr(a, "names_dir", None):
            self.load_names(a)

    def load_names(self, a):
        """Name rows of --names-dir: files checked against manifest.json's sha256s; rows
        prefixed like the NL queries. Train rows (labels deranged among themselves under
        --control shuffled) are appended to train_q after the same text checks; dev rows
        go to names_dev, kept only for repos with dev nodes. train_q's NL rows and dev_q
        are unchanged."""
        root = absent_path(a.names_dir, "--names-dir")
        man = json.loads((root / "manifest.json").read_text())
        rows = {}
        for split in ("train", "dev"):
            f = root / f"{split}.jsonl"
            want = man["files"][f.name]
            got = L.S.sha256_file(f)
            if got != want:
                raise SystemExit(f"{f}: sha256 {got} != manifest.json's {want}")
            rows[split] = [{"id": r["id"], "split": r["split"], "repo": r["repo"], "language": r["language"],
                            "target": r["target"], "text": r["text"], "positives": list(r["positives"]),
                            "answersAlso": list(r.get("answersAlso") or []),
                            "negatives": [n["key"] for n in r.get("negatives") or []]} for r in L.read_jsonl(f)]
        train_repos = set(a.train_repos) if a.train_repos else None
        train = L.subset_by_repo(rows["train"], train_repos)
        if a.control == "shuffled":
            train = D.shuffle_pairs(train, a.seed)
        dropped = {"noGoldText": 0, "negativesWithoutText": 0, "devRowsWithoutNodes": 0}
        added = []
        for q in train:
            gold = q.get("labelsOf", q["target"])
            if gold not in self.texts:
                dropped["noGoldText"] += 1
                continue
            n0 = len(q["negatives"])
            q = dict(q, gold=gold, text=self.query_prefix + q["text"],
                     negatives=[k for k in q["negatives"] if k in self.texts])
            dropped["negativesWithoutText"] += n0 - len(q["negatives"])
            added.append(q)
        if not added:
            raise SystemExit(f"{root}: no train name rows left")
        self.train_q = self.train_q + added
        dev_repos = {t["repo"] for t in self.dev_nodes}
        for q in rows["dev"]:
            if q["repo"] not in dev_repos:
                dropped["devRowsWithoutNodes"] += 1
                continue
            self.names_dev.append(dict(q, text=self.query_prefix + q["text"]))
        if not self.names_dev:
            raise SystemExit(f"{root}: no dev name rows left")
        self.names_info = {"manifestSha256": L.S.sha256_file(root / "manifest.json"),
                           "train": len(added), "dev": len(self.names_dev), "dropped": dropped}

    def load_absent(self, a):
        """Absent rows of --absent-dir: files checked against manifest.json's sha256s; train
        candidates without a text dropped (a row left with none is dropped); dev rows kept
        only for repos with dev nodes (subset runs)."""
        root = absent_path(a.absent_dir, "--absent-dir")
        man = json.loads((root / "manifest.json").read_text())
        rows = {}
        for split in ("train", "dev"):
            f = root / f"{split}.jsonl"
            want = man["files"][f.name]
            got = L.S.sha256_file(f)
            if got != want:
                raise SystemExit(f"{f}: sha256 {got} != manifest.json's {want}")
            rows[split] = L.read_jsonl(f)
        dropped = {"candidatesWithoutText": 0, "trainRowsWithoutCandidates": 0, "devRowsWithoutNodes": 0}
        for r in rows["train"]:
            keys = [c["key"] for c in r["negatives"]]
            cands = [k for k in keys if k in self.texts]
            dropped["candidatesWithoutText"] += len(keys) - len(cands)
            if not cands:
                dropped["trainRowsWithoutCandidates"] += 1
                continue
            self.absent_train.append({"id": r["id"], "repo": r["repo"], "language": r["language"],
                                      "text": self.query_prefix + r["text"], "candidates": cands})
        dev_repos = {t["repo"] for t in self.dev_nodes}
        for r in rows["dev"]:
            if r["repo"] not in dev_repos:
                dropped["devRowsWithoutNodes"] += 1
                continue
            self.absent_dev.append({"id": r["id"], "repo": r["repo"], "language": r["language"],
                                    "text": self.query_prefix + r["text"], "cluster": r["target"]})
        if a.absent_weight > 0 and not self.absent_train:
            raise SystemExit(f"{root}: no train absent rows left")
        self.absent_info = {"manifestSha256": L.S.sha256_file(root / "manifest.json"),
                            "train": len(self.absent_train), "dev": len(self.absent_dev), "dropped": dropped}

    def sample_negatives(self, qi, q, k, seed, epoch):
        return sample_keys(q["negatives"], k, [seed, epoch, qi])

    def sample_absent_docs(self, ai, row, k, seed, epoch):
        return sample_keys(row["candidates"], k, [seed, epoch, 1, ai])

    def absent_batch(self, step, epoch, a):
        """[(row index, row)] of a step: rows step*A .. step*A + A - 1 (mod n) of the epoch's
        permutation from the generator (seed, epoch, 2)."""
        n = len(self.absent_train)
        perm = np.random.default_rng([a.seed, epoch, 2]).permutation(n)
        idx = [int(perm[(step * a.absent_per_step + j) % n]) for j in range(min(a.absent_per_step, n))]
        return [(i, self.absent_train[i]) for i in idx]


def absent_path(arg, flag="--absent-dir"):
    """A data directory flag's value with `~` and `$VAR` expanded; the config keeps the
    unexpanded text."""
    import os
    p = os.path.expandvars(os.path.expanduser(arg))
    if "$" in p:
        raise SystemExit(f"{flag} {arg}: an environment variable is not set")
    return Path(p)


def sample_keys(keys, k, gen):
    """k of `keys` (all when there are no more), drawn without replacement by the generator
    `gen`, in their stored order."""
    if len(keys) <= k:
        return list(keys)
    rng = np.random.default_rng(gen)
    return [keys[i] for i in sorted(rng.choice(len(keys), size=k, replace=False).tolist())]


def batch_columns(batch_q, docs):
    """Columns (unique doc keys of the batch, first-seen order) and the pos / valid masks
    (gm436 data.batch_columns semantics) for queries whose docs are `docs[i]`."""
    cols, col = [], {}
    for ds in docs:
        for k in ds:
            if k not in col:
                col[k] = len(cols)
                cols.append(k)
    pos = np.zeros((len(batch_q), len(cols)), bool)
    valid = np.ones((len(batch_q), len(cols)), bool)
    for i, q in enumerate(batch_q):
        p = set(q["positives"]) | {q["gold"]}
        for k in q["answersAlso"]:
            if k in col and k not in p:
                valid[i, col[k]] = False
        for k in p:
            if k in col:
                pos[i, col[k]] = True
    return cols, pos, valid


def train_step(model, opt, sched, toks, data, idx, epoch, device, a, autocast, step=0):
    import torch
    import torch.nn.functional as F
    qtok, dtok = toks
    batch = [data.train_q[i] for i in idx]
    docs = [[q["gold"]] + data.sample_negatives(int(i), q, a.docs_per_query - 1, a.seed, epoch) for i, q in zip(idx, batch)]
    cols, pos, valid = batch_columns(batch, docs)
    keys = list(cols)
    seen = set(keys)
    wins = []
    for q in batch:
        w = data.windows.get(q["id"]) if a.alpha > 0 else None
        wins.append(w)
        if w:
            for k in w[0]:
                if k not in seen:
                    seen.add(k)
                    keys.append(k)
    at = {k: j for j, k in enumerate(keys)}
    f = embed_fn(model, autocast, pooling_of(a.model))
    qv = L.forward_sorted(f, qtok.encode_batch([q["text"] for q in batch]), a.fwd_batch, L.pad_id(qtok), device)
    dv = L.forward_sorted(f, dtok.encode_batch([data.texts[k] for k in keys]), a.fwd_batch, L.pad_id(dtok), device)
    logits = qv @ dv[:len(cols)].T / a.tau
    pos_t, valid_t = torch.from_numpy(pos).to(device), torch.from_numpy(valid).to(device)
    ninf = logits.new_tensor(float("-inf"))
    nce = (torch.logsumexp(torch.where(valid_t, logits, ninf), 1) - torch.logsumexp(torch.where(pos_t, logits, ninf), 1)).mean()
    loss = nce
    kl_val = None
    if a.alpha > 0:
        kls = []
        for i, w in enumerate(wins):
            if not w:
                continue
            wk, t = w
            s = qv[i] @ dv[[at[k] for k in wk]].T / a.tau
            p_t = F.softmax(torch.from_numpy(np.asarray(t, np.float32)).to(device) / a.tau_t, 0)
            kls.append((p_t * (torch.log(p_t.clamp_min(1e-30)) - F.log_softmax(s, 0))).sum())
        if kls:
            kl = torch.stack(kls).mean()
            loss = loss + a.alpha * kl
            kl_val = float(kl)
    abs_val, abs_docs = None, 0
    if a.absent_weight > 0:
        rows = data.absent_batch(step, epoch, a)
        adocs = [data.sample_absent_docs(ai, r, a.absent_docs, a.seed, epoch) for ai, r in rows]
        av = L.forward_sorted(f, qtok.encode_batch([r["text"] for _, r in rows]), a.fwd_batch, L.pad_id(qtok), device)
        flat = [k for ds in adocs for k in ds]
        adv = L.forward_sorted(f, dtok.encode_batch([data.texts[k] for k in flat]), a.fwd_batch, L.pad_id(dtok), device)
        s_abs = absent_scores(av, adv, [len(ds) for ds in adocs])
        gold = torch.tensor([cols.index(q["gold"]) for q in batch], device=device)
        s_pos = (qv * dv[gold]).sum(1)
        term = absent_term(s_abs, s_pos, [r["language"] for _, r in rows], [q["language"] for q in batch], a.absent_tau)
        loss = loss + a.absent_weight * term
        abs_val, abs_docs = float(term), len(flat)
    opt.zero_grad(set_to_none=True)
    loss.backward()
    opt.step()
    sched.step()
    out = {"loss": float(loss), "nce": float(nce), "kl": kl_val, "docs": len(keys)}
    if a.absent_weight > 0:
        out.update({"abs": abs_val, "absDocs": abs_docs})
    return out


def absent_scores(av, adv, sizes):
    """s_abs per absent row: the max cosine of row j's vector av[j] over its own documents,
    the j-th consecutive block of `sizes[j]` rows of adv."""
    import torch
    out, at = [], 0
    for j, n in enumerate(sizes):
        out.append((adv[at:at + n] @ av[j]).max())
        at += n
    return torch.stack(out)


def absent_term(s_abs, s_pos, lang_abs, lang_pos, tau_p):
    """Mean over the same-language (absent a, positive q) pairs of
    softplus((s_abs[a] - s_pos[q]) / tau_p) * tau_p; 0 when no pair shares a language."""
    import torch
    import torch.nn.functional as F
    mask = torch.tensor([[la == lq for lq in lang_pos] for la in lang_abs], device=s_abs.device)
    if not bool(mask.any()):
        return s_abs.sum() * 0.0
    v = F.softplus((s_abs[:, None] - s_pos[None, :]) / tau_p) * tau_p
    return v[mask].mean()


def embed_all(fn_feed, tok, texts, chunk, device):
    """(n, d) float64 vectors of texts via fn_feed(feed) in length-sorted chunks."""
    import torch
    with torch.no_grad():
        v = L.forward_sorted(fn_feed, tok.encode_batch(list(texts)), chunk, L.pad_id(tok), device)
    return v.double().cpu().numpy()


def dev_rank(qmat, nmat, data):
    nrows = [{"repo": t["repo"], "key": t["key"]} for t in data.dev_nodes]
    qrows = [{"key": q["id"]} for q in data.dev_q]
    ev, missing = DM.repo_eval(None, data.dev_q, qrows, qmat, nrows, nmat)
    if missing:
        raise SystemExit(f"{len(missing)} dev queries without vectors")
    return ev


def dev_eval(model, toks, data, device, a, absent=False):
    """Dev ranks; with `absent`, (ranks, dev_absent's CW-absent) and the absent rows embedded too."""
    ev, cw, _ = dev_eval_all(model, toks, data, device, a, absent=absent, names=False)
    return (ev, cw) if absent else ev


def dev_eval_all(model, toks, data, device, a, absent=False, names=False):
    """(NL dev ranks, dev CW-absent or None, dev name metrics or None) from one embedding
    of the dev nodes; the absent and name rows are embedded only when asked."""
    import contextlib
    model.eval()
    f = embed_fn(model, contextlib.nullcontext(), pooling_of(a.model))
    qmat = embed_all(f, toks[0], [q["text"] for q in data.dev_q], a.eval_batch, device)
    nmat = embed_all(f, toks[1], [t["structured"] for t in data.dev_nodes], a.eval_batch, device)
    amat = embed_all(f, toks[0], [r["text"] for r in data.absent_dev], a.eval_batch, device) if absent else None
    mmat = embed_all(f, toks[0], [r["text"] for r in data.names_dev], a.eval_batch, device) if names else None
    model.train()
    ev = dev_rank(qmat, nmat, data)
    cw = dev_absent(qmat, nmat, amat, ev, data) if absent else None
    return ev, cw, (dev_names(mmat, nmat, data) if names else None)


def dev_names(mmat, nmat, data):
    """{nameMrr, nameTop1, nameN} of the dev name rows, each ranked over the dev nodes of
    its own repo (ties to the earlier node, as dev_rank)."""
    nrows = [{"repo": t["repo"], "key": t["key"]} for t in data.dev_nodes]
    ev, missing = DM.repo_eval(None, data.names_dev, [{"key": r["id"]} for r in data.names_dev], mmat, nrows, nmat)
    if missing:
        raise SystemExit(f"{len(missing)} dev name rows without vectors")
    ranks = np.asarray([r for *_, r in ev], float)
    return {"nameMrr": L.summarize(ev)["mrr"], "nameTop1": float((ranks == 1).mean()) if len(ranks) else 0.0,
            "nameN": len(ev)}


def dev_absent(qmat, nmat, amat, ev, data):
    """trainlib.cw_absent of the dev set: a positive's top cosine and an absent row's max
    cosine are taken over the dev nodes of its own repo only."""
    by_repo = {}
    for j, t in enumerate(data.dev_nodes):
        by_repo.setdefault(t["repo"], []).append(j)
    rank = {qid: r for qid, _, r in ev}
    pos = []
    for i, q in enumerate(data.dev_q):
        cols = by_repo.get(q["repo"])
        if cols:
            pos.append((q["language"], float((nmat[cols] @ qmat[i]).max()), rank.get(q["id"]) == 1))
    rows = [(r["id"], r["cluster"], r["language"], float((nmat[by_repo[r["repo"]]] @ amat[i]).max()))
            for i, r in enumerate(data.absent_dev)]
    return L.cw_absent(pos, rows)


def ort_dev_eval(onnx_path, toks, data, a):
    """Dev evals of an exported ONNX on the CPU (ORT), pooled as the torch path."""
    import torch
    X = L.export_module()
    sess = X.ort_session(onnx_path)
    names = [i.name for i in sess.get_inputs()]

    def f(feed):
        np_feed = {k: v.cpu().numpy() for k, v in feed.items()}
        if "token_type_ids" in names:
            np_feed["token_type_ids"] = np.zeros_like(np_feed["input_ids"])
        h = sess.run(None, {k: np_feed[k] for k in names})[0]
        v = X.pool(h, np_feed["attention_mask"], pooling_of(a.model))
        return torch.from_numpy(v / np.linalg.norm(v, axis=1, keepdims=True))
    cpu = torch.device("cpu")
    qmat = embed_all(f, toks[0], [q["text"] for q in data.dev_q], a.eval_batch, cpu)
    nmat = embed_all(f, toks[1], [t["structured"] for t in data.dev_nodes], a.eval_batch, cpu)
    return dev_rank(qmat, nmat, data)


def recipe_module():
    """eval/embedding/gm736/recipe.py (GM-736's CRE int8 recipe), loaded by path. Importing it
    puts gm703/ and gm736/ first on sys.path."""
    import importlib.util
    name = "gm736_recipe"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, HERE.parents[1] / "embedding" / "gm736" / "recipe.py")
        mod = importlib.util.module_from_spec(spec)
        sys.modules[name] = mod
        spec.loader.exec_module(mod)
    return sys.modules[name]


def save_weights(model, out):
    """out/weights/model.safetensors: the model's trainable parameters (all of them for a full
    fine-tune). paramsSha256 is trainlib.params_sha256 of the same tensors, so it equals
    train.json's bestParamsSha256 when the best params are loaded."""
    from safetensors.torch import save_file
    sd = L.trainable_state(model)
    d = out / "weights"
    shutil.rmtree(d, ignore_errors=True)
    d.mkdir(parents=True)
    f = d / "model.safetensors"
    save_file({k: v.contiguous() for k, v in sd.items()}, str(f))
    return {"file": f"{d.name}/{f.name}", "sha256": L.S.sha256_file(f), "bytes": f.stat().st_size,
            "paramsSha256": L.params_sha256(sd)}


def write_cre_export_json(fp32_dir, snap, weights_sha, extra=None):
    """fp32_dir/EXPORT.json in gm703's layout (the record gm736/recipe.py --export merges);
    model_safetensors_sha256 is the safetensors the ONNX was exported from."""
    X = L.export_module()
    E = X.cre_module()
    onnx = fp32_dir / "model.onnx"
    rec = {"repo": E.REPO, "revision": E.REVISION, "code_sha256": E.CODE_SHA256,
           "base_model_safetensors_sha256": L.S.sha256_file(snap / "model.safetensors"),
           "model_safetensors_sha256": weights_sha, "tokenizer_sha256": L.S.sha256_file(fp32_dir / "tokenizer.json"),
           "versions": E.versions(), "opset": E.OPSET, "rotary_positions": E.ROTARY_POSITIONS,
           "inputs": E.INPUT_NAMES, "output": E.OUTPUT_NAME, "pooling": "cls", "query_prefix": E.QUERY_PREFIX,
           "precision": "fp32", "model_onnx_sha256": X.sha256_file(onnx), "model_onnx_bytes": onnx.stat().st_size,
           **(extra or {})}
    E.write_export_json(fp32_dir, rec)
    return X.sha256_file(fp32_dir / "EXPORT.json")


def r1_int8(fp32_dir, dst, work):
    """GM-736's R1 int8 of fp32_dir (model.onnx, tokenizer.json, EXPORT.json) into dst through
    recipe.py --export at Q0_ALPHA / Q0_WEIGHTS, the absmax calibrated on its default
    calib_sample.jsonl. Returns dst's EXPORT.json record."""
    R = recipe_module()
    models = work / "models"
    rc = R.main(["--export", "--alpha", str(Q0_ALPHA), "--weights", Q0_WEIGHTS, "--fp32-dir", str(fp32_dir),
                 "--models", str(models), "--work", str(work)])
    if rc != 0:
        raise SystemExit(f"gm736 recipe.py --export on {fp32_dir}: exit {rc}")
    shutil.rmtree(dst, ignore_errors=True)
    shutil.move(str(R.model_dir(models, Q0_WEIGHTS)), str(dst))
    return json.loads((dst / "EXPORT.json").read_text())


def q0_cre(model_sha, base_mrr, best_mrr, toks, data, a, out, snap, fp32_dir):
    """Q0 of a cre final: R1 int8 of the export (onnx-int8/) and C-P2 against the base's own
    fp32 -> R1 int8 gap (the base exported and quantised through the same path)."""
    X = L.export_module()
    q_dir = out / "onnx-int8"
    tmp = out / "_q0_tmp"
    shutil.rmtree(tmp, ignore_errors=True)
    try:
        rec = r1_int8(fp32_dir, q_dir, tmp / "work")
        base_fp32 = tmp / "base-fp32"
        X.export_dir(X.load_torch("cre", snap), "cre", base_fp32, snap)
        write_cre_export_json(base_fp32, snap, L.S.sha256_file(snap / "model.safetensors"))
        r1_int8(base_fp32, tmp / "base-int8", tmp / "base-work")
        t = time.monotonic()
        base_int8 = L.summarize(ort_dev_eval(tmp / "base-int8" / "model.onnx", toks, data, a))["mrr"]
        int8 = L.summarize(ort_dev_eval(q_dir / "model.onnx", toks, data, a))["mrr"]
        secs = time.monotonic() - t
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    keep = ("alpha", "weights", "smoothing_sha256", "mul_nodes", "excluded", "calib_sample_sha256",
            "fp32_model_onnx_sha256", "model_onnx_sha256", "model_onnx_bytes")
    files = {f.name: X.sha256_file(f) for f in sorted(q_dir.iterdir()) if f.is_file()}
    gap = base_mrr - base_int8
    floor = best_mrr - (gap + CP2_MARGIN)
    return {"int8": {"dir": q_dir.name, "files": files, "recipe": {k: rec.get(k) for k in keep},
                     "fromModelSha256": model_sha},
            "cp2": {"check": "C-P2", "int8DevMrr": int8, "fp32DevMrr": best_mrr, "baseFp32DevMrr": base_mrr,
                    "baseInt8DevMrr": base_int8, "baseGap": gap, "margin": CP2_MARGIN, "floor": floor,
                    "pass": int8 >= floor, "cpuSeconds": secs, "signalOnly": True}}


def export_final(model, base_mrr, best_mrr, toks, data, a, out):
    """Export the loaded best model; C-P, and for jina int8 + C-P2; for cre the weights, the
    EXPORT.json and Q0 (R1 int8 + C-P2, not gating)."""
    X = L.export_module()
    _, snap_name, key = MODELS[a.model]
    snap = L.S.path_of(snap_name)
    if a.mode == "lora":
        model = model.merge_and_unload()
        # peft froze the base: every merged parameter is part of the exported weights
        for p in model.parameters():
            p.requires_grad_(True)
    grad_checkpoint(model, on=False)
    model.eval()
    weights = save_weights(model, out) if key == "cre" else None
    fp32_dir = out / "onnx-fp32"
    shutil.rmtree(fp32_dir, ignore_errors=True)
    res = {"fp32": {"dir": fp32_dir.name, "files": X.export_dir(model, key, fp32_dir, snap)}}
    if key == "cre":
        res["weights"] = weights
        res["fp32"]["files"]["EXPORT.json"] = write_cre_export_json(
            fp32_dir, snap, weights["sha256"], {"finetune": {"run": out.name, "paramsSha256": weights["paramsSha256"]}})
    texts = [t["structured"] for t in data.dev_nodes][:PARITY_N]
    res["cp"] = X.parity_embed(model, key, fp32_dir / "model.onnx", X.tokenizer(snap, X.PARITY_TOKENS[key]), texts)
    res["bytes"] = {"fp32": (fp32_dir / "model.onnx").stat().st_size}
    ok = res["cp"]["pass"]
    if key == "jina":
        q_dir = out / "onnx-int8"
        shutil.rmtree(q_dir, ignore_errors=True)
        q_sha = X.quantize("jina", fp32_dir / "model.onnx", q_dir / "model.onnx")
        res["int8"] = {"dir": q_dir.name, "files": {"model.onnx": q_sha, **X.copy_tokenizer(snap, q_dir)}}
        res["bytes"]["int8"] = (q_dir / "model.onnx").stat().st_size
        # the base's own fp32 -> int8 gap, measured through the same export + recipe
        tmp = out / "_base_tmp"
        shutil.rmtree(tmp, ignore_errors=True)
        try:
            X.export_dir(X.load_torch(key, snap), key, tmp / "fp32", snap)
            X.quantize("jina", tmp / "fp32" / "model.onnx", tmp / "int8" / "model.onnx")
            t = time.monotonic()
            base_int8 = L.summarize(ort_dev_eval(tmp / "int8" / "model.onnx", toks, data, a))["mrr"]
            int8 = L.summarize(ort_dev_eval(q_dir / "model.onnx", toks, data, a))["mrr"]
            secs = time.monotonic() - t
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
        gap = base_mrr - base_int8
        floor = best_mrr - (gap + CP2_MARGIN)
        res["cp2"] = {"check": "C-P2", "int8DevMrr": int8, "fp32DevMrr": best_mrr, "baseFp32DevMrr": base_mrr,
                      "baseInt8DevMrr": base_int8, "baseGap": gap, "margin": CP2_MARGIN, "floor": floor,
                      "pass": int8 >= floor, "cpuSeconds": secs}
        ok = ok and res["cp2"]["pass"]
    elif key == "cre":
        res.update(q0_cre(weights["sha256"], base_mrr, best_mrr, toks, data, a, out, snap, fp32_dir))
        res["bytes"]["int8"] = (out / res["int8"]["dir"] / "model.onnx").stat().st_size
    L.write_json(out / "export.json", res)
    L.progress(f"{out}: export C-P {res['cp']['maxCosDist']:.3g} -> {'pass' if res['cp']['pass'] else 'FAIL'}"
               + (f"; C-P2 int8 {res['cp2']['int8DevMrr']:.4f} >= {res['cp2']['floor']:.4f} -> "
                  f"{'pass' if res['cp2']['pass'] else 'FAIL'}" if "cp2" in res else "")
               + (" (signal only)" if res.get("cp2", {}).get("signalOnly") else ""))
    return res, ok


def expand_path(arg, flag):
    """A path argument with `~` and `$VAR` expanded (a job passes `$GM737_INIT/...`; the config
    keeps the unexpanded text, so it is the same on the laptop and the instance)."""
    p = os.path.expandvars(os.path.expanduser(arg))
    if "$" in p:
        raise SystemExit(f"{flag} {arg}: an environment variable is not set")
    return Path(p)


def qat_encodings(a, toks):
    """The --stage qat inputs: the train nodes' structured texts (toks[1]) then the train
    queries with the model's prefix (toks[0]), restricted by --train-repos and
    --max-train-queries; (encodings, counts)."""
    repos = set(a.train_repos) if a.train_repos else None
    queries = L.subset_by_repo(D.load_queries(L.gm456_version_dir(), "train"), repos, a.max_train_queries)
    nodes = [t for t in L.texts_in_order("train") if repos is None or t["repo"] in repos]
    if not nodes and not queries:
        raise SystemExit("--stage qat: no train texts")
    prefix = query_prefix(a.model)
    encs = (toks[1].encode_batch([t["structured"] for t in nodes])
            + toks[0].encode_batch([prefix + q["text"] for q in queries]))
    return encs, {"nodes": len(nodes), "queries": len(queries)}


def cls_fn(model):
    """feed -> the fp32 last hidden state at the [CLS] position, not normalised."""
    def f(feed):
        return model(input_ids=feed["input_ids"], attention_mask=feed["attention_mask"]).last_hidden_state[:, 0].float()
    return f


def distill_loss(student, teacher):
    """mean(1 - cos) + QAT_MSE_WEIGHT * MSE over a batch of CLS vectors."""
    import torch.nn.functional as F
    cos = F.cosine_similarity(student, teacher, dim=-1)
    return (1.0 - cos).mean() + QAT_MSE_WEIGHT * F.mse_loss(student, teacher)


def qat_loss(model, encs, teacher, idx, pad, device, a):
    """distill_loss of the texts `idx` (forwarded in length-sorted --fwd-batch chunks)."""
    import torch
    s = L.forward_sorted(cls_fn(model), [encs[i] for i in idx], a.fwd_batch, pad, device)
    return distill_loss(s, teacher[torch.as_tensor(idx, device=teacher.device)])


def export_qat(model, a, out, dev_texts, init_sha):
    """Export of a qat run, a final's Q0 without the int8: weights/model.safetensors, onnx-fp32/
    (gm703's export, EXPORT.json for gm736/recipe.py --fp32-dir) and C-P on dev_texts."""
    X = L.export_module()
    _, snap_name, key = MODELS[a.model]
    snap = L.S.path_of(snap_name)
    weights = save_weights(model, out)
    fp32_dir = out / "onnx-fp32"
    shutil.rmtree(fp32_dir, ignore_errors=True)
    res = {"fp32": {"dir": fp32_dir.name, "files": X.export_dir(model, key, fp32_dir, snap)}, "weights": weights}
    res["fp32"]["files"]["EXPORT.json"] = write_cre_export_json(
        fp32_dir, snap, weights["sha256"],
        {"qat": {"run": out.name, "paramsSha256": weights["paramsSha256"], "initParamsSha256": init_sha,
                 "steps": a.steps}})
    res["cp"] = X.parity_embed(model, key, fp32_dir / "model.onnx", X.tokenizer(snap, X.PARITY_TOKENS[key]), dev_texts)
    res["bytes"] = {"fp32": (fp32_dir / "model.onnx").stat().st_size}
    L.write_json(out / "export.json", res)
    L.progress(f"{out}: export C-P {res['cp']['maxCosDist']:.3g} -> {'pass' if res['cp']['pass'] else 'FAIL'} "
               "(no int8: Q3 quantises on the laptop)")
    return res, res["cp"]["pass"]


def run_qat(a, argv):
    import torch
    from safetensors.torch import load_file
    import qat_cre as QC
    t_proc = time.monotonic()
    cfg, cfg_sha = L.config_of(a)
    out = Path(a.out)
    device = L.setup_torch(a)
    _, snap, _ = MODELS[a.model]
    toks = (L.tokenizer(L.S.path_of(snap), a.max_len_query), L.tokenizer(L.S.path_of(snap), a.max_len_doc))
    pad = L.pad_id(toks[0])
    encs, counts = qat_encodings(a, toks)
    dev_repos = set(a.dev_repos) if a.dev_repos else None
    dev_texts = [t["structured"] for t in L.texts_in_order("dev") if dev_repos is None or t["repo"] in dev_repos][:PARITY_N]
    init = expand_path(a.init_weights, "--init-weights")
    sd = load_file(str(init))
    init_sha = L.params_sha256(sd)
    if init_sha != a.init_sha256:
        raise SystemExit(f"{init}: parameters sha256 {init_sha} != --init-sha256 {a.init_sha256}")
    model = load_model(a.model, a, device)
    L.load_trainable(model, sd)
    del sd
    # eval mode throughout: no dropout, so the bypassed student at step 0 is the teacher
    model.eval()
    t = time.monotonic()
    with torch.no_grad():
        teacher = L.forward_sorted(cls_fn(model), encs, a.eval_batch, pad, device)
    teacher_s = time.monotonic() - t
    teacher_sha = L.sha256_bytes(teacher.cpu().numpy().tobytes())
    QC.wrap(model)
    opt = torch.optim.AdamW(model.parameters(), lr=a.lr, weight_decay=a.weight_decay)
    sched = torch.optim.lr_scheduler.LambdaLR(opt, L.linear_warmup(a.steps, a.warmup))
    lengths = [len(e.ids) for e in encs]
    per_epoch = -(-len(encs) // a.batch)
    orders = {}

    def batch_at(g):
        """The g-th (0-based) batch: pass 1 + g // per_epoch of the (seed, pass) order."""
        epoch = 1 + g // per_epoch
        if epoch not in orders:
            orders[epoch] = L.bucketed_batches(lengths, a.batch, a.seed, epoch)
        return [int(i) for i in orders[epoch][g % per_epoch]]

    L.progress(f"{out}: qat from {a.init_weights} (params {init_sha[:12]}), {counts['nodes']} node texts + "
               f"{counts['queries']} queries, {a.steps} steps of {a.batch} ({per_epoch} per pass); teacher "
               f"{teacher_s:.0f} s")
    with L.Checkpointer(a, cfg_sha) as ck:
        t_run = time.monotonic()
        st = ck.load()

        def state():
            return dict(st, params=L.trainable_state(model), opt=opt.state_dict(), sched=sched.state_dict(),
                        trainSeconds=st["trainSeconds"] + time.monotonic() - t_run)

        if st is not None:
            L.load_trainable(model, st["params"])
            opt.load_state_dict(st["opt"])
            sched.load_state_dict(st["sched"])
            st["teacherSha256"].append(teacher_sha)
            L.progress(f"{out}: resumed at step {st['step']}")
        else:
            idx = batch_at(0)
            with torch.no_grad():
                fq = float(qat_loss(model, encs, teacher, idx, pad, device, a))
                with QC.bypass(model):
                    plain = float(qat_loss(model, encs, teacher, idx, pad, device, a))
            st = {"step": 0, "losses": [], "trainSeconds": 0.0, "teacherSha256": [teacher_sha],
                  "startLoss": {"fakeQuant": fq, "plain": plain}}
            L.progress(f"{out}: step-0 loss fake quant {fq:.6f}, bypassed {plain:.3g}")
        probe = L.Probe.of(f"cre qat {out.name}", a.steps, a,
                           extra=lambda done: time.monotonic() - t_proc + a.export_minutes * 60)
        report = max(1, a.steps // 10)
        while st["step"] < a.steps:
            g = st["step"]
            loss = qat_loss(model, encs, teacher, batch_at(g), pad, device, a)
            opt.zero_grad(set_to_none=True)
            loss.backward()
            opt.step()
            sched.step()
            st["losses"].append(float(loss))
            st["step"] = g + 1
            probe.tick(st["step"])
            if st["step"] % report == 0 or st["step"] == a.steps:
                L.progress(f"{out}: step {st['step']}/{a.steps} loss {np.mean(st['losses'][-report:]):.6f}")
            ck.at_step(st["step"], state)
        st["trainSeconds"] += time.monotonic() - t_run
        ck.save(state())

    QC.unwrap(model)
    model.eval()
    losses = st["losses"]
    info = {"config": cfg, "configSha256": cfg_sha, "stage": a.stage, "initWeights": a.init_weights,
            "initParamsSha256": init_sha, "teacherSha256": st["teacherSha256"], "teacherSeconds": teacher_s,
            "texts": counts, "steps": a.steps, "stepsPerPass": per_epoch, "startLoss": st["startLoss"],
            "lossByTenth": [float(np.mean(losses[i:i + report])) for i in range(0, len(losses), report)],
            "lastParamsSha256": L.params_sha256(L.trainable_state(model)), "params": L.count_params(model),
            "trainSeconds": st["trainSeconds"], "determinism": L.determinism_note(a),
            "checkpointBytes": (out / "checkpoint.pt").stat().st_size}
    info["export"], ok = export_qat(model, a, out, dev_texts, init_sha)
    L.write_json(out / "train.json", info)
    L.progress(f"{out}: done; {a.steps} qat steps, last loss {losses[-1] if losses else None}")
    return 0 if ok else 1


def run(a, argv):
    if a.stage == "qat":
        return run_qat(a, argv)
    import torch
    t_proc = time.monotonic()
    route, snap, _ = MODELS[a.model]
    cfg, cfg_sha = L.config_of(a)
    out = Path(a.out)
    device = L.setup_torch(a)
    if a.absent_dir:
        route = "jabs"
    elif a.names_dir and a.model == "cre":
        route = "cre2"
    name, grid_args = L.grid_identity(route, argv, out)
    data = Data(a)
    absent = bool(a.absent_dir)
    names = bool(a.names_dir)
    online = a.select in ("absent", "name", "fixed")
    toks = (L.tokenizer(L.S.path_of(snap), a.max_len_query), L.tokenizer(L.S.path_of(snap), a.max_len_doc))
    model = load_model(a.model, a, device)
    if a.grad_checkpoint:
        grad_checkpoint(model)
    model.train()
    autocast = L.autocast(a, device)
    steps_per_epoch = -(-len(data.train_q) // a.batch)
    total_steps = steps_per_epoch * a.epochs
    opt = torch.optim.AdamW([p for p in model.parameters() if p.requires_grad], lr=a.lr, weight_decay=a.weight_decay)
    sched = torch.optim.lr_scheduler.LambdaLR(opt, L.linear_warmup(total_steps, a.warmup))
    L.progress(f"{out}: {a.model} {a.mode}, {len(data.train_q)} train / {len(data.dev_q)} dev queries, "
               f"{len(data.dev_nodes)} dev nodes, {len(data.windows)} teacher windows, {steps_per_epoch} steps/epoch, "
               f"params {L.count_params(model)}")
    if absent:
        L.progress(f"{out}: absent rows {data.absent_info['train']} train / {data.absent_info['dev']} dev, "
                   f"lambda {a.absent_weight}, select {a.select}; dropped {data.absent_info['dropped']}")
    if names:
        L.progress(f"{out}: name rows {data.names_info['train']} train (in the train queries) / "
                   f"{data.names_info['dev']} dev, select {a.select}; dropped {data.names_info['dropped']}")
    gl = toks[1].encode_batch([data.texts[q["gold"]] for q in data.train_q])
    lengths = [len(e.ids) for e in gl]

    with L.Checkpointer(a, cfg_sha) as ck:
        st = ck.load()
        if st is not None:
            L.load_trainable(model, st["params"])
            opt.load_state_dict(st["opt"])
            sched.load_state_dict(st["sched"])
            L.progress(f"{out}: resumed at epoch {st['epoch']} step {st['step']}")
        else:
            t = time.monotonic()
            ev0, cw0, nm0 = dev_eval_all(model, toks, data, device, a, absent=absent, names=names)
            m0 = L.summarize(ev0)
            st = {"epoch": 1, "step": 0, "globalStep": 0, "baseEvals": ev0, "bestEvals": ev0, "bestEpoch": 0,
                  "best": m0["mrr"], "history": [{"epoch": 0, **m0, **cw_fields(cw0), **(nm0 or {}),
                                                  "devSeconds": time.monotonic() - t}],
                  "bestParams": L.trainable_state(model) if a.stage == "final" else None, "losses": [],
                  "docsPerStep": [], "trainSeconds": 0.0, "done": False}
            if absent:
                st.update(epochEvals={0: ev0}, devAbsent={0: cw0}, absLosses=[], absHistory=[])
            elif names:
                st.update(epochEvals={0: ev0})
            if a.stage == "final" and online:
                # J's best-MRR epoch and params, the export when no epoch lands in the MRR band
                st.update(mrrBest=m0["mrr"], mrrEpoch=0, mrrParams=st["bestParams"])
            L.progress(f"{out}: epoch 0 dev MRR {m0['mrr']:.4f} r@10 {m0['recall@10']:.4f}"
                       + (f" name MRR {nm0['nameMrr']:.4f} top-1 {nm0['nameTop1']:.4f}" if nm0 else ""))
        t_run = time.monotonic()
        extra = None
        if a.model == "cre" and a.stage == "final":
            # time outside the training steps, rest of the job (cre's export is CPU-bound)
            pre, dev0, rest = t_run - t_proc, float(st["history"][0].get("devSeconds") or 0.0), max(1, a.job_steps)
            extra = lambda done: (time.monotonic() - t_proc + pre * (rest - 1)  # noqa: E731
                                  + rest * (a.epochs * dev0 + a.export_minutes * 60))
        probe = L.Probe.of(f"{route} {name}", total_steps, a, extra=extra)

        def state():
            return dict(st, params=L.trainable_state(model), opt=opt.state_dict(), sched=sched.state_dict(),
                        trainSeconds=st["trainSeconds"] + time.monotonic() - t_run)

        while not st["done"]:
            epoch = st["epoch"]
            batches = L.bucketed_batches(lengths, a.batch, a.seed, epoch)
            for bi in range(st["step"], len(batches)):
                r = train_step(model, opt, sched, toks, data, batches[bi], epoch, device, a, autocast, step=bi)
                st["losses"].append(r["loss"])
                if r.get("abs") is not None:
                    st["absLosses"].append(r["abs"])
                st["docsPerStep"].append(r["docs"])
                st["step"], st["globalStep"] = bi + 1, st["globalStep"] + 1
                probe.tick(st["globalStep"])
                ck.at_step(st["globalStep"], state)
            t = time.monotonic()
            ev, cw, nm = dev_eval_all(model, toks, data, device, a, absent=absent, names=names)
            m = L.summarize(ev)
            st["history"].append({"epoch": epoch, **m, **cw_fields(cw), **(nm or {}),
                                  "loss": float(np.mean(st["losses"])) if st["losses"] else None,
                                  **({"absLoss": float(np.mean(st["absLosses"])) if st["absLosses"] else None}
                                     if absent else {}),
                                  "devSeconds": time.monotonic() - t})
            if absent:
                st["epochEvals"][epoch], st["devAbsent"][epoch] = ev, cw
                st["absLosses"] = []
            elif names:
                st["epochEvals"][epoch] = ev
            if online:
                # with a fixed --mrr-ref each epoch's eligibility is final, so the choice is online
                sel = L.select_epoch(st["history"], a.select, a.mrr_band, a.mrr_ref, a.epoch)
                if sel == epoch:
                    st.update(best=m["mrr"], bestEpoch=epoch, bestEvals=ev)
                    if a.stage == "final":
                        st["bestParams"] = L.trainable_state(model)
                if a.stage == "final" and m["mrr"] > st["mrrBest"]:
                    st.update(mrrBest=m["mrr"], mrrEpoch=epoch,
                              mrrParams=st["bestParams"] if sel == epoch else L.trainable_state(model))
            elif m["mrr"] > st["best"]:
                st.update(best=m["mrr"], bestEpoch=epoch, bestEvals=ev)
                if a.stage == "final":
                    st["bestParams"] = L.trainable_state(model)
            L.progress(f"{out}: epoch {epoch}/{a.epochs} loss {st['history'][-1]['loss']} dev MRR {m['mrr']:.4f} "
                       f"(best {st['best']:.4f} @ {st['bestEpoch']})")
            st.update(epoch=epoch + 1, step=0, losses=[], done=epoch >= a.epochs)
            ck.save(state())
        st["trainSeconds"] += time.monotonic() - t_run

    sel_info = None
    if online:
        # without --mrr-ref the band's reference is only known at the end
        # the band check is a recorded verdict (selection.inBand, read by gm738_go_rule.py
        # --final-result), never a stop: a final run always exports and writes its metrics
        sel = L.select_epoch(st["history"], a.select, a.mrr_band, a.mrr_ref, a.epoch)
        sel_info = {"rule": a.select, "band": a.mrr_band, "ref": a.mrr_ref, "inBand": sel is not None}
        if sel is None:
            sel = L.select_epoch(st["history"], "mrr")
            sel_info["fallback"] = "no epoch >= 1 in the MRR band; best MRR"
            L.progress(f"{out}: no epoch >= 1 in the MRR band (ref {a.mrr_ref}, band {a.mrr_band}); "
                       f"fallback to the best-MRR epoch {sel} (selection.inBand false)")
        if sel != st["bestEpoch"]:
            if a.stage == "final":
                # online choice and end choice agree inside the band (fixed --mrr-ref), so only the
                # fallback differs; its params were kept online as mrrParams
                if sel_info["inBand"] or sel != st["mrrEpoch"]:
                    raise SystemExit(f"selected epoch {sel} != the online choice {st['bestEpoch']} "
                                     f"(best-MRR epoch {st['mrrEpoch']})")
                st["bestParams"] = st["mrrParams"]
            st.update(bestEpoch=sel, bestEvals=st["epochEvals"][sel], best=st["history"][sel]["mrr"])
    res = L.result_json(route, name, grid_args, st["bestEpoch"], st["baseEvals"], st["bestEvals"], a.seed, a.resamples,
                        absent_block(st, a, sel_info) if absent else None)
    info = {"config": cfg, "configSha256": cfg_sha, "stage": a.stage, "control": a.control, "history": st["history"],
            "lastParamsSha256": L.params_sha256(L.trainable_state(model)), "params": L.count_params(model),
            "queries": {"train": len(data.train_q), "dev": len(data.dev_q), "devNodes": len(data.dev_nodes),
                        "teacherWindows": len(data.windows), "dropped": data.dropped},
            "stepsPerEpoch": steps_per_epoch, "meanDocsPerStep": float(np.mean(st["docsPerStep"])) if st["docsPerStep"] else None,
            "trainSeconds": st["trainSeconds"], "gradCheckpoint": a.grad_checkpoint, "determinism": L.determinism_note(a),
            "checkpointBytes": (out / "checkpoint.pt").stat().st_size}
    if absent:
        info["absent"] = dict(data.absent_info, devAbsent={str(k): v for k, v in sorted(st["devAbsent"].items())})
    if names:
        info["names"] = dict(data.names_info, history=[{k: h.get(k) for k in ("epoch", "mrr", "nameMrr", "nameTop1", "nameN")}
                                                       for h in st["history"]])
    if sel_info is not None:
        info["selection"] = sel_info
    ok = True
    if a.stage == "final":
        L.load_trainable(model, st["bestParams"])
        info["bestParamsSha256"] = L.params_sha256(st["bestParams"])
        info["export"], ok = export_final(model, res["base"]["mrr"], res["best"]["mrr"], toks, data, a, out)
    L.write_json(out / "train.json", info)
    L.write_json(out / "result.json", res)
    L.progress(f"{out}: done; best epoch {res['best']['epoch']} dev MRR {res['best']['mrr']:.4f}, "
               f"gain {res['gain']['mrr']:+.4f} [{res['gain']['lower']:+.4f}, {res['gain']['upper']:+.4f}]")
    return 0 if ok else 1


def cw_fields(cw):
    """The per-epoch history fields of a dev CW-absent (none without absent rows)."""
    return {} if cw is None else {"cwAbsent": cw["pooled"], "cwAbsentByLanguage": cw["byLanguage"],
                                  "absentFloors": cw["floors"]}


def absent_block(st, a, sel_info):
    """result.json's "absent": the selected and the base epoch's dev CW-absent (pooled, per
    language, indicators) and the paired (best - base) pooled difference."""
    best, base = st["devAbsent"][st["bestEpoch"]], st["devAbsent"][0]
    keep = ("floors", "byLanguage", "pooled", "indicators")
    return {"selection": sel_info or {"rule": "mrr"}, "best": {k: best[k] for k in keep},
            "base": {k: base[k] for k in keep},
            "gain": L.absent_paired_bootstrap(base["indicators"], best["indicators"], a.resamples)}


def parse(argv):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--model", choices=sorted(MODELS), required=True)
    ap.add_argument("--stage", choices=["grid", "final", "qat"], required=True)
    ap.add_argument("--control", choices=["none", "shuffled"], default="none")
    ap.add_argument("--mode", choices=["full", "lora"], default="full")
    ap.add_argument("--rank", type=int, default=16)
    ap.add_argument("--lora-targets", help=f"module names, comma-separated (default for jina: {JINA_LORA_TARGETS}; "
                    f"cre: required, a subset of {','.join(CRE_LORA_TARGETS)})")
    ap.add_argument("--lr", type=float, required=True)
    ap.add_argument("--tau", type=float, default=0.05)
    ap.add_argument("--tau-t", dest="tau_t", type=float, default=1.0, help="teacher temperature of the KL term")
    ap.add_argument("--alpha", type=float, default=0.0, help="weight of the KL-to-teacher term")
    ap.add_argument("--epochs", type=int, default=2)
    ap.add_argument("--batch", type=int, default=32, help="queries per step")
    ap.add_argument("--docs-per-query", type=int, default=8, help="gold + hard negatives per query")
    ap.add_argument("--max-len-query", type=int, default=64)
    ap.add_argument("--max-len-doc", type=int, default=256)
    ap.add_argument("--bf16", action="store_true", help="bf16 autocast for the training forward")
    ap.add_argument("--fwd-batch", type=int, default=128, help="texts per length-sorted training forward chunk")
    ap.add_argument("--grad-checkpoint", action="store_true",
                    help="recompute each encoder layer in backward instead of keeping its activations; not part of the config")
    ap.add_argument("--eval-batch", type=int, default=128)
    ap.add_argument("--warmup", type=float, default=0.05)
    ap.add_argument("--weight-decay", type=float, default=0.01)
    ap.add_argument("--resamples", type=int, default=10_000)
    ap.add_argument("--train-repos", nargs="*")
    ap.add_argument("--dev-repos", nargs="*")
    ap.add_argument("--max-train-queries", type=int)
    ap.add_argument("--max-dev-queries", type=int)
    ap.add_argument("--absent-dir", help="absent.py export (train.jsonl, dev.jsonl, manifest.json); $VARs expanded")
    ap.add_argument("--absent-weight", type=float, default=0.0, help="lambda of the absent term; 0 forwards no absent row")
    ap.add_argument("--absent-per-step", type=int, default=8, help="absent rows per step")
    ap.add_argument("--absent-docs", type=int, default=7, help="judged candidates per absent row per step")
    ap.add_argument("--absent-tau", type=float, default=0.05, help="tau_p of the absent term")
    ap.add_argument("--names-dir", help="gm761/names.py output (train.jsonl, dev.jsonl, manifest.json); $VARs expanded")
    ap.add_argument("--select", choices=["mrr", "absent", "name", "fixed"], default="mrr", help="epoch selection rule")
    ap.add_argument("--epoch", type=int, help="--select fixed: the epoch whose weights are kept")
    ap.add_argument("--mrr-band", type=float, default=0.010, help="--select absent|name: MRR band below the reference")
    ap.add_argument("--mrr-ref", type=float,
                    help="--select absent|name: the band's reference MRR (absent: default the run's best; name: required)")
    q = ap.add_argument_group("--stage qat")
    q.add_argument("--init-weights", help="safetensors of the trainable parameters the qat run starts from; $VARs expanded")
    q.add_argument("--init-sha256", help="refuse --init-weights unless trainlib.params_sha256 of it is this")
    q.add_argument("--steps", type=int, help="qat optimiser steps")
    q.add_argument("--export-minutes", type=float, default=5.0,
                   help="export + C-P time (cre final: + Q0, per step) the S2 probe adds to the job ETA; "
                        "not part of the config")
    L.add_common_args(ap)
    a = ap.parse_args(argv)
    lora_explicit = a.lora_targets is not None
    if not lora_explicit:
        # the stored default keeps every earlier config (and its sha256) unchanged
        a.lora_targets = JINA_LORA_TARGETS
    if a.stage == "qat":
        if a.model != "cre":
            ap.error("--stage qat is route cre's only")
        if not a.init_weights or not a.init_sha256 or a.steps is None or a.steps < 1:
            ap.error("--stage qat needs --init-weights, --init-sha256 and --steps >= 1")
        if a.bf16:
            ap.error("--stage qat trains in fp32 (bf16 would blur the quantisation grid); drop --bf16")
        if a.control != "none" or a.mode != "full" or a.absent_dir or a.names_dir:
            ap.error("--stage qat has no control, LoRA, absent term or name rows")
    else:
        # a grid / final config (and its sha) does not depend on the qat options;
        # --export-minutes stays for cre's final stage (its S2 probe)
        for k in QAT_ARGS:
            if not (k == "export_minutes" and a.model == "cre" and a.stage == "final"):
                delattr(a, k)
    if a.mode == "lora" and a.model == "cre":
        if not lora_explicit:
            ap.error(f"--mode lora --model cre needs --lora-targets, a subset of {','.join(CRE_LORA_TARGETS)} "
                     "(jina's default names match no NomicBert module)")
        bad = [t for t in lora_targets(a) if t not in CRE_LORA_TARGETS]
        if bad or not lora_targets(a):
            ap.error(f"--lora-targets {a.lora_targets}: {bad or 'none'} not NomicBert's ({','.join(CRE_LORA_TARGETS)})")
    elif a.mode == "lora" and a.model != "jina":
        ap.error("--mode lora is jina's and cre's only")
    if (a.absent_weight > 0 or a.select == "absent") and not a.absent_dir:
        ap.error("--absent-weight > 0 and --select absent need --absent-dir")
    if a.absent_weight < 0 or a.absent_per_step < 1 or a.absent_docs < 1 or a.absent_tau <= 0:
        ap.error("--absent-weight >= 0, --absent-per-step >= 1, --absent-docs >= 1, --absent-tau > 0")
    if a.stage == "final" and a.select == "absent" and a.mrr_ref is None:
        ap.error("a final stage with --select absent needs --mrr-ref (the epoch is chosen online)")
    if a.select == "name" and (not a.names_dir or a.mrr_ref is None):
        ap.error("--select name needs --names-dir and --mrr-ref")
    if a.select == "fixed" and (a.epoch is None or not 1 <= a.epoch <= a.epochs):
        ap.error("--select fixed needs --epoch in 1..--epochs")
    if a.names_dir and a.absent_dir:
        ap.error("--names-dir and --absent-dir are not combined")
    return a


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    return run(parse(argv), argv)


if __name__ == "__main__":
    sys.exit(main())
