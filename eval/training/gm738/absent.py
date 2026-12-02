#!/usr/bin/env python3
"""Absent negatives for retraining J (docs/design/GM-738-absent-negatives.md,
section 1, D1 option A: mined cross-repo transplants).

A row is a GM-456 query of repo X posed against another repo Y of the same
split, with Y's nodes judged not to answer it. Stages, one file per stage and
split under <out>/work/ (`--split train|dev`):

  select      donors: every v0.4-full query of the split's other repos; at most
              one query per (donor target, Y), drawn by the generator
              (SEED, split, Y's index). Tier by the base int8 max cosine over Y's
              nodes (stored mining vectors, no embedding): hard >= the base D6
              floor of Y's language (D6_BASE), random = the rest. Per language
              and tier COUNTS[split] x HARD_SHARE x OVERSAMPLE rows, spread
              evenly over the language's repos (a repo short of supply passes
              its rest to the others), drawn by the generator (SEED, split, Y's
              index, tier). `order` interleaves the repos round-robin: export
              keeps the first rows in that order.        -> select.<split>.jsonl
  candidates  base int8 top TOP_EMBED and BM25 top TOP_BM25 frame nodes of Y,
              interleaved (e1, b1, e2, b2, ...), duplicates dropped, capped at
              CAP; BM25 by `debug-embed-eval run --variant bm25` on an eval dir
              of `kind = "absent"` records, runs under <out>/work/runs.
                                                         -> mined.<split>.jsonl
  judge       requests in judge.py's one-row-per-target form (PER_REQUEST rows a
              pack, packs per Y), prompt prompts/judge_absent.md; --dry-run
              writes them, --stub-verdict adds non-answer stubs (pipeline tests),
              --run sends them through the GM-456 blind CLI route (claude_cli).
              The row is kept only when every candidate is `non-answer`; a row
              with any `answers`/`partial` or an unjudged candidate is dropped.
                                                         -> judged.<split>.jsonl
  guard       leak_guard.run_guard(absent=True): checks 1-5 of GM-456 and the
              absent-concept check (cosine >= ABSENT_COSINE to an eval absent
              query); hits are filtered out.             -> guarded.<split>.jsonl
  export      per (split, language) the first hard-quota hard rows by `order`
              (all when fewer survive), then random rows by `order` up to
              COUNTS (a hard shortfall is filled from random; manifest
              "hardShort" records it): <out>/train.jsonl, dev.jsonl,
              manifest.json (sha256s), card.md. A (split, language) short of
              COUNTS even after the fill stops (exit 1) unless --allow-short.

Paths: GM456_DATA (v0.4-full and its work dir), GM738_DATA (default
$GMESH_DATA/gm738); --out (default
$GM738_DATA/absent-v1). --limit N keeps the first N rows by `order` (dry runs).

usage: absent.py select --split train|dev [--limit N]
       absent.py candidates --split S [--bin target/release/g-mesh] [--threads 2]
       absent.py judge --split S --dry-run [--stub-verdict] | --run [--jobs N]
       absent.py verdicts --split S
       absent.py guard --split S [--eval-work DIR]
       absent.py export [--allow-short]
"""

import argparse
import json
import math
import os
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
TRAINING = HERE.parent
sys.path.insert(0, str(TRAINING))
import common as C  # noqa: E402
sys.path.append(str(Path(__file__).resolve().parents[2]))
import gmesh_data  # noqa: E402  (eval/gmesh_data.py)

VERSION = "v0.4-full"
SEED = 738
SPLITS = ("train", "dev")
COUNTS = {"train": 1000, "dev": 150}
HARD_SHARE = 0.5
OVERSAMPLE = 1.5
# base int8 D6 floors (GM-452 design section 3), the hard-tier cut
D6_BASE = {"go": 0.51, "python": 0.47, "rust": 0.57, "typescript": 0.46}
TOP_EMBED = 10
TOP_BM25 = 10
CAP = 15
PER_REQUEST = 20
EMBED_VARIANT = "jina-v2-base-code-int8-structured"
BM25_VARIANT = "bm25"
PROMPT = TRAINING / "prompts" / "judge_absent.md"
GEN_PROMPT = TRAINING / "prompts" / "generate.md"
STEP = "judge-absent"


def gm738_root():
    return gmesh_data.subdir("gm738", "GM738_DATA")


def stage_path(out, stage, split):
    return Path(out) / "work" / f"{stage}.{split}.jsonl"


# ---- stored vectors -------------------------------------------------------------------------
def load_run(repo, runs=None):
    """(node vectors, node ids, query vectors, query id -> row) of a repo's mining run."""
    import numpy as np
    d = Path(runs or C.work_dir() / "runs") / EMBED_VARIANT / repo
    m = json.loads((d / "manifest.json").read_text())
    dim = m["dimension"]
    v = np.fromfile(d / "vectors.bin", np.float32).reshape(-1, dim)
    q = np.fromfile(d / "query_vectors.bin", np.float32).reshape(-1, dim)
    ids = (d / "node_ids.txt").read_text().split()
    if v.shape[0] != m["nodeCount"] or len(ids) != v.shape[0] or q.shape[0] != len(m["queryIds"]):
        raise SystemExit(f"{d}: vectors, node ids and manifest disagree")
    return v, ids, q, {qid: i for i, qid in enumerate(m["queryIds"])}


# ---- select ---------------------------------------------------------------------------------
def pick_donors(queries, y, split, split_of, rng):
    """One query per donor target of the split's other repos, posed against y: targets in
    sorted order, the query drawn uniformly among the target's queries (sorted by id)."""
    by_target = defaultdict(list)
    for q in queries:
        if q["repo"] != y and split_of.get(q["repo"]) == split and q["split"] == split:
            by_target[q["target"]].append(q)
    out = []
    for t in sorted(by_target):
        qs = sorted(by_target[t], key=lambda q: q["id"])
        out.append(qs[int(rng.integers(len(qs)))])
    return out


def allocate(supply, n):
    """Even shares of n over the repos (sorted), each capped by its supply; what a repo
    cannot take goes to the others. Returns {repo: count}."""
    repos = sorted(supply)
    got = {r: 0 for r in repos}
    left = n
    while left > 0:
        open_ = [r for r in repos if got[r] < supply[r]]
        if not open_:
            break
        share, extra = divmod(left, len(open_))
        for i, r in enumerate(open_):
            take = min(share + (1 if i < extra else 0), supply[r] - got[r])
            got[r] += take
            left -= take
    return got


def quotas(split):
    """{tier: rows per language to export} and the over-sampled selection size."""
    n = COUNTS[split]
    hard = int(round(n * HARD_SHARE))
    want = {"hard": hard, "random": n - hard}
    return want, {t: int(math.ceil(k * OVERSAMPLE)) for t, k in want.items()}


def select_rows(queries, corpora, split, max_cos, seed=SEED, floors=D6_BASE, sizes=None):
    """The selection of one split. max_cos(y, [donor queries]) -> [base int8 max cosine over
    y's nodes]. sizes: {tier: rows per language} (default the over-sampled quotas).
    Returns (rows, supply report)."""
    import numpy as np
    split_of = {r: c["split"] for r, c in corpora.items()}
    lang_of = {r: c["language"] for r, c in corpora.items()}
    ys = sorted(r for r, s in split_of.items() if s == split)
    sizes = sizes or quotas(split)[1]
    split_code = SPLITS.index(split)
    pools = {}
    supply = {}
    for yi, y in enumerate(ys):
        rng = np.random.default_rng([seed, split_code, yi])
        donors = pick_donors(queries, y, split, split_of, rng)
        cos = max_cos(y, donors) if donors else []
        tiers = {"hard": [], "random": []}
        for q, c in zip(donors, cos):
            tiers["hard" if c >= floors[lang_of[y]] else "random"].append((q, float(c)))
        for ti, (t, rows) in enumerate(sorted(tiers.items())):
            perm = np.random.default_rng([seed, split_code, yi, ti]).permutation(len(rows))
            pools[(y, t)] = [rows[i] for i in perm]
            supply[(y, t)] = len(rows)
    out, report = [], {}
    for lang in sorted({lang_of[y] for y in ys}):
        lys = [y for y in ys if lang_of[y] == lang]
        for t in ("hard", "random"):
            got = allocate({y: supply[(y, t)] for y in lys}, sizes[t])
            report[f"{lang}/{t}"] = {"want": sizes[t], "got": sum(got.values()),
                                     "byRepo": {y: {"supply": supply[(y, t)], "taken": got[y]} for y in lys}}
            per = {y: pools[(y, t)][:got[y]] for y in lys}
            order = 0
            for k in range(max(got.values(), default=0)):
                for y in lys:
                    if k < len(per[y]):
                        q, c = per[y][k]
                        out.append(row_of(q, y, lang, split, t, c, order))
                        order += 1
    return out, report


def row_of(q, y, lang, split, tier, cos, order):
    return {"id": f"abs-{y}-{q['id']}", "split": split, "repo": y, "language": lang, "text": q["text"],
            "shape": q.get("shape", "phrase"), "target": q["target"], "donorRepo": q["repo"], "donorQuery": q["id"],
            "donorLanguage": q["language"], "tier": tier, "baseMaxCos": round(cos, 6), "order": order,
            "positives": [], "answersAlso": [], "negatives": []}


def stored_max_cos(runs=None):
    """max_cos for select_rows from the stored mining vectors (all of y's embedded nodes)."""
    cache = {}

    def run(repo):
        if repo not in cache:
            cache[repo] = load_run(repo, runs)
        return cache[repo]

    def f(y, donors):
        import numpy as np
        v = run(y)[0]
        out = np.empty(len(donors))
        by = defaultdict(list)
        for i, q in enumerate(donors):
            by[q["repo"]].append(i)
        for x, idx in by.items():
            _, _, qv, row = run(x)
            missing = [donors[i]["id"] for i in idx if donors[i]["id"] not in row]
            if missing:
                raise SystemExit(f"{x}: no stored query vector for {missing[:3]} ...")
            out[idx] = (qv[[row[donors[i]["id"]] for i in idx]] @ v.T).max(1)
        return out.tolist()
    return f


def cmd_select(a):
    vdir = C.version_dir(VERSION)
    queries = C.read_jsonl(vdir / "queries.jsonl")
    rows, report = select_rows(queries, C.corpora(), a.split, stored_max_cos())
    rows = limit(rows, a.limit)
    C.write_jsonl(stage_path(a.out, "select", a.split), rows)
    C.write_json(Path(a.out) / "work" / f"select.{a.split}.report.json", report)
    for k, v in report.items():
        print(f"select {a.split} {k}: {v['got']} of {v['want']} "
              + " ".join(f"{y}:{r['taken']}/{r['supply']}" for y, r in v["byRepo"].items()))
    print(f"select {a.split}: {len(rows)} rows -> {stage_path(a.out, 'select', a.split)}")


def limit(rows, n):
    """The first n rows by order within each (language, tier), round-robin over them."""
    if not n:
        return rows
    groups = defaultdict(list)
    for r in rows:
        groups[(r["language"], r["tier"])].append(r)
    for g in groups.values():
        g.sort(key=lambda r: r["order"])
    out, k = [], 0
    keys = sorted(groups)
    while len(out) < n and any(k < len(groups[g]) for g in keys):
        for g in keys:
            if k < len(groups[g]) and len(out) < n:
                out.append(groups[g][k])
        k += 1
    return out


# ---- candidates -----------------------------------------------------------------------------
def interleave(embed, bm25, cap=CAP):
    """[{key, sources, mining}] of e1, b1, e2, b2, ... without duplicates, capped."""
    out, at = [], {}
    for i in range(max(len(embed), len(bm25))):
        for src, lst in (("embed", embed), ("bm25", bm25)):
            if i >= len(lst):
                continue
            k, score = lst[i]
            if k in at:
                c = out[at[k]]
                c["sources"].append(src)
                c["mining"][f"{src}Rank"] = i + 1
                if src == "embed":
                    c["mining"]["embedCos"] = round(score, 6)
                continue
            at[k] = len(out)
            out.append({"key": k, "sources": [src], "sameFile": False,
                        "mining": {"embedRank": i + 1 if src == "embed" else None,
                                   "bm25Rank": i + 1 if src == "bm25" else None,
                                   "embedCos": round(score, 6) if src == "embed" else None}})
    return out[:cap]


def top_frame(scored, frame, k):
    """The first k (key, score) of `scored` ([(key or None, score)], best first) that are frame nodes."""
    out = []
    for key, s in scored:
        if key in frame:
            out.append((key, float(s)))
            if len(out) == k:
                break
    return out


def bm25_rankings(rows, out, binary, threads):
    """{row id: [(node id, score)]} from `debug-embed-eval run --variant bm25` over Y's snapshot."""
    import mine
    evd = Path(out) / "work" / "bm25-eval"
    (evd / "queries").mkdir(parents=True, exist_ok=True)
    mine.link(TRAINING / "corpora.toml", evd / "corpora.toml")
    mine.link(TRAINING / "variants.toml", evd / "variants.toml")
    mine.link(C.work_dir(), evd / "work")
    for old in (evd / "queries").glob("*.jsonl"):
        old.unlink()
    by = defaultdict(list)
    for r in rows:
        by[r["repo"]].append({"id": r["id"], "corpus": r["repo"], "language": r["language"], "kind": "absent",
                              "shape": r["shape"], "text": r["text"], "expected": [],
                              "derivation": f"GM-738 transplant of {r['donorQuery']}", "author": "transplant"})
    runs = Path(out) / "work" / "runs"
    env = dict(os.environ, G_MESH_EMBED_INTRA_THREADS=str(threads), G_MESH_EMBED_INTER_THREADS="1")
    got = {}
    for y, recs in sorted(by.items()):
        C.write_jsonl(evd / "queries" / f"{y}.jsonl", recs)
        cmd = ["taskpolicy", "-b", str(binary), "debug-embed-eval", "run", "--eval-dir", str(evd),
               "--variant", BM25_VARIANT, "--corpus", y, "--out", str(runs)]
        print("+", " ".join(cmd), flush=True)
        subprocess.run(cmd, env=env, check=True)
        for r in C.read_jsonl(runs / BM25_VARIANT / y / "rankings.jsonl"):
            got[r["id"]] = r["hits"]
    return got


def attach_candidates(rows, embed_top, bm25_top):
    """Rows with `negatives` = interleave(embed_top[id], bm25_top[id])."""
    return [dict(r, negatives=interleave(embed_top.get(r["id"], []), bm25_top.get(r["id"], []))) for r in rows]


def cmd_candidates(a):
    import numpy as np
    import mine
    vdir = C.version_dir(VERSION)
    rows = C.read_jsonl(stage_path(a.out, "select", a.split))
    frames, keys, runs = {}, {}, {}
    for y in sorted({r["repo"] for r in rows}):
        frames[y] = {n["key"] for n in C.load_nodes(vdir, y)}
        keys[y] = mine.snapshot_maps(y)[0]
    for x in sorted({r["donorRepo"] for r in rows} | {r["repo"] for r in rows}):
        runs[x] = load_run(x)
    embed_top = {}
    for r in rows:
        v, ids, _, _ = runs[r["repo"]]
        _, _, qv, row = runs[r["donorRepo"]]
        s = v @ qv[row[r["donorQuery"]]]
        order = np.argsort(-s, kind="stable")
        embed_top[r["id"]] = top_frame(((keys[r["repo"]].get(ids[i]), s[i]) for i in order), frames[r["repo"]], TOP_EMBED)
    hits = bm25_rankings(rows, a.out, a.bin, a.threads)
    bm25_top = {}
    for r in rows:
        if r["id"] not in hits:
            raise SystemExit(f"{r['id']}: no BM25 ranking")
        bm25_top[r["id"]] = top_frame(((keys[r["repo"]].get(n), s) for n, s in hits[r["id"]]), frames[r["repo"]], TOP_BM25)
    out = attach_candidates(rows, embed_top, bm25_top)
    C.write_jsonl(stage_path(a.out, "mined", a.split), out)
    n = [len(r["negatives"]) for r in out]
    print(f"candidates {a.split}: {len(out)} rows, candidates per row min {min(n)} mean {sum(n) / len(n):.1f} "
          f"max {max(n)}; sources {dict(Counter(s for r in out for c in r['negatives'] for s in c['sources']))}")


# ---- judge ----------------------------------------------------------------------------------
def node_map(rows):
    vdir = C.version_dir(VERSION)
    nodes = {}
    for repo in sorted({r["repo"] for r in rows} | {r["donorRepo"] for r in rows}):
        for n in C.load_nodes(vdir, repo):
            nodes[n["key"]] = n
    return nodes


def keep_absent(rows, verdicts):
    """(kept rows, dropped [{id, reason}]): a row is kept only when every candidate has a
    verdict and every verdict is `non-answer`; kept candidates carry their judge dict."""
    kept, dropped = [], []
    for r in rows:
        js = [verdicts.get((r["id"], c["key"])) for c in r["negatives"]]
        if not r["negatives"]:
            dropped.append({"id": r["id"], "reason": "no candidates"})
        elif any(j is None for j in js):
            dropped.append({"id": r["id"], "reason": f"{sum(j is None for j in js)} unjudged candidates"})
        elif any(j["verdict"] != "non-answer" for j in js):
            dropped.append({"id": r["id"], "reason": "verdicts " + json.dumps(dict(Counter(j["verdict"] for j in js)))})
        else:
            kept.append(dict(r, negatives=[dict(c, judge=dict(j)) for c, j in zip(r["negatives"], js)]))
    return kept, dropped


def requests_of(rows):
    import judge
    return judge.build_requests(rows, node_map(rows), PROMPT.read_text(), per_request=PER_REQUEST, per_row=True,
                                prefix=STEP)


def cmd_judge(a):
    import claude_cli
    import judge
    rows = C.read_jsonl(stage_path(a.out, "mined", a.split))
    requests = requests_of(rows)
    jdir = Path(a.out) / "work" / f"judge.{a.split}"
    C.write_jsonl(jdir / "requests.jsonl", requests)
    prompt_sha = C.sha256_file(PROMPT)
    chars = sum(len(json.dumps(r["params"])) for r in requests)
    pairs = sum(len(t["candidates"]) for r in requests for t in r["targets"])
    print(f"judge {a.split}: {len(requests)} requests, {pairs} (row, candidate) pairs, {chars} request chars "
          f"(~{chars // 4} input tokens before caching), prompt sha256 {prompt_sha}")
    if a.dry_run:
        if a.stub_verdict:
            stub = {"verdict": "non-answer", "model": "stub", "promptSha256": None, "customId": None, "stub": True}
            C.write_json(jdir / "verdicts.json", [[q, c, stub] for r in requests for t in r["targets"]
                                                  for q in t["queries"] for c in t["candidates"]])
            print(f"judge {a.split} --stub-verdict: {pairs} stub verdicts (non-answer)")
        return
    resp = jdir / "responses"
    claude_cli.run_step(STEP, requests, resp, a, judge.SCHEMA, PROMPT.read_text(), prompt_sha, judge.MODEL,
                        judge.EFFORT, PER_REQUEST, f"gm738-{a.split}")
    verdicts, skipped, unjudged, absent = judge.collect(requests, resp / STEP, prompt_sha)
    C.write_json(jdir / "verdicts.json", [[q, c, j] for (q, c), j in sorted(verdicts.items())])
    C.write_jsonl(jdir / "skipped.jsonl", skipped)
    print(f"judge {a.split} --run: {len(verdicts)} verdicts {dict(Counter(v['verdict'] for v in verdicts.values()))}, "
          f"{len(skipped)} skipped, {len(unjudged)} packs with unjudged pairs, {len(absent)} packs without a response")
    if absent:
        sys.exit(f"STOP judge: {len(absent)} packs have no stored response; re-send with --run --retry "
                 f"{' '.join(sorted(absent))}")


def cmd_verdicts(a):
    rows = C.read_jsonl(stage_path(a.out, "mined", a.split))
    jdir = Path(a.out) / "work" / f"judge.{a.split}"
    verdicts = {(q, c): j for q, c, j in json.loads((jdir / "verdicts.json").read_text())}
    kept, dropped = keep_absent(rows, verdicts)
    C.write_jsonl(stage_path(a.out, "judged", a.split), kept)
    C.write_jsonl(jdir / "dropped.jsonl", dropped)
    by = Counter((r["language"], r["tier"]) for r in kept)
    print(f"verdicts {a.split}: kept {len(kept)} of {len(rows)} rows (all candidates non-answer); dropped "
          f"{len(dropped)}; kept by language/tier {dict(sorted(by.items()))}")


# ---- guard ----------------------------------------------------------------------------------
def cmd_guard(a):
    import leak_guard as G
    rows = C.read_jsonl(stage_path(a.out, "judged", a.split))
    eval_work = Path(a.eval_work) if a.eval_work else G.default_eval_work()
    hits, report = G.run_guard(rows, node_map(rows), C.corpora(), str(C.EVAL), eval_work, GEN_PROMPT,
                               C.work_dir() / "qvec-cache", a.threads, absent=True)
    kept = G.filter_rows(rows, hits)
    C.write_jsonl(stage_path(a.out, "guarded", a.split), kept)
    C.write_jsonl(Path(a.out) / "work" / f"guard.{a.split}.leaks.jsonl", hits)
    report["kept"] = len(kept)
    C.write_json(Path(a.out) / "work" / f"guard.{a.split}.json", report)
    ab = report["nearestEvalAbsentCosine"]
    print(f"guard {a.split}: kept {len(kept)} of {len(rows)}; hits {report['hitsPerCheck']}; nearest eval absent "
          f"cosine {json.dumps(ab['quantiles'])}, dropped share {ab['droppedShare']}")
    if ab["droppedShare"] > 0.05:
        print(f"guard {a.split}: absent-concept drops {ab['droppedShare']:.1%} > 5%: owner decision (M4)")


# ---- export ---------------------------------------------------------------------------------
def export_rows(rows, split):
    """Per language: the first hard-quota hard rows by `order` (all of them when fewer
    survive), then random rows by `order` up to COUNTS[split], so a hard shortfall is
    filled from the random tier (train and dev alike). Returns (rows, short {lang: n}
    for a language below COUNTS even after the fill, hard_short {lang: hard rows taken}
    for a language below its hard quota)."""
    want, _ = quotas(split)
    groups = defaultdict(list)
    for r in rows:
        groups[(r["language"], r["tier"])].append(r)
    out, short, hard_short = [], {}, {}
    for lang in sorted({r["language"] for r in rows}):
        hard = sorted(groups[(lang, "hard")], key=lambda r: r["order"])[:want["hard"]]
        rand = sorted(groups[(lang, "random")], key=lambda r: r["order"])[:COUNTS[split] - len(hard)]
        out += hard + rand
        if len(hard) < want["hard"]:
            hard_short[lang] = len(hard)
        if len(hard) + len(rand) < COUNTS[split]:
            short[lang] = len(hard) + len(rand)
    return out, short, hard_short


def card(manifest):
    lines = ["# GM-738 absent-v1", "", "Absent negatives: GM-456 v0.4-full queries of repo X posed against repo Y",
             "of the same split, kept only when every candidate of Y (base int8 top 10 + BM25 top 10, capped",
             f"at {CAP}, frame nodes) was judged non-answer (prompt judge_absent.md, {manifest['judgeModel']}).",
             "Leak guard: GM-456 checks 1-5 and absent-concept (cosine >= 0.85 to an eval absent query).", "",
             "| split | language | hard | random | total |", "|---|---|---|---|---|"]
    for split, c in manifest["counts"].items():
        for lang, t in sorted(c.items()):
            lines.append(f"| {split} | {lang} | {t.get('hard', 0)} | {t.get('random', 0)} | {sum(t.values())} |")
    lines += ["", f"seed {SEED}; floors {json.dumps(D6_BASE)}; short {json.dumps(manifest['short'])}; "
              f"hard tier short (filled from random) {json.dumps(manifest['hardShort'])}", ""]
    return "\n".join(lines)


def cmd_export(a):
    import judge
    out = Path(a.out)
    files, counts, short, hard_short, inputs = {}, {}, {}, {}, {}
    for split in SPLITS:
        src = stage_path(out, "guarded", split)
        rows, sh, hsh = export_rows(C.read_jsonl(src), split)
        inputs[src.name] = C.sha256_file(src)
        C.write_jsonl(out / f"{split}.jsonl", rows)
        files[f"{split}.jsonl"] = C.sha256_file(out / f"{split}.jsonl")
        counts[split] = {lang: dict(Counter(r["tier"] for r in rows if r["language"] == lang))
                         for lang in sorted({r["language"] for r in rows})}
        if sh:
            short[split] = sh
        if hsh:
            hard_short[split] = hsh
    man = {"version": "absent-v1", "source": f"gm456/{VERSION}", "seed": SEED, "floors": D6_BASE,
           "counts": counts, "want": COUNTS, "hardShare": HARD_SHARE, "oversample": OVERSAMPLE,
           "candidates": {"embed": TOP_EMBED, "bm25": TOP_BM25, "cap": CAP}, "judgeModel": judge.MODEL,
           "judgePromptSha256": C.sha256_file(PROMPT), "inputs": inputs, "short": short,
           "hardShort": hard_short, "files": files}
    C.write_json(out / "manifest.json", man)
    (out / "card.md").write_text(card(man))
    print(f"export: {json.dumps(counts)}; files {files}")
    if hard_short:
        print(f"export: hard tier short of {quotas('dev')[0]['hard']} (dev) / {quotas('train')[0]['hard']} (train) "
              f"per language, filled from random: {hard_short}")
    if short:
        msg = f"export: short of {COUNTS} per language: {short}"
        if not a.allow_short:
            sys.exit("STOP " + msg)
        print(msg + " (--allow-short)")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    ps = {name: sub.add_parser(name) for name in ("select", "candidates", "judge", "verdicts", "guard", "export")}
    for name, p in ps.items():
        p.add_argument("--out", type=Path, default=gm738_root() / "absent-v1")
        if name != "export":
            p.add_argument("--split", choices=SPLITS, required=True)
    ps["select"].add_argument("--limit", type=int, help="keep the first N rows by order (dry runs)")
    ps["candidates"].add_argument("--bin", type=Path, default=C.REPO / "target" / "release" / "g-mesh")
    ps["candidates"].add_argument("--threads", type=int, default=2)
    mode = ps["judge"].add_mutually_exclusive_group(required=True)
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--run", action="store_true")
    ps["judge"].add_argument("--stub-verdict", action="store_true")
    import claude_cli
    claude_cli.add_run_args(ps["judge"])
    ps["guard"].add_argument("--eval-work")
    ps["guard"].add_argument("--threads", type=int, default=2)
    ps["export"].add_argument("--allow-short", action="store_true")
    a = ap.parse_args(argv)
    if a.cmd == "judge" and a.stub_verdict and not a.dry_run:
        ap.error("--stub-verdict goes with --dry-run")
    {"select": cmd_select, "candidates": cmd_candidates, "judge": cmd_judge, "verdicts": cmd_verdicts,
     "guard": cmd_guard, "export": cmd_export}[a.cmd](a)
    return 0


if __name__ == "__main__":
    sys.exit(main())
