"""GM-700 S22: dump the (query, CE text) pairs the quint8 cross-encoder scored, and load the logits
the Rust CrossEncoder produced for them as the score cache of ce-minilm-quint8-rust.

  dump   --work W --out DIR            DIR/pairs.jsonl ({"query","text"} per row) + DIR/keys.json
  import --work W --dir DIR --cache-dir C   DIR/logits.jsonl -> C/gm463-ce-minilm-quint8-rust.<corpus>.<key>.json,
                                       and the Rust-vs-Python agreement stats (DIR/agreement.json)

Pairs are the K=30 window of every query (scope all) with the model's own ship texts, the set
gm463_bakeoff.py quality scores for ce-minilm-quint8.

--ce picks the shipped cross-encoder (rerank_eval.SHIPPED_CE; default l6, the arms above; qat writes
the cache of ce-l6-qat-quint8-rust). The agreement stats cover the pairs whose Python logit is cached.

--eval-dir is the eval dir whose queries/ the windows belong to (default eval/embedding/v2).
--header-rule builds the GDScript ship texts with the product's header rule (python, the default) or
the rule as shipped before 4.45 (shipped) (gm462_ce_text.header_rule); the cache is keyed by text hash, so both rules share one cache-dir.
Give dump and import the same --eval-dir and --header-rule.

--st-runs picks the embedding run whose windows are scored (default: the jina run). The cache is keyed
by (corpus, query, text hash) in one file per corpus, so another embedder's pairs are added to the same
cache-dir and gm461/gm463 find them for that --st-runs; import with the same --st-runs as the dump.
"""
import argparse
import json
import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gm463_bakeoff as B  # noqa: E402
import gm462_ce_enriched as E  # noqa: E402
import rerank_eval as R  # noqa: E402
import gm462_ce_text as T  # noqa: E402

PY, RUST, K = "ce-minilm-quint8", "ce-minilm-quint8-rust", 30


class NoCache:
    def has(self, c, q, h):
        return False


def arms(a):
    """(Python arm, Rust arm) of the --ce choice."""
    return R.SHIPPED_CE[a.ce]["py"], R.SHIPPED_CE[a.ce]["rust"]


def setup(a):
    """`a.eval_dir` (default v2) and `a.header_rule` (default python, the product's) are optional on `a`."""
    py, _ = arms(a)
    eval_dir = Path(getattr(a, "eval_dir", None) or HERE / "v2")
    ns = argparse.Namespace(work=a.work, eval_dir=eval_dir, st_runs=a.st_runs or f"runs/{B.ST}", corpora=None)
    st_dir, corpora_dir = B.load_setup(ns)
    cs = B.load_corpora(a.work, ns.eval_dir, st_dir, corpora_dir, K)
    with T.header_rule(getattr(a, "header_rule", None) or "python"):
        B.build_model_texts(cs, a.work, py, ["ship"])
    need = B.model_need(cs, NoCache(), py, "ship", K, "all")
    return cs, need


def dump(a):
    cs, need = setup(a)
    a.out.mkdir(parents=True, exist_ok=True)
    byname = {c.name: c for c in cs}
    keys = []
    with open(a.out / "pairs.jsonl", "w") as f:
        for (cn, q), m in need.items():
            qt = byname[cn].queries[q]["text"]
            for h, t in m.items():
                f.write(json.dumps({"query": qt, "text": t}) + "\n")
                keys.append([cn, q, h])
    (a.out / "keys.json").write_text(json.dumps(keys))
    print(f"dumped {len(keys)} pairs over {len(need)} queries")


def import_(a):
    cs, need = setup(a)
    keys = json.loads((a.dir / "keys.json").read_text())
    logits = [json.loads(l)["logit"] for l in (a.dir / "logits.jsonl").read_text().splitlines()]
    if len(logits) != len(keys):
        sys.exit(f"STOP: {len(logits)} logits for {len(keys)} pairs")
    py_arm, rust_arm = arms(a)
    files = B.file_shas(a.work, py_arm)
    py = B.open_cache(a.cache_dir, cs, a.work, py_arm, files)
    rs = B.open_cache(a.cache_dir, cs, a.work, rust_arm, files)
    for (cn, q, h), v in zip(keys, logits):
        if not np.isfinite(v):
            sys.exit(f"STOP: non-finite logit for {cn} {q}")
        rs.put(cn, q, [h], [v])
    d, per_q = [], {}
    for (cn, q, h), v in zip(keys, logits):
        p = py.d[cn].get(q, {}).get(h)
        if p is None:
            continue
        d.append(abs(v - p))
        per_q.setdefault((cn, q), []).append((v, p))
    agree = []
    for rows in per_q.values():
        r, p = np.array([x[0] for x in rows]), np.array([x[1] for x in rows])
        n = min(10, len(rows))
        agree.append(set(np.argsort(-r, kind="stable")[:n]) == set(np.argsort(-p, kind="stable")[:n]))
    if len(d):
        d = np.array(d)
        stats = {"pairs": len(d), "queries": len(per_q), "mean_abs_d": float(d.mean()), "max_abs_d": float(d.max()),
                 "p99_abs_d": float(np.quantile(d, 0.99)), "pairs_differing": int((d > 0).sum()),
                 "pairs_differing_gt_1e-3": int((d > 1e-3).sum()),
                 "top10_set_agreement": float(np.mean(agree)), "top10_set_differs_queries": int(len(agree) - sum(agree))}
        (a.dir / "agreement.json").write_text(json.dumps(stats, indent=1))
        print(json.dumps(stats))
        if stats["pairs_differing"] == 0:
            sys.exit("STOP: control failed, the Rust variant equals the Python quint8 on every pair")
    else:
        print("no pair has a cached Python logit: agreement stats skipped")
    for c in cs:
        rs.save(c)
    print("cache written", [str(rs.file(c)) for c in cs][:1])


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="mode", required=True)
    d = sub.add_parser("dump")
    d.add_argument("--work", type=Path, required=True)
    d.add_argument("--out", type=Path, required=True)
    d.add_argument("--ce", choices=sorted(R.SHIPPED_CE), default=R.DEFAULT_CE)
    d.add_argument("--eval-dir", type=Path, default=HERE / "v2", help="eval dir of the windows' queries")
    d.add_argument("--header-rule", choices=T.HEADER_RULES, default="python",
                    help="header rule of the GDScript ship texts (gm462_ce_text.header_rule; python = the "
                         "product's, shipped = as shipped before 4.45)")
    d.add_argument("--st-runs", default=None, help="embedding run whose K=30 windows are scored (default: the jina run)")
    i = sub.add_parser("import")
    i.add_argument("--work", type=Path, required=True)
    i.add_argument("--dir", type=Path, required=True)
    i.add_argument("--cache-dir", type=Path, required=True)
    i.add_argument("--ce", choices=sorted(R.SHIPPED_CE), default=R.DEFAULT_CE)
    i.add_argument("--eval-dir", type=Path, default=HERE / "v2", help="eval dir of the windows' queries")
    i.add_argument("--header-rule", choices=T.HEADER_RULES, default="python",
                    help="header rule of the GDScript ship texts (gm462_ce_text.header_rule; python = the "
                         "product's, shipped = as shipped before 4.45)")
    i.add_argument("--st-runs", default=None, help="the --st-runs the dump was made with")
    a = ap.parse_args()
    {"dump": dump, "import": import_}[a.mode](a)


if __name__ == "__main__":
    main()
