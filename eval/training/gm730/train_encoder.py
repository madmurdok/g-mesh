#!/usr/bin/env python3
"""Routes J and R3: fine-tune jina-v2-base-code (full or LoRA) or the gte-small
student (docs/design/GM-730-gpu-training-routes.md, sections 1.2, 1.3, 2, 6 S4
and 9.1 M7/M9).

Vectors: mean pooling over the last hidden state, L2-normalised; queries
truncated to --max-len-query, node structured texts to --max-len-doc.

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
base's own fp32-vs-int8 gap + 0.01).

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

usage: train_encoder.py --model jina|gte-small --stage grid|final --lr X --tau X --alpha X --out DIR
                        [--mode full|lora --rank R --lora-targets a,b] [--control shuffled]
                        [--grad-checkpoint] [--absent-dir DIR --absent-weight L --select absent] [options]
"""

import argparse
import json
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
MODELS = {"jina": ("jina", "jina", "jina"), "gte-small": ("gte", "gte-small", "gte")}
PARITY_N = 1000
CP2_MARGIN = 0.01


def load_model(model_name, a, device):
    X = L.export_module()
    _, snap, key = MODELS[model_name]
    m = X.load_torch(key, L.S.path_of(snap))
    if a.mode == "lora":
        from peft import LoraConfig, get_peft_model
        cfg = LoraConfig(r=a.rank, lora_alpha=2 * a.rank, lora_dropout=0.0, bias="none",
                         target_modules=[t for t in a.lora_targets.split(",") if t])
        m = get_peft_model(m, cfg)
    return m.to(device)


def encoder_layers(model):
    """The transformer blocks (encoder.layer) of a BertModel / JinaBertModel, LoRA-wrapped or not."""
    base = model.get_base_model() if hasattr(model, "get_base_model") else model
    return list(base.encoder.layer)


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


def embed_fn(model, autocast):
    import torch
    import torch.nn.functional as F

    def f(feed):
        with autocast:
            h = model(input_ids=feed["input_ids"], attention_mask=feed["attention_mask"]).last_hidden_state
        h = h.float()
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
        self.absent_train, self.absent_dev, self.absent_info = [], [], None
        if a.absent_dir:
            self.load_absent(a)

    def load_absent(self, a):
        """Absent rows of --absent-dir: files checked against manifest.json's sha256s; train
        candidates without a text dropped (a row left with none is dropped); dev rows kept
        only for repos with dev nodes (subset runs)."""
        root = absent_path(a.absent_dir)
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
            self.absent_train.append({"id": r["id"], "repo": r["repo"], "language": r["language"], "text": r["text"],
                                      "candidates": cands})
        dev_repos = {t["repo"] for t in self.dev_nodes}
        for r in rows["dev"]:
            if r["repo"] not in dev_repos:
                dropped["devRowsWithoutNodes"] += 1
                continue
            self.absent_dev.append({"id": r["id"], "repo": r["repo"], "language": r["language"], "text": r["text"],
                                    "cluster": r["target"]})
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


def absent_path(arg):
    """--absent-dir with `~` and `$VAR` expanded; the config keeps the unexpanded text."""
    import os
    p = os.path.expandvars(os.path.expanduser(arg))
    if "$" in p:
        raise SystemExit(f"--absent-dir {arg}: an environment variable is not set")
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
    f = embed_fn(model, autocast)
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
    import contextlib
    model.eval()
    f = embed_fn(model, contextlib.nullcontext())
    qmat = embed_all(f, toks[0], [q["text"] for q in data.dev_q], a.eval_batch, device)
    nmat = embed_all(f, toks[1], [t["structured"] for t in data.dev_nodes], a.eval_batch, device)
    amat = embed_all(f, toks[0], [r["text"] for r in data.absent_dev], a.eval_batch, device) if absent else None
    model.train()
    ev = dev_rank(qmat, nmat, data)
    return (ev, dev_absent(qmat, nmat, amat, ev, data)) if absent else ev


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
    """Dev evals of an exported ONNX on the CPU (ORT), mean-pooled as the torch path."""
    import torch
    X = L.export_module()
    sess = X.ort_session(onnx_path)
    names = [i.name for i in sess.get_inputs()]

    def f(feed):
        np_feed = {k: v.cpu().numpy() for k, v in feed.items()}
        if "token_type_ids" in names:
            np_feed["token_type_ids"] = np.zeros_like(np_feed["input_ids"])
        h = sess.run(None, {k: np_feed[k] for k in names})[0]
        v = X.mean_pool(h, np_feed["attention_mask"])
        return torch.from_numpy(v / np.linalg.norm(v, axis=1, keepdims=True))
    cpu = torch.device("cpu")
    qmat = embed_all(f, toks[0], [q["text"] for q in data.dev_q], a.eval_batch, cpu)
    nmat = embed_all(f, toks[1], [t["structured"] for t in data.dev_nodes], a.eval_batch, cpu)
    return dev_rank(qmat, nmat, data)


def export_final(model, base_mrr, best_mrr, toks, data, a, out):
    """Export the loaded best model; C-P, and for jina int8 + C-P2."""
    X = L.export_module()
    _, snap_name, key = MODELS[a.model]
    snap = L.S.path_of(snap_name)
    if a.mode == "lora":
        model = model.merge_and_unload()
    grad_checkpoint(model, on=False)
    model.eval()
    fp32_dir = out / "onnx-fp32"
    shutil.rmtree(fp32_dir, ignore_errors=True)
    res = {"fp32": {"dir": fp32_dir.name, "files": X.export_dir(model, key, fp32_dir, snap)}}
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
    L.write_json(out / "export.json", res)
    L.progress(f"{out}: export C-P {res['cp']['maxCosDist']:.3g} -> {'pass' if res['cp']['pass'] else 'FAIL'}"
               + (f"; C-P2 int8 {res['cp2']['int8DevMrr']:.4f} >= {res['cp2']['floor']:.4f} -> "
                  f"{'pass' if res['cp2']['pass'] else 'FAIL'}" if "cp2" in res else ""))
    return res, ok


def run(a, argv):
    import torch
    route, snap, _ = MODELS[a.model]
    cfg, cfg_sha = L.config_of(a)
    out = Path(a.out)
    device = L.setup_torch(a)
    if a.absent_dir:
        route = "jabs"
    name, grid_args = L.grid_identity(route, argv, out)
    data = Data(a)
    absent = bool(a.absent_dir)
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
            ev0, cw0 = dev_eval(model, toks, data, device, a, absent=True) if absent else (dev_eval(model, toks, data, device, a), None)
            m0 = L.summarize(ev0)
            st = {"epoch": 1, "step": 0, "globalStep": 0, "baseEvals": ev0, "bestEvals": ev0, "bestEpoch": 0,
                  "best": m0["mrr"], "history": [{"epoch": 0, **m0, **cw_fields(cw0), "devSeconds": time.monotonic() - t}],
                  "bestParams": L.trainable_state(model) if a.stage == "final" else None, "losses": [],
                  "docsPerStep": [], "trainSeconds": 0.0, "done": False}
            if absent:
                st.update(epochEvals={0: ev0}, devAbsent={0: cw0}, absLosses=[], absHistory=[])
            if a.stage == "final" and a.select == "absent":
                # J's best-MRR epoch and params, the export when no epoch lands in the MRR band
                st.update(mrrBest=m0["mrr"], mrrEpoch=0, mrrParams=st["bestParams"])
            L.progress(f"{out}: epoch 0 dev MRR {m0['mrr']:.4f} r@10 {m0['recall@10']:.4f}")
        probe = L.Probe.of(f"{route} {name}", total_steps, a)
        t_run = time.monotonic()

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
            ev, cw = dev_eval(model, toks, data, device, a, absent=True) if absent else (dev_eval(model, toks, data, device, a), None)
            m = L.summarize(ev)
            st["history"].append({"epoch": epoch, **m, **cw_fields(cw),
                                  "loss": float(np.mean(st["losses"])) if st["losses"] else None,
                                  **({"absLoss": float(np.mean(st["absLosses"])) if st["absLosses"] else None}
                                     if absent else {}),
                                  "devSeconds": time.monotonic() - t})
            if absent:
                st["epochEvals"][epoch], st["devAbsent"][epoch] = ev, cw
                st["absLosses"] = []
            if a.select == "absent":
                # with a fixed --mrr-ref each epoch's eligibility is final, so the choice is online
                sel = L.select_epoch(st["history"], "absent", a.mrr_band, a.mrr_ref)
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
    if a.select == "absent":
        # without --mrr-ref the band's reference is only known at the end
        # the band check is a recorded verdict (selection.inBand, read by gm738_go_rule.py
        # --final-result), never a stop: a final run always exports and writes its metrics
        sel = L.select_epoch(st["history"], "absent", a.mrr_band, a.mrr_ref)
        sel_info = {"rule": "absent", "band": a.mrr_band, "ref": a.mrr_ref, "inBand": sel is not None}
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
    ap.add_argument("--stage", choices=["grid", "final"], required=True)
    ap.add_argument("--control", choices=["none", "shuffled"], default="none")
    ap.add_argument("--mode", choices=["full", "lora"], default="full")
    ap.add_argument("--rank", type=int, default=16)
    ap.add_argument("--lora-targets", default="query,key,value,dense,up_gated_layer,down_layer")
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
    ap.add_argument("--select", choices=["mrr", "absent"], default="mrr", help="epoch selection rule")
    ap.add_argument("--mrr-band", type=float, default=0.010, help="--select absent: MRR band below the reference")
    ap.add_argument("--mrr-ref", type=float, help="--select absent: the band's reference MRR (default: the run's best)")
    L.add_common_args(ap)
    a = ap.parse_args(argv)
    if a.mode == "lora" and a.model != "jina":
        ap.error("--mode lora is route J's (jina) only")
    if (a.absent_weight > 0 or a.select == "absent") and not a.absent_dir:
        ap.error("--absent-weight > 0 and --select absent need --absent-dir")
    if a.absent_weight < 0 or a.absent_per_step < 1 or a.absent_docs < 1 or a.absent_tau <= 0:
        ap.error("--absent-weight >= 0, --absent-per-step >= 1, --absent-docs >= 1, --absent-tau > 0")
    if a.stage == "final" and a.select == "absent" and a.mrr_ref is None:
        ap.error("a final stage with --select absent needs --mrr-ref (the epoch is chosen online)")
    return a


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    return run(parse(argv), argv)


if __name__ == "__main__":
    sys.exit(main())
