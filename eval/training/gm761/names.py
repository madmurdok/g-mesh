#!/usr/bin/env python3
"""Name rows for the round-2 CRE fine-tune (docs/design/GM-761-round2.md, section 3).

Structural only: no model writes or labels a row.

Candidates, per GM-456 repo (v0.4-full/nodes/<repo>.jsonl, the embeddable non-test
frame): export_mechanical.mechanical_candidates, the predicate of the eval's mechanical
name queries, with the repo's corpora.toml language; one row per name. A candidate
whose node has no structured text in the gm730 windows (the texts training reads) is
dropped (`noText`).

Row (GM-456 queries schema, `shape` "name"): `text` the bare name, `target` the
candidate, `positives` every frame node of the repo carrying the name, `negatives` up to
NEGATIVES keys, never a node carrying the name, interleaved a, b, a, b, ...:
  a  nodes whose structured text holds the name as a whole identifier, by BM25 of the
     name's terms (leak_guard.terms) over the repo's structured texts;
  b  nodes whose own name shares an identifier part (name_parts) with the query, by the
     number of shared parts.
Ties in both lists are broken by a shuffle seeded with (SEED, repo, name).

Leak guard (section 3 table), each dropped row counted under the first check that fires:
  repo        leak_guard.repo_identity (the row's repo is an eval corpus or its fork)
  exactName   name_parts(name) equals name_parts of any eval query text (all studies,
              mechanical included, positive and absent)
  nearName    word Jaccard of the part lists >= leak_guard.QUERY_JACCARD with any eval
              query of shape "name"
  embed       jina int8 cosine >= leak_guard.COSINE with any eval query text
  code        a positive in leak_guard.code_hits (exact or near-duplicate eval span);
              a negative in code_hits is removed from the row, not the row
The eval queries are read whole (both halves of every file), so the guard cannot leak
the FIT/TEST split.

Counts: per split and language, up to COUNTS[split] rows sampled from the survivors
(generator (SEED, split, language)); train rows come from train repos only, dev rows
from dev repos only (corpora.toml `split`). Stop (exit 1, owner, M3) when go keeps
fewer than MIN_GO_TRAIN train rows or the guard drops more than MAX_DROP_SHARE of a
(split, language)'s candidates; the count is never topped up by loosening a check.
--accept-drop-share lets a build the owner has accepted pass the drop-share reasons
(never the go floor); the accepted reasons go into the manifest.

Output: <out>/train.jsonl, dev.jsonl, manifest.json (sha256 per file, counts, supply,
drop counts, seed, the predicate's source sha256).

usage: names.py [--dry] [--repos R ...] [--out DIR] [--eval-work DIR] [--threads N]
  --dry     print supply and drop counts; write nothing
  --repos   only these GM-456 repos (dry runs); writing a subset needs an explicit --out
"""

import argparse
import hashlib
import inspect
import json
import random
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
TRAINING = HERE.parent
sys.path.insert(0, str(TRAINING))
import common as C  # noqa: E402  (puts eval/embedding on sys.path)
import export_mechanical as EM  # noqa: E402
import gmesh_data  # noqa: E402

VERSION = "v0.4-full"
SEED = 761
SPLITS = ("train", "dev")
COUNTS = {"train": 1000, "dev": 150}
NEGATIVES = 7
MIN_GO_TRAIN = 700
MAX_DROP_SHARE = 0.20
CHECKS = ("repo", "exactName", "nearName", "embed", "code")
BM25_K1, BM25_B = 1.2, 0.75
IDENT_TOKEN = re.compile(r"[A-Za-z_$][A-Za-z0-9_$]*")
PART = re.compile(r"[A-Z]+(?=[A-Z][a-z])|[A-Z]?[a-z]+|[A-Z]+|[0-9]+")
EVAL_STUDIES = ("", "confirm", "v2/new")


def name_parts(text):
    """Lower-cased identifier parts of `text`: split on every non-alphanumeric character
    (`_`, `$`, spaces), on case changes (`parseHTTPRequest` -> parse, http, request) and
    between letters and digits."""
    return [p.lower() for p in PART.findall(text)]


def gm761_root():
    return gmesh_data.subdir("gm761", "GM761_DATA")


def windows_texts():
    """{node key: structured text} of the gm730 windows (train and dev), the texts the
    trainer reads ($GM730_WINDOWS, else <GM730_DATA>/windows)."""
    import os
    root = Path(os.environ.get("GM730_WINDOWS") or gmesh_data.subdir("gm730", "GM730_DATA") / "windows")
    out = {}
    for split in SPLITS:
        for t in C.read_jsonl(root / split / "texts.jsonl"):
            out[t["key"]] = t["structured"]
    return out


def eval_query_rows(eval_root):
    """[(id, text, shape)] of every eval query of the three studies, the files
    leak_guard.eval_queries reads (v2/queries is their concatenation)."""
    out = []
    root = Path(eval_root)
    for study in EVAL_STUDIES:
        base = root / study if study else root
        for sub in ("queries", "queries/mechanical"):
            for p in sorted((base / sub).glob("*.jsonl")):
                for q in C.read_jsonl(p):
                    out.append((f"{study or 'gm398'}:{q['id']}", q["text"], q.get("shape")))
    return out


def seeded_order(keys, *seed):
    """`keys` sorted, then shuffled by the generator `seed`: the tie order of a ranking."""
    out = sorted(keys)
    random.Random(":".join(str(s) for s in seed)).shuffle(out)
    return out


class RepoIndex:
    """Per repo: the structured texts' BM25 statistics, the whole-identifier index and the
    own-name part index of its frame nodes."""

    def __init__(self, nodes, texts):
        import leak_guard as G
        self.nodes = [n for n in nodes if n["key"] in texts]
        self.terms = {}
        self.df = Counter()
        self.ident = defaultdict(set)
        self.parts = defaultdict(set)
        self.own_parts = {}
        self.by_name = defaultdict(set)
        for n in nodes:
            self.by_name[n["name"]].add(n["key"])
        for n in self.nodes:
            k, t = n["key"], texts[n["key"]]
            tf = Counter(G.terms(t))
            self.terms[k] = (tf, sum(tf.values()))
            self.df.update(tf.keys())
            for w in set(IDENT_TOKEN.findall(t)):
                self.ident[w].add(k)
            ps = set(name_parts(n["name"]))
            self.own_parts[k] = ps
            for p in ps:
                self.parts[p].add(k)
        self.n = len(self.nodes)
        self.avgdl = (sum(dl for _, dl in self.terms.values()) / self.n) if self.n else 0.0

    def bm25(self, key, qterms):
        import math
        tf, dl = self.terms[key]
        s = 0.0
        for t in qterms:
            f = tf.get(t, 0)
            if not f:
                continue
            idf = math.log(1 + (self.n - self.df[t] + 0.5) / (self.df[t] + 0.5))
            s += idf * f * (BM25_K1 + 1) / (f + BM25_K1 * (1 - BM25_B + BM25_B * dl / self.avgdl))
        return s

    def negatives(self, repo, name, k=NEGATIVES):
        """Up to k keys: users of the name (a) and part-sharing names (b), interleaved."""
        import leak_guard as G
        carriers = self.by_name[name]
        qterms = G.terms(name)
        users = [x for x in seeded_order(self.ident.get(name, ()), SEED, repo, name, "a") if x not in carriers]
        users.sort(key=lambda x: -self.bm25(x, qterms))
        qparts = set(name_parts(name))
        shared = Counter()
        for p in qparts:
            for x in self.parts.get(p, ()):
                if x not in carriers:
                    shared[x] += 1
        alike = seeded_order(shared, SEED, repo, name, "b")
        alike.sort(key=lambda x: -shared[x])
        out, seen = [], set()
        for i in range(max(len(users), len(alike))):
            for lst in (users, alike):
                if i < len(lst) and lst[i] not in seen:
                    seen.add(lst[i])
                    out.append(lst[i])
                if len(out) == k:
                    return out
        return out


def build_candidates(vdir, corpora, texts, repos):
    """({repo: [row]}, {repo: {key: node}}, {(split, language): {"noText": n}}): every
    candidate name row of the repos, negatives attached, before the guard."""
    rows, nodes, pre = {}, {}, defaultdict(Counter)
    for repo in repos:
        meta = corpora[repo]
        rs = C.load_nodes(vdir, repo)
        nodes[repo] = {n["key"]: n for n in rs}
        cands, names = EM.mechanical_candidates(rs, meta["language"])
        idx = RepoIndex(rs, texts)
        out = []
        for r in cands:
            if r["key"] not in texts:
                pre[(meta["split"], meta["language"])]["noText"] += 1
                continue
            out.append({"id": None, "split": meta["split"], "repo": repo, "language": meta["language"],
                        "target": r["key"], "text": r["name"], "positives": [n["key"] for n in names[r["name"]]],
                        "answersAlso": [], "negatives": [{"key": x} for x in idx.negatives(repo, r["name"])],
                        "shape": "name"})
        rows[repo] = out
    return rows, nodes, pre


def guard(rows, nodes, corpora, eval_root, eval_work, cache_dir, threads):
    """(kept rows, {row id: first check that fired}, negatives removed, report): the
    section 3 leak checks. Rows need unique ids."""
    import leak_guard as G
    errors = G.verify_pins(eval_root)
    if errors:
        sys.exit("STOP: eval files differ from their pins:\n  " + "\n  ".join(errors))
    ev = eval_query_rows(eval_root)
    fired = {}

    def mark(rid, check):
        fired.setdefault(rid, check)

    bad_repos = {repo for repo, _ in G.repo_identity({r: corpora[r] for r in {x["repo"] for x in rows}},
                                                      eval_work, Path(eval_root) / "corpora.toml")}
    for r in rows:
        if r["repo"] in bad_repos:
            mark(r["id"], "repo")
    exact = {tuple(name_parts(t)) for _, t, _ in ev}
    for r in rows:
        if tuple(name_parts(r["text"])) in exact:
            mark(r["id"], "exactName")
    ev_names = [(i, " ".join(name_parts(t))) for i, t, s in ev if s == "name"]
    for r, (j, _) in zip(rows, G.nearest_jaccard([" ".join(name_parts(r["text"])) for r in rows], ev_names)):
        if j >= G.QUERY_JACCARD:
            mark(r["id"], "nearName")
    enc = G.Encoder(Path(eval_work) / G.MODEL_DIR, cache_dir, threads)
    cos = G.nearest_cosine(enc, [r["text"] for r in rows], [(i, t) for i, t, _ in ev])
    for r, (c, _) in zip(rows, cos):
        if c >= G.COSINE:
            mark(r["id"], "embed")
    by_key = {k: n for repo_nodes in nodes.values() for k, n in repo_nodes.items()}
    used = {k for r in rows for k in r["positives"]} | {c["key"] for r in rows for c in r["negatives"]}
    code = {k for k, _, _, _ in G.code_hits(used, by_key, G.eval_spans(eval_work, G.eval_keys(eval_root)))}
    kept, neg_removed = [], 0
    for r in rows:
        if any(k in code for k in r["positives"]):
            mark(r["id"], "code")
        if r["id"] in fired:
            continue
        negs = [c for c in r["negatives"] if c["key"] not in code]
        neg_removed += len(r["negatives"]) - len(negs)
        kept.append(dict(r, negatives=negs))
    report = {"evalQueries": len(ev), "evalNameQueries": len(ev_names), "badRepos": sorted(bad_repos),
              "thresholds": {"queryJaccard": G.QUERY_JACCARD, "cosine": G.COSINE},
              "nearestEvalCosine": C.quantiles([c for c, _ in cos])}
    return kept, fired, neg_removed, report


def sample(kept, split, lang):
    """Up to COUNTS[split] rows of one (split, language), drawn by (SEED, split, language),
    in (repo, candidate) order, ids `<repo>-n<NNNN>`."""
    pool = [r for r in kept if r["split"] == split and r["language"] == lang]
    rng = random.Random(f"{SEED}:{split}:{lang}")
    picked = sorted(rng.sample(range(len(pool)), min(COUNTS[split], len(pool))))
    return [pool[i] for i in picked]


def predicate_sha256():
    return hashlib.sha256(inspect.getsource(EM.mechanical_candidates).encode()).hexdigest()


def stop_reasons(supply, drops, counts, full):
    """The section 3 stop rule's reasons (owner, M3); the go floor applies to a full build."""
    out = []
    for (split, lang), n in sorted(supply.items()):
        d = sum(drops[(split, lang)].values())
        if n and d / n > MAX_DROP_SHARE:
            out.append(f"{split} {lang}: guard drops {d} of {n} ({d / n:.1%} > {MAX_DROP_SHARE:.0%})")
    go = counts.get(("train", "go"), 0)
    if full and go < MIN_GO_TRAIN:
        out.append(f"train go: {go} rows < {MIN_GO_TRAIN}")
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--dry", action="store_true", help="print supply and drop counts; write nothing")
    ap.add_argument("--repos", nargs="*", help="only these GM-456 repos")
    ap.add_argument("--out", type=Path, help="default $GM761_DATA/names-v1 (full builds only)")
    ap.add_argument("--eval-work", type=Path, help="eval snapshots, checkouts and models (default: leak_guard's)")
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--accept-drop-share", action="store_true",
                    help="owner accepted guard drops above MAX_DROP_SHARE (M3); the go floor still stops")
    a = ap.parse_args(argv)
    import leak_guard as G
    if a.repos and not a.dry and a.out is None:
        ap.error("a --repos subset is written only to an explicit --out")
    out = a.out or gm761_root() / "names-v1"
    vdir = C.version_dir(VERSION)
    corpora = C.corpora()
    repos = sorted(a.repos or C.node_repos(vdir))
    unknown = [r for r in repos if r not in corpora or corpora[r].get("split") not in SPLITS]
    if unknown:
        sys.exit(f"repos without a corpora.toml train/dev split: {unknown}")
    texts = windows_texts()
    by_repo, nodes, pre = build_candidates(vdir, corpora, texts, repos)
    rows = []
    for repo in repos:
        for i, r in enumerate(by_repo[repo], 1):
            rows.append(dict(r, id=f"{repo}-c{i:05d}"))
    supply = Counter((r["split"], r["language"]) for r in rows)
    eval_work = a.eval_work or G.default_eval_work()
    kept, fired, neg_removed, report = guard(rows, nodes, corpora, str(C.EVAL), eval_work,
                                             C.work_dir() / "qvec-cache", a.threads)
    drops = defaultdict(Counter)
    for r in rows:
        if r["id"] in fired:
            drops[(r["split"], r["language"])][fired[r["id"]]] += 1
    out_rows = {s: [] for s in SPLITS}
    counts = {}
    for split, lang in sorted(supply):
        picked = sample(kept, split, lang)
        counts[(split, lang)] = len(picked)
        out_rows[split] += picked
    for split in SPLITS:
        seq = Counter()
        renamed = []
        for r in out_rows[split]:
            seq[r["repo"]] += 1
            renamed.append(dict(r, id=f"{r['repo']}-n{seq[r['repo']]:04d}"))
        out_rows[split] = renamed
    nested = lambda d: {s: {l: v for (s2, l), v in sorted(d.items()) if s2 == s} for s in SPLITS}  # noqa: E731
    summary = {"seed": SEED, "repos": repos, "supply": nested(supply), "noText": nested({k: v["noText"] for k, v in pre.items()}),
               "drops": nested({k: {c: v.get(c, 0) for c in CHECKS} for k, v in drops.items()}),
               "negativesRemovedByCode": neg_removed, "counts": nested(counts), "want": COUNTS,
               "meanNegatives": {s: (sum(len(r["negatives"]) for r in out_rows[s]) / len(out_rows[s])) if out_rows[s] else None
                                 for s in SPLITS},
               "guard": report}
    print(json.dumps(summary, indent=1))
    reasons = stop_reasons(supply, drops, counts, full=not a.repos)
    for msg in reasons:
        print(f"STOP (owner, M3): {msg}")
    if a.dry:
        return 0
    accepted = [m for m in reasons if " guard drops " in m] if a.accept_drop_share else []
    if [m for m in reasons if m not in accepted]:
        return 1
    files = {}
    for split in SPLITS:
        C.write_jsonl(out / f"{split}.jsonl", out_rows[split])
        files[f"{split}.jsonl"] = C.sha256_file(out / f"{split}.jsonl")
    man = dict(summary, version="names-v1", source=f"gm456/{VERSION}", predicateSha256=predicate_sha256(),
               exportMechanicalSha256=C.sha256_file(Path(EM.__file__)), ownerAcceptedStops=accepted, files=files)
    C.write_json(out / "manifest.json", man)
    print(f"names: wrote {out}: {files}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
