#!/usr/bin/env python3
"""GM-763 step 1: screen large teacher embedders, zero-shot, on eval v2 FIT
(docs/design/GM-763-teacher-screen.md, sections 4-6).

  prep    (laptop) per corpus: the candidate node ids and their `structured`
          texts from <work>/<corpus>.sqlite, the FIT queries (a held-out row is
          never written) and their expected node ids from the reference run.
          Checks C2 (candidate set) and C3 (no held-out id written).
  encode  (GPU job or laptop) one arm: pinned Hugging Face snapshot, the arm's
          query prompt, last-token pooling with left padding, L2 norm. C0 (card
          reproduction) for Qwen3 arms before any corpus text, an ETA gate, a
          checkpoint per corpus.
  c0      C0 alone for one model.
  score   (laptop) C1 (ranker parity on the reference run), then per encoded
          arm: C2/C3 again, cosine top-100, runs/<run name>/<corpus>/, the FIT
          metrics, paired deltas, the go rule G1-G4. Writes report.json and
          summary.txt.

usage: screen.py prep   --work W [--eval-dir E] [--out P]
       screen.py encode --arm A --out O [--prep P] [--device cuda|cpu] [--hf-dir D|auto]
                        [--eta-limit-minutes M] [--limit N] [--drop-snapshot]
       screen.py c0     --model M [--device cpu|cuda] [--hf-dir D|auto]
       screen.py score  --work W [--eval-dir E] [--prep P] --out O [--encoded DIR ...]
                        [--runs-out R] [--c1-only]

Exit codes: 0 ok, 2 STOP (a control failed), 3 ETA over the limit, 4 not
enough disk for the snapshot.
"""

import argparse
import hashlib
import json
import os
import random
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
EMBEDDING = HERE.parent
sys.path.insert(0, str(EMBEDDING))
sys.path.insert(0, str(EMBEDDING.parent))

CORPORA = ["excalidraw", "g-mesh", "gin", "py-requests", "ripgrep", "task-tracker-mcp"]
LANGS = ["go", "python", "rust", "typescript"]
SEED = 763
RESAMPLES = 10000
MAX_TOKENS = 1024
KEPT = 100  # rerank_eval.KEPT_HITS
EPS = 1e-12

REF = "gm737-cre-full-fp32-structured"
JINA_INT8 = "jina-v2-base-code-int8-structured"
REFERENCES = [REF, "gm737-cre-full-int8sq-structured", "coderankembed-fp32-structured", JINA_INT8,
              "gm730-jina-full-int8-structured", "random"]

QWEN_WEB = "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:"
QWEN_CODE = ("Instruct: Given a code search query, retrieve the code symbol (function, method or type) "
             "that the query describes\nQuery:")
NOMIC_QUERY = "Represent this query for searching relevant code: "

# Revisions, licences and LFS sha256 read from https://huggingface.co/api/models/<id>?blobs=true
# on 2026-12-14 (design section 1). `lfs`: {path: (bytes, sha256)}, checked after download;
# `files`: the small files at the same revision.
MODELS = {
    "qwen3-0.6b": {
        "repo": "Qwen/Qwen3-Embedding-0.6B", "revision": "97b0c614be4d77ee51c0cef4e5f07c00f9eb65b3",
        "licence": "apache-2.0", "dimension": 1024,
        "lfs": {"model.safetensors": (1191586416, "0437e45c94563b09e13cb7a64478fc406947a93cb34a7e05870fc8dcd48e23fd"),
                "tokenizer.json": (11423705, "def76fb086971c7867b829c23a26261e38d9d74e02139253b38aeb9df8b4b50a")},
        "files": ["config.json", "generation_config.json", "merges.txt", "tokenizer_config.json", "vocab.json"],
        # The card's transformers example output (README at the revision above).
        "c0": [[0.7645568251609802, 0.14142508804798126], [0.13549736142158508, 0.5999549627304077]],
    },
    "qwen3-4b": {
        "repo": "Qwen/Qwen3-Embedding-4B", "revision": "5cf2132abc99cad020ac570b19d031efec650f2b",
        "licence": "apache-2.0", "dimension": 2560,
        "lfs": {"model-00001-of-00002.safetensors":
                (4965826464, "e70bfe3c970523fb7ef4eddffed2254ce3f1e7150c3de2af4342de129dd756f8"),
                "model-00002-of-00002.safetensors":
                (3077765624, "ed1b87c8e9eb7e535a1a155e4fd00d9f4dba80e58a6db48a4c9f82cede7079c1"),
                "tokenizer.json": (11422947, "83cdf8c3a34f68862319cb1810ee7b1e2c0a44e0864ae930194ddb76bb7feb8d")},
        "files": ["config.json", "generation_config.json", "merges.txt", "model.safetensors.index.json",
                  "tokenizer_config.json", "vocab.json"],
        "c0": [[0.7534257769584656, 0.1146894246339798], [0.03198453038930893, 0.6258305311203003]],
    },
    "nomic-embed-code": {
        "repo": "nomic-ai/nomic-embed-code", "revision": "11114029805cee545ef111d5144b623787462a52",
        "licence": "apache-2.0", "dimension": 3584,
        "lfs": {"model-00001-of-00006.safetensors":
                (4976686992, "e33053439bc99e1fdc72a0ad6d9f0bae0b9afc84c34b51e0e8986dd769359eda"),
                "model-00002-of-00006.safetensors":
                (4778621952, "a3ada145dd42a034de6267ad12d2cc02043b1bc41738590094ace97ed261e457"),
                "model-00003-of-00006.safetensors":
                (4932743600, "d395d51ea31cd5b1551f9c15e836709f01f6af542d62089f06b7c06e709da0ff"),
                "model-00004-of-00006.safetensors":
                (4932743624, "9090fd22409a92917dc4e14540979574c7aeaf2bac12e51402f8983d1536e4d1"),
                "model-00005-of-00006.safetensors":
                (4998851880, "4f212fd19c01b5e928fd5780257b2e4c9d617f4c3f5733294570eda2dcbe9972"),
                "model-00006-of-00006.safetensors":
                (3662864928, "b2742bab0012d717fda6e18f7efff1146f8e7f44d678dc04cac83bddca0331e8"),
                "tokenizer.json": (11421896, "9c5ae00e602b8860cbd784ba82a8aa14e8feecec692e7076590d014d7b7fdafa")},
        "files": ["added_tokens.json", "config.json", "merges.txt", "model.safetensors.index.json",
                  "special_tokens_map.json", "tokenizer_config.json", "vocab.json"],
        "c0": None,  # the card prints no reference scores
    },
}

# role: "gated" arms enter the go rule; T-x-ws is control C4 on `base`'s model and prompt
# (`encode --c4-base <arm>` moves it to another gated arm).
ARMS = {
    "T-q06": {"model": "qwen3-0.6b", "prompt": QWEN_CODE, "role": "gated"},
    "T-q06-web": {"model": "qwen3-0.6b", "prompt": QWEN_WEB, "role": "informational"},
    "T-nec": {"model": "nomic-embed-code", "prompt": NOMIC_QUERY, "role": "gated"},
    "T-q4": {"model": "qwen3-4b", "prompt": QWEN_CODE, "role": "gated"},
    "T-x-ws": {"model": "qwen3-0.6b", "prompt": QWEN_CODE, "role": "control", "base": "T-q06",
               "words_shuffled": True},
}

C0_QUERIES = ["What is the capital of China?", "Explain gravity"]
C0_DOCS = ["The capital of China is Beijing.",
           ("Gravity is a force that attracts two bodies towards each other. It gives weight to physical objects "
            "and is responsible for the movement of planets around the sun.")]
C0_TOL = 0.005
C0_LOW_PRECISION_TOL = 0.03  # bf16 encode dtype: informational bound, catches a broken half-precision load

# Section 3 of the design, CRE-ft fp32 on FIT: C1 must reproduce these strings.
SECTION3 = {
    "nl": "r@10 0.782 [0.756,0.807] MRR 0.549 [0.523,0.575] "
          "{'go': 0.863, 'python': 0.851, 'rust': 0.609, 'typescript': 0.805}",
    "name": "r@10 0.966 [0.956,0.976] MRR 0.827 [0.810,0.845] "
            "{'go': 0.973, 'python': 0.973, 'rust': 0.93, 'typescript': 0.989}",
}

# Go rule (design section 4), fractions of 1 (pts / 100).
G1_LO = 0.030
G3_POINT = -0.030
G4_LO = -0.020
C4_DROP = 0.10
RANDOM_MAX = 0.03

# C1: stored scores closer than this count as a tie. embed_eval.rs accumulates the cosine in
# f32 (error ~1e-7); `rank` computes it in f64, so near-equal pairs may swap.
TIE_TOL = 1e-6

STOP, ETA_EXIT, DISK_EXIT = 2, 3, 4


class Stop(SystemExit):
    def __init__(self, msg, code=STOP):
        print(f"STOP: {msg}", file=sys.stderr, flush=True)
        super().__init__(code)


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def sha256_file(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def ids_sha(ids):
    """The harness's nodeIdsSha256: sha256 over `<id>\\n` per id, in order."""
    h = hashlib.sha256()
    for nid in ids:
        h.update(nid.encode() + b"\n")
    return h.hexdigest()


def write_json(path, obj):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, indent=1, sort_keys=True) + "\n")
    os.replace(tmp, path)


def read_jsonl(path):
    return [json.loads(line) for line in Path(path).read_text().splitlines() if line.strip()]


def write_jsonl(path, rows):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(r, sort_keys=True) + "\n" for r in rows))


def data_root():
    import gmesh_data  # eval/gmesh_data.py
    return gmesh_data.subdir("gm763", "GM763_DATA")


def default_eval_dir():
    return EMBEDDING / "v2"


# --- prep ----------------------------------------------------------------------
def candidate_texts(db):
    """(ids, languages, structured texts) of the embeddable nodes, in id order: the
    `rerank_eval.Corpus` loop, with gm423's `structured` form as the text."""
    from gm423_token_lengths import form_text
    from rerank_eval import text_to_embed
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    ids, langs, texts = [], [], []
    for nid, language, doc, sig, _fp in con.execute(
            "SELECT id, language, docComment, signature, filePath FROM nodes ORDER BY id"):
        full = text_to_embed(doc, sig)
        if full is None:
            continue
        ids.append(nid)
        langs.append(language)
        texts.append(form_text("structured", doc, sig, full))
    con.close()
    return ids, langs, texts


def ref_run(work, corpus, arm=REF):
    d = Path(work) / "runs" / arm / corpus
    man = json.loads((d / "manifest.json").read_text())
    rankings = {}
    for line in (d / "rankings.jsonl").read_text().splitlines():
        r = json.loads(line)
        rankings[r["id"]] = r
    return d, man, rankings


def fit_query_ids(man, queries):
    """The reference run's query ids in its order, held-out rows removed."""
    return [q for q in man["queryIds"] if not queries[q]["held_out"]]


def prep_main(a):
    from rerank_eval import load_queries
    out = Path(a.out or data_root() / "prep")
    meta = {"refArm": REF, "work": str(a.work), "evalDir": str(a.eval_dir), "corpora": {}}
    for corpus in CORPORA:
        _, man, rankings = ref_run(a.work, corpus)
        queries, hashes = load_queries(a.eval_dir, corpus)
        if hashes != man["queryFiles"]:
            raise Stop(f"{corpus}: query files differ from {REF}'s manifest")
        ids, langs, texts = candidate_texts(Path(a.work) / f"{corpus}.sqlite")
        got = ids_sha(ids)
        if got != man["nodeIdsSha256"] or len(ids) != man["nodeCount"]:
            raise Stop(f"C2 {corpus}: {len(ids)} ids hash to {got}, {REF} has {man['nodeCount']} / "
                       f"{man['nodeIdsSha256']}")
        fit = fit_query_ids(man, queries)
        held = [q for q in fit if queries[q]["held_out"]]
        if held:
            raise Stop(f"C3 {corpus}: {len(held)} held-out ids in the FIT list")
        d = out / corpus
        write_jsonl(d / "nodes.jsonl", [{"id": i, "language": l, "text": t} for i, l, t in zip(ids, langs, texts)])
        write_jsonl(d / "queries.jsonl", [{"id": q, "text": queries[q]["text"]} for q in fit])
        write_jsonl(d / "labels.jsonl", [{"id": q, "language": queries[q]["language"],
                                           "positive": queries[q]["positive"], "mechanical": queries[q]["mechanical"],
                                           "expected": rankings[q]["expected"]} for q in fit])
        # C3, re-read: what encode will see holds no held-out id.
        written = [r["id"] for r in read_jsonl(d / "queries.jsonl")]
        if any(queries[q]["held_out"] for q in written) or written != fit:
            raise Stop(f"C3 {corpus}: queries.jsonl does not hold exactly the FIT ids")
        meta["corpora"][corpus] = {
            "nodeCount": len(ids), "nodeIdsSha256": got, "snapshotSha256": man["snapshotSha256"],
            "queryFiles": man["queryFiles"], "fitQueries": len(fit), "fitQueryIdsSha256": ids_sha(fit),
            "heldOutDropped": len(man["queryIds"]) - len(fit),
            "nodesSha256": sha256_file(d / "nodes.jsonl"), "queriesSha256": sha256_file(d / "queries.jsonl"),
        }
        log(f"prep {corpus}: {len(ids)} nodes (C2 ok), {len(fit)} FIT queries, "
            f"{len(man['queryIds']) - len(fit)} held-out dropped (C3 ok)")
    write_json(out / "manifest.json", meta)
    n = sum(c["nodeCount"] for c in meta["corpora"].values())
    q = sum(c["fitQueries"] for c in meta["corpora"].values())
    log(f"prep: {n} nodes, {q} FIT queries -> {out}")
    return 0


# --- encode ----------------------------------------------------------------------
def pick_hf_dir(arg, out=None):
    """`auto`: the instance store of a g5 (DLAMI mounts it at /opt/dlami/nvme) when writable,
    else beside the job's out dir (<work>/out/<step> -> <work>/gm763-hf); None: $GM763_HF,
    else <gm763 data>/hf; anything else as given."""
    if arg and arg != "auto":
        return Path(arg)
    if os.environ.get("GM763_HF"):
        return Path(os.environ["GM763_HF"])
    if arg == "auto":
        nvme = Path("/opt/dlami/nvme")
        if nvme.is_dir() and os.access(nvme, os.W_OK):
            return nvme / "gm763-hf"
        return (Path(out).resolve().parents[1] if out else Path.cwd()) / "gm763-hf"
    return data_root() / "hf"


def snapshot_dir(hf_dir, key):
    m = MODELS[key]
    return Path(hf_dir) / f"{m['repo'].split('/')[-1]}@{m['revision']}"


def fetch_snapshot(key, hf_dir):
    """Download MODELS[key] at its revision into hf_dir (files present are kept), then
    check every LFS file's size and sha256. Exits DISK_EXIT when the free space cannot
    hold the missing files plus 2 GB."""
    from huggingface_hub import hf_hub_download
    m = MODELS[key]
    dest = snapshot_dir(hf_dir, key)
    dest.mkdir(parents=True, exist_ok=True)
    missing = sum(size for rel, (size, _) in m["lfs"].items()
                  if not (dest / rel).is_file() or (dest / rel).stat().st_size != size)
    free = shutil.disk_usage(dest).free
    log(f"snapshot {m['repo']}@{m['revision'][:12]}: {missing / 1e9:.2f} GB to fetch, "
        f"{free / 1e9:.1f} GB free at {dest}")
    if missing and free < missing + 2e9:
        raise Stop(f"{dest}: {free / 1e9:.1f} GB free, need {missing / 1e9:.1f} + 2 GB", DISK_EXIT)
    t0 = time.monotonic()
    for rel in m["files"] + sorted(m["lfs"]):
        p = dest / rel
        if not p.is_file() or (rel in m["lfs"] and p.stat().st_size != m["lfs"][rel][0]):
            hf_hub_download(m["repo"], rel, revision=m["revision"], local_dir=str(dest))
    bad = []
    for rel, (size, sha) in sorted(m["lfs"].items()):
        p = dest / rel
        if p.stat().st_size != size:
            bad.append(f"{rel}: {p.stat().st_size} B != {size}")
        elif sha256_file(p) != sha:
            bad.append(f"{rel}: sha256 differs from the pin")
    if bad:
        raise Stop(f"{dest}: {bad}")
    log(f"snapshot ready in {time.monotonic() - t0:.0f} s, LFS sha256 verified")
    return dest


def torch_device(name):
    import torch
    if name == "cuda" and not torch.cuda.is_available():
        raise Stop("--device cuda but torch sees no CUDA device")
    return torch.device(name)


def load_tokenizer(snap):
    from transformers import AutoTokenizer
    tok = AutoTokenizer.from_pretrained(str(snap), padding_side="left")
    if tok.pad_token_id is None:
        tok.pad_token = tok.eos_token
    return tok


def load_model(snap, device, dtype):
    import torch
    from transformers import AutoModel
    kw = {"torch_dtype": dtype, "low_cpu_mem_usage": True}
    if device.type == "cuda":
        kw["device_map"] = {"": device.index or 0}
    m = AutoModel.from_pretrained(str(snap), **kw).eval()
    if device.type != "cuda":
        m.to(device)
    torch.set_grad_enabled(False)
    return m


def last_token_pool(hidden, mask):
    """The Qwen3-Embedding card's `last_token_pool`: the hidden state of each row's last
    real token, for left- or right-padded batches."""
    import torch
    left_padding = mask[:, -1].sum() == mask.shape[0]
    if left_padding:
        return hidden[:, -1]
    lengths = mask.sum(dim=1) - 1
    return hidden[torch.arange(hidden.shape[0], device=hidden.device), lengths]


def embed_batch(model, tok, texts, device, max_tokens=MAX_TOKENS):
    import torch.nn.functional as F
    enc = tok(texts, padding=True, truncation=True, max_length=max_tokens, return_tensors="pt").to(device)
    out = model(**enc)
    emb = last_token_pool(out.last_hidden_state, enc["attention_mask"])
    return F.normalize(emb.float(), p=2, dim=1).cpu().numpy()


def c0_scores(model, tok, device):
    texts = [QWEN_WEB + q for q in C0_QUERIES] + C0_DOCS
    e = embed_batch(model, tok, texts, device, max_tokens=8192)
    return (e[:2] @ e[2:].T).astype(np.float64).tolist()


def c0_check(key, snap, device, dtype_name):
    """C0 in fp32 (the gate) and, when the arm encodes in a lower precision, in that
    dtype too (bounded by C0_LOW_PRECISION_TOL)."""
    import torch
    ref = MODELS[key]["c0"]
    if ref is None:
        return {"applies": False, "reason": "the card prints no reference scores"}
    res = {"applies": True, "reference": ref, "tolerance": C0_TOL, "lowPrecisionTolerance": C0_LOW_PRECISION_TOL,
           "runs": {}}
    tok = load_tokenizer(snap)
    dtypes = ["float32"] + ([dtype_name] if dtype_name != "float32" else [])
    for name_ in dtypes:
        model = load_model(snap, device, getattr(torch, name_))
        got = c0_scores(model, tok, device)
        del model
        if device.type == "cuda":
            torch.cuda.empty_cache()
        diff = max(abs(g - r) for gr, rr_ in zip(got, ref) for g, r in zip(gr, rr_))
        res["runs"][name_] = {"scores": got, "maxAbsDiff": diff}
        log(f"C0 {key} {name_}: {np.round(got, 4).tolist()} vs card {np.round(ref, 4).tolist()}, "
            f"max |diff| {diff:.5f}")
    res["pass"] = (res["runs"]["float32"]["maxAbsDiff"] <= C0_TOL
                   and all(v["maxAbsDiff"] <= C0_LOW_PRECISION_TOL for v in res["runs"].values()))
    return res


def shuffle_words(texts, corpus):
    """embed_eval.rs `shuffle_words` per text (split on whitespace, shuffle, join with one
    space), one seeded stream per corpus over the texts in id order."""
    rng = random.Random(f"{SEED}:{corpus}")
    out = []
    for t in texts:
        w = t.split()
        rng.shuffle(w)
        out.append(" ".join(w))
    return out


def plan_batches(lengths, budget, max_rows):
    """Row indices grouped longest first, each group's rows x its longest row <= budget
    padded tokens (a single row may exceed it) and at most max_rows rows."""
    order = sorted(range(len(lengths)), key=lambda i: (-lengths[i], i))
    batches, cur = [], []
    for i in order:
        width = lengths[cur[0]] if cur else lengths[i]
        if cur and ((len(cur) + 1) * width > budget or len(cur) >= max_rows):
            batches.append(cur)
            cur = []
        cur.append(i)
    if cur:
        batches.append(cur)
    return batches


def load_prep(prep, limit=None):
    man = json.loads((Path(prep) / "manifest.json").read_text())
    data = {}
    for corpus in CORPORA:
        nodes = read_jsonl(Path(prep) / corpus / "nodes.jsonl")
        queries = read_jsonl(Path(prep) / corpus / "queries.jsonl")
        if ids_sha([n["id"] for n in nodes]) != man["corpora"][corpus]["nodeIdsSha256"]:
            raise Stop(f"C2 {corpus}: prep nodes do not hash to the prep manifest")
        if limit:
            nodes, queries = nodes[:limit], queries[:limit]
        data[corpus] = (nodes, queries)
    return man, data


def save_checkpoint(path, cfg_sha, done):
    path = Path(path)
    tmp = path.with_name(path.name + ".tmp")
    arrays = {"__cfg__": np.frombuffer(cfg_sha.encode(), dtype=np.uint8)}
    for corpus, (nv, qv) in done.items():
        arrays[f"{corpus}::nodes"] = nv
        arrays[f"{corpus}::queries"] = qv
    with open(tmp, "wb") as f:
        np.savez(f, **arrays)
    os.replace(tmp, path)


def load_checkpoint(path, cfg_sha):
    path = Path(path)
    if not path.exists():
        return {}
    z = np.load(path)
    if bytes(z["__cfg__"]).decode() != cfg_sha:
        raise Stop(f"{path}: written for another config")
    done = {}
    for corpus in CORPORA:
        if f"{corpus}::nodes" in z.files:
            done[corpus] = (z[f"{corpus}::nodes"], z[f"{corpus}::queries"])
    return done


def write_vectors(path, arr):
    np.ascontiguousarray(arr, dtype="<f4").tofile(path)


def read_vectors(path, dim):
    v = np.fromfile(path, dtype="<f4")
    if v.size % dim:
        raise Stop(f"{path}: {v.size} floats is not a multiple of dimension {dim}")
    return v.reshape(-1, dim)


def arm_spec(name, c4_base=None):
    """ARMS[name]; for T-x-ws with c4_base, the base arm's model and prompt with words
    shuffled, so C4 can run on any gated arm's model."""
    arm = dict(ARMS[name])
    if c4_base:
        if name != "T-x-ws" or ARMS[c4_base]["role"] != "gated":
            raise Stop(f"--c4-base {c4_base}: only for --arm T-x-ws, with a gated base arm")
        arm.update(model=ARMS[c4_base]["model"], prompt=ARMS[c4_base]["prompt"], base=c4_base)
    return arm


def encode_main(a):
    import torch
    arm = arm_spec(a.arm, a.c4_base)
    key = arm["model"]
    m = MODELS[key]
    prep = Path(a.prep or os.environ.get("GM763_PREP") or data_root() / "prep")
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    device = torch_device(a.device)
    dtype_name = "bfloat16" if device.type == "cuda" else "float32"
    _, data = load_prep(prep, a.limit)
    cfg = {"arm": a.arm, "repo": m["repo"], "revision": m["revision"], "prompt": arm["prompt"],
           "wordsShuffled": bool(arm.get("words_shuffled")), "maxTokens": MAX_TOKENS, "dtype": dtype_name,
           "prepManifestSha256": sha256_file(prep / "manifest.json"), "limit": a.limit}
    if arm.get("base"):
        cfg["c4Base"] = arm["base"]
    cfg_sha = hashlib.sha256(json.dumps(cfg, sort_keys=True).encode()).hexdigest()
    info = {"config": cfg, "configSha256": cfg_sha, "device": str(device), "torch": torch.__version__,
            "gpu": torch.cuda.get_device_name(0) if device.type == "cuda" else None,
            "uptimeAtStart": subprocess.run(["uptime"], check=False, capture_output=True, text=True).stdout.strip()}
    import transformers
    info["transformers"] = transformers.__version__
    t_all = time.monotonic()
    hf_dir = pick_hf_dir(a.hf_dir, out)
    hf_dir.mkdir(parents=True, exist_ok=True)
    snap = fetch_snapshot(key, hf_dir)
    info["snapshotSeconds"] = round(time.monotonic() - t_all, 1)
    t0 = time.monotonic()
    info["c0"] = c0_check(key, snap, device, dtype_name)
    if info["c0"]["applies"] and not info["c0"]["pass"]:
        write_json(out / "encode.json", info)
        raise Stop(f"C0 {key}: card example not reproduced within {C0_TOL}")
    info["c0Seconds"] = round(time.monotonic() - t0, 1)

    tok = load_tokenizer(snap)
    work = {}
    for corpus, (nodes, queries) in data.items():
        ntexts = [n["text"] for n in nodes]
        if arm.get("words_shuffled"):
            ntexts = shuffle_words(ntexts, corpus)
        qtexts = [arm["prompt"] + q["text"] for q in queries]
        nlen = [len(x) for x in tok(ntexts, truncation=True, max_length=MAX_TOKENS)["input_ids"]]
        nfull = [len(x) for x in tok(ntexts, truncation=False)["input_ids"]]
        qlen = [len(x) for x in tok(qtexts, truncation=True, max_length=MAX_TOKENS)["input_ids"]]
        work[corpus] = {"ntexts": ntexts, "qtexts": qtexts, "nlen": nlen, "qlen": qlen,
                        "truncated": sum(f > MAX_TOKENS for f in nfull)}
    ckpt = out / "checkpoint.pt"
    done = load_checkpoint(ckpt, cfg_sha)
    if done:
        log(f"resumed: {sorted(done)} done")
    padded = {c: sum(sum(len(b) * max(w[k][i] for i in b) for b in plan_batches(w[k], a.batch_tokens, a.max_rows))
                     for k in ("nlen", "qlen")) for c, w in work.items()}
    # The ETA covers only what this attempt encodes: corpora in the checkpoint are skipped.
    total_padded = sum(v for c, v in padded.items() if c not in done)
    info["paddedTokens"] = sum(padded.values())
    info["paddedTokensThisAttempt"] = total_padded
    info["realTokens"] = sum(sum(w["nlen"]) + sum(w["qlen"]) for w in work.values())

    t0 = time.monotonic()
    model = load_model(snap, device, getattr(torch, dtype_name))
    info["loadSeconds"] = round(time.monotonic() - t0, 1)
    eos = tok.eos_token_id
    last_ids = {}

    t_enc, padded_done, probed = time.monotonic(), 0, False

    def run(texts, lengths):
        nonlocal padded_done, probed
        vecs = np.zeros((len(texts), m["dimension"]), dtype=np.float32)
        for b in plan_batches(lengths, a.batch_tokens, a.max_rows):
            batch = [texts[i] for i in b]
            enc_ids = tok(batch, truncation=True, max_length=MAX_TOKENS)["input_ids"]
            for ids in enc_ids:
                last_ids[ids[-1]] = last_ids.get(ids[-1], 0) + 1
            vecs[b] = embed_batch(model, tok, batch, device)
            padded_done += len(b) * max(lengths[i] for i in b)
            el = time.monotonic() - t_enc
            if not probed and (padded_done >= 0.03 * total_padded or el >= 60) and padded_done < total_padded:
                probed = True
                eta = el / padded_done * (total_padded - padded_done)
                log(f"PROBE {a.arm}: {padded_done}/{total_padded} padded tokens in {el:.0f} s, "
                    f"encode ETA {eta / 60:.1f} min (limit {a.eta_limit_minutes})")
                info["probe"] = {"paddedDone": padded_done, "seconds": round(el, 1), "etaMinutes": round(eta / 60, 2)}
                if a.eta_limit_minutes and (el + eta) / 60 > a.eta_limit_minutes:
                    write_json(out / "encode.json", info)
                    raise Stop(f"ETA {(el + eta) / 60:.1f} min > --eta-limit-minutes {a.eta_limit_minutes}",
                               ETA_EXIT)
        return vecs

    for corpus in CORPORA:
        if corpus in done:
            continue
        w = work[corpus]
        t0 = time.monotonic()
        qv = run(w["qtexts"], w["qlen"])
        nv = run(w["ntexts"], w["nlen"])
        done[corpus] = (nv, qv)
        save_checkpoint(ckpt, cfg_sha, done)
        log(f"{a.arm} {corpus}: {len(nv)} nodes, {len(qv)} queries in {time.monotonic() - t0:.0f} s")
    info["encodeSeconds"] = round(time.monotonic() - t_enc, 1)

    info["corpora"] = {}
    for corpus in CORPORA:
        nodes, queries = data[corpus]
        nv, qv = done[corpus]
        d = out / corpus
        d.mkdir(parents=True, exist_ok=True)
        write_vectors(d / "vectors.bin", nv)
        write_vectors(d / "query_vectors.bin", qv)
        (d / "node_ids.txt").write_text("".join(n["id"] + "\n" for n in nodes))
        (d / "query_ids.txt").write_text("".join(q["id"] + "\n" for q in queries))
        w = work[corpus]
        info["corpora"][corpus] = {"nodes": len(nodes), "queries": len(queries),
                                   "nodeIdsSha256": ids_sha(n["id"] for n in nodes),
                                   "truncatedNodes": w["truncated"], "maxNodeTokens": max(w["nlen"], default=0),
                                   "vectorsSha256": sha256_file(d / "vectors.bin"),
                                   "queryVectorsSha256": sha256_file(d / "query_vectors.bin")}
    top = sorted(last_ids.items(), key=lambda kv: -kv[1])[:3]
    # Qwen3-Embedding's tokenizer appends <|endoftext|> (its pad id, not eos_token_id);
    # nomic-embed-code's appends nothing, so its last token is the text's own.
    endoftext = tok.convert_tokens_to_ids("<|endoftext|>")
    total = sum(last_ids.values()) or float("nan")  # nan: every corpus came from a checkpoint
    info["lastTokenIds"] = {"eosTokenId": eos, "top": [[tok.convert_ids_to_tokens(i), i, n] for i, n in top],
                            "eosShare": last_ids.get(eos, 0) / total,
                            "endoftextShare": last_ids.get(endoftext, 0) / total}
    info["dimension"] = m["dimension"]
    info["totalSeconds"] = round(time.monotonic() - t_all, 1)
    write_json(out / "encode.json", info)
    log(f"{a.arm}: done in {info['totalSeconds']:.0f} s; last token <|endoftext|> in "
        f"{info['lastTokenIds']['endoftextShare']:.3f} of rows")
    if a.drop_snapshot:
        shutil.rmtree(snap, ignore_errors=True)
    return 0


def c0_main(a):
    device = torch_device(a.device)
    hf_dir = pick_hf_dir(a.hf_dir)
    hf_dir.mkdir(parents=True, exist_ok=True)
    snap = fetch_snapshot(a.model, hf_dir)
    t0 = time.monotonic()
    res = c0_check(a.model, snap, device, "float32")
    res["seconds"] = round(time.monotonic() - t0, 1)
    print(json.dumps(res, indent=1))
    if res["applies"] and not res["pass"]:
        raise Stop(f"C0 {a.model} failed")
    return 0


# --- score -----------------------------------------------------------------------
def rank(qv, nv):
    """Per query, the indices of the top KEPT candidates by cosine, best first, ties by
    candidate order (embed_eval.rs `top_hits`), and their scores."""
    q = qv.astype(np.float64)
    n = nv.astype(np.float64)
    qn = np.linalg.norm(q, axis=1)
    nn = np.linalg.norm(n, axis=1)
    s = q @ n.T
    denom = np.outer(qn, nn)
    s = np.divide(s, denom, out=np.zeros_like(s), where=denom > 0)
    out = []
    for row in s:
        idx = np.argsort(-row, kind="stable")[:KEPT]
        out.append((idx, row[idx]))
    return out


def outcome(qid, corpus, label, hits, node_lang):
    exp = set(label["expected"])
    r = next((i + 1 for i, (nid, _) in enumerate(hits[:KEPT]) if nid in exp), None)
    return {"id": qid, "corpus": corpus, "language": label["language"], "positive": label["positive"],
            "mechanical": label["mechanical"], "held_out": False, "rank": r,
            "top": hits[0][1] if hits else None, "top_language": node_lang.get(hits[0][0]) if hits else None}


def load_labels(prep):
    labels, node_lang = {}, {}
    for corpus in CORPORA:
        for r in read_jsonl(Path(prep) / corpus / "labels.jsonl"):
            labels[r["id"]] = dict(r, corpus=corpus)
        for n in read_jsonl(Path(prep) / corpus / "nodes.jsonl"):
            node_lang[n["id"]] = n["language"]
    return labels, node_lang


def stored_outcomes(work, arm, labels, node_lang):
    """FIT outcomes of a stored run's rankings.jsonl (held-out rows never read into a metric)."""
    outs = {}
    for corpus in CORPORA:
        for line in (Path(work) / "runs" / arm / corpus / "rankings.jsonl").read_text().splitlines():
            r = json.loads(line)
            lab = labels.get(r["id"])
            if lab is None:
                continue
            outs[r["id"]] = outcome(r["id"], corpus, dict(lab, expected=r["expected"]),
                                    [(h[0], h[1]) for h in r["hits"]], node_lang)
    return outs


def rank_corpus(nv, qv, node_ids, query_ids):
    return {qid: [(node_ids[j], float(sc)) for j, sc in zip(idx, scs)]
            for qid, (idx, scs) in zip(query_ids, rank(qv, nv))}


def nl(o):
    return o["positive"] and not o["mechanical"]


def name(o):
    return o["positive"] and o["mechanical"]


def groups(outs, keep, fn):
    g = {}
    for o in outs.values():
        if keep(o):
            g.setdefault(o["language"], []).append(fn(o))
    return g


def paired(ref, cand, keep, fn):
    g = {}
    for qid, o in ref.items():
        if keep(o):
            g.setdefault(o["language"], []).append(fn(cand[qid]) - fn(o))
    return g


def summary_line(outs, keep):
    import rerank_eval as R
    r10 = R.bootstrap(groups(outs, keep, R.hit10))
    mrr = R.bootstrap(groups(outs, keep, R.rr))
    pl = {l: round(sum(v) / len(v), 3) for l, v in sorted(groups(outs, keep, R.hit10).items())}
    return f"r@10 {r10[0]:.3f} [{r10[1]:.3f},{r10[2]:.3f}] MRR {mrr[0]:.3f} [{mrr[1]:.3f},{mrr[2]:.3f}] {pl}"


def c1(work, labels, node_lang):
    """Rank the reference run's stored vectors with `rank` and compare with its stored
    rankings: top-10 ids per FIT query (a swap between stored scores within TIE_TOL excepted),
    the rank of the expected node, and the section 3 numbers."""
    stored = stored_outcomes(work, REF, labels, node_lang)
    ours, swaps, unexcused, examples, max_diff = {}, 0, 0, [], 0.0
    for corpus in CORPORA:
        d, man, rankings = ref_run(work, corpus)
        node_ids = (d / "node_ids.txt").read_text().split()
        if ids_sha(node_ids) != man["nodeIdsSha256"]:
            raise Stop(f"C1 {corpus}: stored node_ids.txt does not hash to the manifest")
        dim = man["dimension"]
        nv = read_vectors(d / "vectors.bin", dim)
        qv = read_vectors(d / "query_vectors.bin", dim)
        qids = man["queryIds"]
        if len(nv) != len(node_ids) or len(qv) != len(qids):
            raise Stop(f"C1 {corpus}: vector counts differ from the manifest")
        fit_rows = [i for i, q in enumerate(qids) if q in labels]
        hits = rank_corpus(nv, qv[fit_rows], node_ids, [qids[i] for i in fit_rows])
        for qid, h in hits.items():
            st = [(x[0], x[1]) for x in rankings[qid]["hits"]]
            st_score = dict(st)
            max_diff = max([max_diff] + [abs(sc - st_score[nid]) for nid, sc in h[:10] if nid in st_score])
            for pos in range(10):
                if h[pos][0] == st[pos][0]:
                    continue
                swaps += 1
                other = st_score.get(h[pos][0])
                if other is None or abs(other - st[pos][1]) > TIE_TOL:
                    unexcused += 1
                if len(examples) < 5:
                    examples.append({"query": qid, "pos": pos + 1, "stored": st[pos], "ours": h[pos],
                                         "storedScoreOfOurs": other})
            ours[qid] = outcome(qid, corpus, labels[qid], h, node_lang)
    rank_diff = sum(ours[q]["rank"] != stored[q]["rank"] for q in stored)
    lines = {"nl": summary_line(ours, nl), "name": summary_line(ours, name)}
    stored_lines = {"nl": summary_line(stored, nl), "name": summary_line(stored, name)}
    res = {"fitQueries": len(ours), "tieTolerance": TIE_TOL, "maxTop10ScoreDiff": max_diff, "top10Swaps": swaps, "top10Unexcused": unexcused, "examples": examples,
           "expectedRankDiffs": rank_diff, "ours": lines, "stored": stored_lines, "section3": SECTION3}
    res["pass"] = (unexcused == 0 and rank_diff == 0 and len(ours) == len(stored)
                   and lines == SECTION3 and stored_lines == SECTION3)
    return res


def arm_metrics(outs, refs):
    import rerank_eval as R
    pts = lambda b: None if b is None else [round(x * 100, 2) for x in b]
    m = {}
    for label, keep in (("nl", nl), ("name", name)):
        m[label] = {"r10": R.bootstrap(groups(outs, keep, R.hit10)), "mrr": R.bootstrap(groups(outs, keep, R.rr)),
                    "n": sum(keep(o) for o in outs.values()),
                    "perLang": {l: {"r10": sum(v) / len(v), "n": len(v)}
                                for l, v in sorted(groups(outs, keep, R.hit10).items())},
                    "perLangMrr": {l: sum(v) / len(v) for l, v in sorted(groups(outs, keep, R.rr).items())}}
    m["deltas"] = {}
    for rname, ref in refs.items():
        dl = {}
        for label, keep in (("nl", nl), ("name", name)):
            r10 = paired(ref, outs, keep, R.hit10)
            b10, bmrr = R.bootstrap(r10), R.bootstrap(paired(ref, outs, keep, R.rr))
            per = {l: sum(v) / len(v) for l, v in sorted(r10.items())}
            # "raw" (fractions, unrounded) is what go_rule reads; the *Pts fields are display only.
            dl[label] = {"r10Pts": pts(b10), "mrrPts": pts(bmrr),
                         "perLangR10Pts": {l: round(x * 100, 2) for l, x in per.items()},
                         "raw": {"r10": b10, "mrr": bmrr, "perLangR10": per}}
        m["deltas"][rname] = dl
    floors = R.fit_floors(list(outs.values()))
    m["floors"] = floors
    m["gm434"] = {}
    for label, keep in (("nl", lambda o: not o["mechanical"] and not o["held_out"]), ("name", R.name_all)):
        m["gm434"][label] = {l: R.gm434(list(outs.values()), floors, keep, l) for l in LANGS}
    return m


def go_rule(d):
    """G1-G4 of design section 4 on one gated arm's deltas vs CRE-ft fp32, decided on the
    unrounded fractions in d[...]["raw"]:
    d = {"nl": {"raw": {"r10": (point, lo, hi), "mrr": (...), "perLangR10": {lang: delta}}},
         "name": {"raw": {"r10": (...)}}}. Outcome: go (all four), borderline (G1 point clears
    +3.0 pts but its lower bound does not, G2-G4 pass), no-go."""
    nl_, nm = d["nl"]["raw"], d["name"]["raw"]
    g1 = nl_["r10"][1] >= G1_LO - EPS
    g2 = nl_["mrr"][1] > 0.0
    g3 = all(v >= G3_POINT - EPS for v in nl_["perLangR10"].values())
    g4 = nm["r10"][1] >= G4_LO - EPS
    clauses = {"G1": g1, "G2": g2, "G3": g3, "G4": g4}
    if all(clauses.values()):
        outcome_ = "go"
    elif not g1 and g2 and g3 and g4 and nl_["r10"][0] >= G1_LO - EPS:
        outcome_ = "borderline"
    else:
        outcome_ = "no-go"
    return {"clauses": clauses, "outcome": outcome_}


def verdict(arms, validity):
    """The screen's decision over the gated arms' go-rule outcomes. A borderline arm is a
    no-go (owner, 2026-12-14); the step 2 teacher is the passing arm with the highest FIT
    NL r@10 delta point."""
    if not all(v["pass"] for v in validity.values() if v.get("applies", True)):
        return {"decision": "invalid", "teacher": None,
                "why": [k for k, v in validity.items() if v.get("applies", True) and not v["pass"]]}
    go = [(a["deltaPoint"], n) for n, a in arms.items() if a["outcome"] == "go"]
    if go:
        return {"decision": "go", "teacher": max(go)[1]}
    border = sorted(n for n, a in arms.items() if a["outcome"] == "borderline")
    return {"decision": "no-go", "teacher": None, "borderline": border}


def c4_gate(v, c4):
    """A go whose teacher's model has not passed C4 becomes go-pending-c4: no step 2 until
    `encode --arm T-x-ws --c4-base <teacher>` has run and passed."""
    if v["decision"] != "go":
        return v
    on_model = bool(c4.get("applies")) and ARMS[v["teacher"]]["model"] == ARMS[c4["base"]]["model"]
    return dict(v, c4OnTeacherModel=on_model, decision="go" if on_model else "go-pending-c4")


def load_encoded(enc_dir):
    info = json.loads((Path(enc_dir) / "encode.json").read_text())
    arm = info["config"]["arm"]
    out = {}
    for corpus in CORPORA:
        d = Path(enc_dir) / corpus
        dim = info["dimension"]
        node_ids = (d / "node_ids.txt").read_text().split()
        query_ids = (d / "query_ids.txt").read_text().split()
        out[corpus] = (read_vectors(d / "vectors.bin", dim), read_vectors(d / "query_vectors.bin", dim),
                       node_ids, query_ids)
    return arm, info, out


def write_run(runs_out, run_name, corpus, man, node_ids, query_ids, hits, labels, info):
    d = Path(runs_out) / run_name / corpus
    d.mkdir(parents=True, exist_ok=True)
    (d / "node_ids.txt").write_text("".join(i + "\n" for i in node_ids))
    with open(d / "rankings.jsonl", "w") as f:
        for qid in query_ids:
            f.write(json.dumps({"id": qid, "expected": labels[qid]["expected"],
                                "hits": [[nid, sc] for nid, sc in hits[qid]]}) + "\n")
    cfg = info["config"]
    write_json(d / "manifest.json", {
        "variant": run_name, "corpus": corpus, "snapshotSha256": man["snapshotSha256"],
        "nodeIdsSha256": ids_sha(node_ids), "nodeCount": len(node_ids), "dimension": info["dimension"],
        "queryIds": query_ids, "queryIdsScope": "FIT only (held-out rows never encoded)",
        "queryFiles": man["queryFiles"], "modelSource": f"{cfg['repo']}@{cfg['revision']}",
        "queryPrompt": cfg["prompt"], "pooling": "last-token", "dtype": cfg["dtype"],
        "wordsShuffled": cfg["wordsShuffled"], "maxTokens": cfg["maxTokens"]})


def score_main(a):
    import rerank_eval as R
    from rerank_eval import load_queries
    R.SETTINGS.update(bootstrap_seed=SEED, bootstrap_resamples=RESAMPLES)
    prep = Path(a.prep or data_root() / "prep")
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    labels, node_lang = load_labels(prep)
    held = {}
    for corpus in CORPORA:
        qs, _ = load_queries(a.eval_dir, corpus)
        held.update({q: v["held_out"] for q, v in qs.items()})
    if any(held[q] for q in labels):
        raise Stop("C3: a held-out id is in the prep labels")
    t0 = time.monotonic()
    report = {"uptimeAtStart": subprocess.run(["uptime"], check=False, capture_output=True, text=True).stdout.strip(),
              "bootstrap": {"seed": SEED, "resamples": RESAMPLES}}
    report["c1"] = c1(a.work, labels, node_lang)
    log(f"C1: {'pass' if report['c1']['pass'] else 'FAIL'}: {report['c1']['top10Unexcused']} unexcused / "
        f"{report['c1']['top10Swaps']} top-10 swaps, {report['c1']['expectedRankDiffs']} rank diffs")
    log(f"C1 NL   ours   {report['c1']['ours']['nl']}")
    log(f"C1 name ours   {report['c1']['ours']['name']}")
    if not report["c1"]["pass"]:
        write_json(out / "report.json", report)
        raise Stop("C1 ranker parity failed; no teacher number is read")
    refs = {r: stored_outcomes(a.work, r, labels, node_lang) for r in REFERENCES}
    report["references"] = {r: {"nl": summary_line(o, nl), "name": summary_line(o, name)} for r, o in refs.items()}
    if a.c1_only:
        report["seconds"] = round(time.monotonic() - t0, 1)
        write_json(out / "report.json", report)
        return 0

    validity = {"C1": {"pass": report["c1"]["pass"]}}
    arms, encoded = {}, {}
    for enc_dir in a.encoded:
        arm, info, vecs = load_encoded(enc_dir)
        run_name = f"gm763-{arm}"
        outs = {}
        c2, c3 = True, True
        for corpus in CORPORA:
            _, man, _ = ref_run(a.work, corpus)
            nv, qv, node_ids, query_ids = vecs[corpus]
            c2 &= ids_sha(node_ids) == man["nodeIdsSha256"] and len(nv) == len(node_ids)
            c3 &= not any(held[q] for q in query_ids) and len(qv) == len(query_ids)
            c3 &= set(query_ids) == {q for q, l in labels.items() if l["corpus"] == corpus}
            if not (c2 and c3):
                raise Stop(f"{arm} {corpus}: C2 {c2} C3 {c3}")
            hits = rank_corpus(nv, qv, node_ids, query_ids)
            if a.runs_out:
                write_run(a.runs_out, run_name, corpus, man, node_ids, query_ids, hits, labels, info)
            for qid in query_ids:
                outs[qid] = outcome(qid, corpus, labels[qid], hits[qid], node_lang)
        encoded[arm] = {"outs": outs, "info": info}
        validity[f"C2 {arm}"] = {"pass": c2}
        validity[f"C3 {arm}"] = {"pass": c3}
        c0 = info["c0"]
        validity[f"C0 {arm}"] = {"applies": c0["applies"], "pass": c0.get("pass", True)}
        log(f"{arm}: NL {summary_line(outs, nl)}")
        log(f"{arm}: name {summary_line(outs, name)}")

    report["arms"] = {}
    for arm, e in encoded.items():
        m = arm_metrics(e["outs"], {"CRE-ft fp32": refs[REF], "jina int8": refs[JINA_INT8]})
        m["role"] = ARMS[arm]["role"]
        m["encode"] = {k: e["info"].get(k) for k in ("config", "c0", "lastTokenIds", "paddedTokens", "realTokens",
                                                      "encodeSeconds", "totalSeconds", "gpu", "device")}
        if ARMS[arm]["role"] == "gated":
            g = go_rule(m["deltas"]["CRE-ft fp32"])
            m["goRule"] = g
            arms[arm] = {"outcome": g["outcome"], "deltaPoint": m["deltas"]["CRE-ft fp32"]["nl"]["r10Pts"][0]}
        report["arms"][arm] = m

    rnd = R.bootstrap(groups(refs["random"], nl, R.hit10))[0]
    if "T-x-ws" in encoded:
        base = encoded["T-x-ws"]["info"]["config"].get("c4Base", ARMS["T-x-ws"]["base"])
        if base not in encoded:
            raise Stop(f"C4: T-x-ws is scored without its base arm {base}")
        xr = R.bootstrap(groups(encoded["T-x-ws"]["outs"], nl, R.hit10))[0]
        br = R.bootstrap(groups(encoded[base]["outs"], nl, R.hit10))[0]
        validity["C4"] = {"applies": True, "base": base, "xR10": xr, "baseR10": br, "randomR10": rnd,
                          "pass": xr < br - C4_DROP and rnd <= RANDOM_MAX}
    else:
        validity["C4"] = {"applies": False, "pass": True, "why": "no T-x-ws run (laptop route)", "randomR10": rnd}
    report["validity"] = validity
    report["verdict"] = verdict(arms, validity)
    report["verdict"] = c4_gate(report["verdict"], validity["C4"])
    report["seconds"] = round(time.monotonic() - t0, 1)
    write_json(out / "report.json", report)
    (out / "summary.txt").write_text(summary_text(report))
    print(summary_text(report))
    return 0


def summary_text(r):
    rows = [f"GM-763 teacher screen, FIT only, bootstrap seed {SEED} x {RESAMPLES}", f"load: {r['uptimeAtStart']}",
            f"C1: {'pass' if r['c1']['pass'] else 'FAIL'}", "", "references:"]
    for n, v in r.get("references", {}).items():
        rows.append(f"  {n:40s} NL {v['nl']}")
        rows.append(f"  {'':40s} name {v['name']}")
    rows.append("")
    for arm, m in r.get("arms", {}).items():
        d = m["deltas"]["CRE-ft fp32"]
        rows.append(f"{arm} ({m['role']}): NL r@10 {m['nl']['r10'][0]:.3f} MRR {m['nl']['mrr'][0]:.3f}; "
                    f"name r@10 {m['name']['r10'][0]:.3f} MRR {m['name']['mrr'][0]:.3f}")
        rows.append(f"  vs CRE-ft fp32 pts: NL r@10 {d['nl']['r10Pts']} MRR {d['nl']['mrrPts']} "
                    f"per-lang {d['nl']['perLangR10Pts']}; name r@10 {d['name']['r10Pts']}")
        if "goRule" in m:
            rows.append(f"  go rule: {m['goRule']['clauses']} -> {m['goRule']['outcome']}")
    rows.append("")
    rows.append("validity: " + ", ".join(f"{k} {'pass' if v['pass'] else 'FAIL'}"
                                         + ("" if v.get("applies", True) else " (n/a)")
                                         for k, v in r.get("validity", {}).items()))
    rows.append(f"verdict: {r.get('verdict')}")
    return "\n".join(rows) + "\n"


# --- cli -------------------------------------------------------------------------
def parse(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("prep")
    p.add_argument("--work", required=True, type=Path)
    p.add_argument("--eval-dir", type=Path, default=default_eval_dir())
    p.add_argument("--out", type=Path)
    e = sub.add_parser("encode")
    e.add_argument("--arm", required=True, choices=sorted(ARMS))
    e.add_argument("--out", required=True, type=Path)
    e.add_argument("--prep", type=Path, help="default $GM763_PREP, else <gm763 data>/prep")
    e.add_argument("--device", default="cpu", choices=["cpu", "cuda"])
    e.add_argument("--hf-dir", help="snapshot parent; `auto` on the instance")
    e.add_argument("--eta-limit-minutes", type=float)
    e.add_argument("--limit", type=int, help="first N nodes and queries per corpus (smoke)")
    e.add_argument("--batch-tokens", type=int, default=16384, help="padded tokens per forward pass")
    e.add_argument("--max-rows", type=int, default=128)
    e.add_argument("--c4-base", choices=sorted(a for a, v in ARMS.items() if v["role"] == "gated"),
                   help="T-x-ws only: shuffle the words under this gated arm's model and prompt "
                        "(default: ARMS['T-x-ws']['base'])")
    e.add_argument("--drop-snapshot", action="store_true", help="delete the snapshot after encoding")
    c = sub.add_parser("c0")
    c.add_argument("--model", required=True, choices=sorted(MODELS))
    c.add_argument("--device", default="cpu", choices=["cpu", "cuda"])
    c.add_argument("--hf-dir")
    s = sub.add_parser("score")
    s.add_argument("--work", required=True, type=Path)
    s.add_argument("--eval-dir", type=Path, default=default_eval_dir())
    s.add_argument("--prep", type=Path)
    s.add_argument("--out", required=True, type=Path)
    s.add_argument("--encoded", nargs="*", default=[], type=Path, help="encode --out dirs, one per arm")
    s.add_argument("--runs-out", type=Path, help="write runs/<gm763-arm>/<corpus>/ here (e.g. <work>/runs)")
    s.add_argument("--c1-only", action="store_true")
    return ap.parse_args(argv)


def main(argv=None):
    a = parse(argv)
    return {"prep": prep_main, "encode": encode_main, "c0": c0_main, "score": score_main}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
