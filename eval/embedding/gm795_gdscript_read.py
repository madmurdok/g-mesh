#!/usr/bin/env python3
"""GM-795: does the QAT reranker hold up on GDScript against today's L6?
(design: docs/design/GM-795-gdscript-rerank-read.md, sections 4-7 and 9.1)

Setup per reranker = gm701_floor_or_blend.setup on the GDScript eval dir: the K=30 windows of the
structured jina run, ship texts (E+P+B48), Rust-scored logits from that reranker's cache, exact-name
skip rule. The blend weight is each reranker's shipped jina beta and the floor the shipped one, both
parsed from the Rust sources. Every authored query is a test query (held_out = True): this read fits
nothing.

Arms (all on the shown order: reranked window, then the embedding tail):
  OFF        embedding order
  L6, QAT    blend order at the shipped beta, GDScript pair texts built with the header rule as
             shipped before 4.45 (--header-rule shipped: brace rule, no script-class rule)
  L6-fixed, QAT-fixed
             the same with the header rule the product ships from 4.45 (--header-rule python: the
             Python header rule plus the script-class header of a GDScript Type)

Decision (section 5, on the L6/QAT pair of the --decide-on header rule, default python, the rule the
product ships with the header fix; the other rule's pair is context; deltas QAT minus L6, paired bootstrap stratified by
corpus, seed 795, 10,000 resamples):
  R1 MRR delta lower 95% bound >= -5 pts; R2 r@10 delta point >= -3 pts; R3 CW positives point <= +3 pts.
  C1 the warning of every query identical in every arm (else harness defect: STOP, no verdict).
  C2 queries whose shown top row differs between L6 and QAT > 0 (else the A/B measured nothing).
  GDSCRIPT EXCEPTION when the MRR delta's upper bound is below 0; else NO EXCEPTION when R1-R3 pass;
  else GDSCRIPT EXCEPTION when the MRR point is below 0; else INCONCLUSIVE.

  python3 gm795_gdscript_read.py --work W --eval-dir P --l6-cache C1 --qat-cache C2 --out DIR
      [--header-rule shipped] [--header-rule python] [--decide-on python|shipped] [--resamples 10000]
  python3 gm795_gdscript_read.py --v2-control --work <v2 work> --out DIR [--l6-cache C1] [--qat-cache C2]

--header-rule (repeatable, default python) picks the pair-text rules whose arms are built; the verdict
needs the --decide-on rule among them, and each needs its Rust-scored pairs in the caches
(gm700_rust_pairs.py dump/import with the same --header-rule). Outputs: DIR/per_query.jsonl
(gm461_learned_verdict.per_query_rows format plus rank, rr, hit10, top, body_cut), DIR/verdict.json,
DIR/verdict.md. Exit 2 on a STOP or a failed control.

--v2-control runs the same setup on the v2 eval with L6 at beta 40 and QAT at 5 and must reproduce
GM-741's held-out NL r@10 / MRR to two decimals (exit 1 otherwise), then prints the sd of the
per-query RR difference at the shipped betas. It writes DIR/v1.json and the F4 stack rows of each
reranker at the GM-741 betas (DIR/v1_stack_<ce>.jsonl, gm452_paired_bootstrap.py --stack input).
"""
import argparse
import json
import re
import sqlite3
import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gm699_separability as S  # noqa: E402
import gm701_floor_or_blend as G  # noqa: E402
import gm461_learned_verdict as L  # noqa: E402
import gm452_paired_bootstrap as PB  # noqa: E402
import gm462_ce_enriched as E  # noqa: E402
import shipped_floor_rates as SFR  # noqa: E402

B, R = S.B, S.R
T = B.T
REPO = HERE.parents[1]
SEED, RESAMPLES = 795, 10000
CES = ("l6", "qat")
ARM = {("l6", "shipped"): "L6", ("qat", "shipped"): "QAT", ("l6", "python"): "L6-fixed", ("qat", "python"): "QAT-fixed"}
R1_MRR_LO, R2_R10, R3_CW = -0.05, -0.03, 0.03
EPS = 1e-12
# GM-741 held-out F4 (docs/results/gm-741-qat-reranker.md, section 3): beta, NL r@10, NL MRR (points).
V1_TARGET = {"l6": (40.0, 67.50, 46.33), "qat": (5.0, 71.99, 52.79)}
V1_CACHE = {"l6": "rerank_cache_gm700_rust", "qat": "rerank_cache_gm741_qat"}
QUALITY = ("mrr", "r10", "cw_pos")
VERDICT = ("misled", "cw_pos", "cw_abs")


# ---- constants read from the Rust sources ---------------------------------------------------
def shipped_betas(repo=REPO):
    """{'l6': beta, 'qat': beta} over jina cosines: `L6`/`QAT` `betas: Betas { jina: .. }` of rerank.rs."""
    src = (repo / "core-embed/src/rerank.rs").read_text()
    out = {}
    for ce, const in (("l6", "L6"), ("qat", "QAT")):
        m = re.search(rf"pub const {const}: VariantSpec = VariantSpec \{{[^}}]*?betas: Betas \{{ jina: ([0-9.]+)", src)
        if not m:
            sys.exit(f"STOP: no jina beta for {const} in core-embed/src/rerank.rs")
        out[ce] = float(m.group(1))
    return out


def default_floor(repo=REPO):
    """`DEFAULT_FLOOR` of core-mcp/src/similarity.rs: the floor of every language without its own."""
    m = re.search(r"const DEFAULT_FLOOR: f64 = ([0-9.]+);", (repo / "core-mcp/src/similarity.rs").read_text())
    if not m:
        sys.exit("STOP: no DEFAULT_FLOOR in core-mcp/src/similarity.rs")
    return float(m.group(1))


def guard_learned_verdict(repo=REPO, language="gdscript"):
    """STOP when the learned verdict has a threshold for `language`: the page warning would then depend
    on the reranker and C1's premise (one warning for every arm) would not hold."""
    src = (repo / "core-mcp/src/nl_verdict_model.rs").read_text()
    i = src.index("pub const THRESHOLD_BY_LANGUAGE")
    block = src[i:src.index("];", i)]
    if f'"{language}"' in block:
        sys.exit(f"STOP: nl_verdict_model.rs THRESHOLD_BY_LANGUAGE names {language}; the warning differs by arm")


def floors_for(cs, repo=REPO):
    """Shipped jina floors of the four languages, DEFAULT_FLOOR for every other language in the corpora."""
    out = dict(SFR.structured_floors())
    dflt = default_floor(repo)
    for c in cs:
        for lang in set(c.node_lang.values()):
            if lang:
                out.setdefault(lang, dflt)
    return out


# ---- arms -----------------------------------------------------------------------------------
def mark_test(cs):
    for c in cs:
        for q in c.queries.values():
            q["held_out"] = True


def top_ids(cs, sc, flags, beta):
    """(corpus, id) -> node id of the shown top row (f4_skip's order), None for an empty window."""
    out = {}
    for c in cs:
        for q in c.qids:
            lst = c.lists[B.ST][q]
            n = min(S.K, len(lst))
            if flags[(c.name, q)]:
                s_ = -np.arange(n, dtype=np.float64)
            else:
                s_ = np.array([sc(c, q, nid) for nid, _ in lst[:n]]) + beta * np.array([x for _, x in lst[:n]])
            hits, _ = R.reranked(c, q, S.K, s_, B.ST)
            out[(c.name, q)] = hits[0][0] if hits else None
    return out


def body_cut(cs, work, ce, corpora_dir):
    """(corpus, id) -> True when an expected symbol's CE body field (B48) differs between the header rule
    as shipped before 4.45 and the product's (python)."""
    tok = T.token_counter(B.counter_tokenizer(work, R.SHIPPED_CE[ce]["py"]))
    budget = E.ARMS["ship"][1]
    out = {}
    for c in cs:
        want = set().union(*c.expected.values()) if c.expected else set()
        con = sqlite3.connect(f"file:{c.db}?mode=ro", uri=True)
        rows = {}
        for r in con.execute(f"SELECT {', '.join(E.NODE_COLS)} FROM nodes"):
            d = dict(zip(E.NODE_COLS, r))
            if d["id"] in want:
                rows[d["id"]] = d
        con.close()
        src, cut = {}, {}
        for nid, d in rows.items():
            fp = d["filePath"]
            if fp not in src:
                p = corpora_dir / c.name / fp
                src[fp] = p.read_text(errors="replace").split("\n") if p.exists() else None
            args = (src[fp], d["startLine"], d["endLine"], d["kind"], d["language"], tok, budget)
            with T.header_rule("shipped"):
                pre = T.body(*args)
            with T.header_rule("python"):
                cut[nid] = T.body(*args) != pre
        for q in c.qids:
            out[(c.name, q)] = any(cut.get(n, False) for n in c.expected[q])
    return out


def arm_rows(name, outs, floors, tops, cuts):
    """per_query_rows of one arm, keyed (corpus, id), with rank, rr, hit10, top and body_cut added."""
    by = {(o["corpus"], o["id"]): o for o in outs}
    rows = {}
    for r in L.per_query_rows({name: (outs, floors)}):
        k = (r["corpus"], r["id"])
        o = by[k]
        r.update(rank=o["rank"], rr=R.rr(o), hit10=float(R.hit10(o)), top=tops.get(k), body_cut=bool(cuts.get(k, False)))
        rows[k] = r
    missing = sorted(set(by) - set(rows))
    if missing:
        sys.exit(f"STOP: arm {name}: {len(missing)} queries have no row (empty results or no floor), e.g. {missing[:3]}")
    return rows


# ---- metrics and bootstrap -------------------------------------------------------------------
def vec_quality(r):
    """[num, den] x (MRR, r@10, CW positives) over positives; zeros for an absent query."""
    if not r["positive"]:
        return np.zeros(6)
    return np.array([r["rr"], 1, r["hit10"], 1, float(r["cw"]), 1])


def vec_verdict(r):
    """[num, den] x (misled, CW positives, CW absent): gm452_paired_bootstrap.vector."""
    return PB.vector(r["positive"], r["rank1"], r["below"])


def nl(rows):
    return {k: r for k, r in rows.items() if r["pop"] == "NL" and r["ho"]}


def rates(rows, vec):
    s = sum((vec(r) for r in rows.values()), np.zeros(6))
    return [float(s[2 * m] / s[2 * m + 1]) if s[2 * m + 1] else None for m in range(3)]


def arm_summary(rows):
    q, v = rates(rows, vec_quality), rates(rows, vec_verdict)
    pos = sum(r["positive"] for r in rows.values())
    return dict(n=len(rows), positives=pos, absent=len(rows) - pos, mrr=q[0], r10=q[1], cw_pos=q[2], misled=v[0],
                cw_abs=v[2])


def compare(pq, base, cand, keep=None, seed=SEED, resamples=RESAMPLES):
    """Paired bootstrap cand - base over the NL ids of both arms (optionally `keep`-filtered), strata = corpus,
    gm452_paired_bootstrap.run at `seed`. -> {metric: {point, lo, hi}} (fractions), n, per stratum counts."""
    b, c = pq[base], pq[cand]
    keys = sorted(set(b) & set(c))
    if keep is not None:
        keys = [k for k in keys if keep(b[k])]
    corpora = sorted({k[0] for k in keys})
    out = dict(base=base, cand=cand, n=len(keys), positives=sum(b[k]["positive"] for k in keys),
               strata={x: sum(k[0] == x for k in keys) for x in corpora})
    if not keys:
        return out
    for names, vec in ((QUALITY, vec_quality), (VERDICT, vec_verdict)):
        groups = []
        for x in corpora:
            ks = [k for k in keys if k[0] == x]
            groups.append((np.array([vec(b[k]) for k in ks]), np.array([vec(c[k]) for k in ks])))
        st = {}
        p, lo, hi = PB.run(groups, np.random.default_rng(seed), resamples, st)
        for i, m in enumerate(names):
            out[m if vec is vec_quality or m != "cw_pos" else "cw_pos_verdict"] = dict(
                point=float(p[i]), lo=float(lo[i]), hi=float(hi[i]), nan_resamples=st["nan_resamples"][i])
    return out


def decide(d):
    """Section 5's verdict from compare(L6, QAT)."""
    mrr, r10, cw = d["mrr"], d["r10"], d["cw_pos"]
    rules = dict(R1=mrr["lo"] >= R1_MRR_LO - EPS, R2=r10["point"] >= R2_R10 - EPS, R3=cw["point"] <= R3_CW + EPS)
    if mrr["hi"] < -EPS:
        v = "GDSCRIPT EXCEPTION"
    elif all(rules.values()):
        v = "NO EXCEPTION"
    elif mrr["point"] < -EPS:
        v = "GDSCRIPT EXCEPTION"
    else:
        v = "INCONCLUSIVE"
    return v, rules


def best_betas(cs, sc, flags):
    """In-sample: NL MRR / r@10 over all positives per beta of R.BETAS; best by r@10, then MRR, then smaller beta."""
    grid = {}
    for b in R.BETAS:
        outs = [o for o in B.f4_skip(cs, S.K, b, sc, flags) if R.scored(o)]
        grid[b] = (float(np.mean([R.hit10(o) for o in outs])), float(np.mean([R.rr(o) for o in outs])))
    best = max(grid, key=lambda b: (grid[b][0], grid[b][1], -b))
    return dict(best=best, grid={str(b): dict(r10=v[0], mrr=v[1]) for b, v in grid.items()})


# ---- the GDScript read -----------------------------------------------------------------------
def read(a):
    guard_learned_verdict()
    betas = shipped_betas()
    caches = {"l6": a.l6_cache, "qat": a.qat_cache}
    rules = list(dict.fromkeys(a.header_rule or ["python"]))
    pq, cuts, off, floors, info, beta_fit = {}, None, None, None, {}, {}
    for rule in rules:
        for ce in CES:
            cs, sc, flags, sha = G.setup(a.work, caches[ce], None, ce, eval_dir=a.eval_dir, header_rule=rule)
            mark_test(cs)
            if floors is None:
                floors = floors_for(cs)
                _, corpora_dir = B.load_setup(argparse.Namespace(work=a.work, eval_dir=a.eval_dir,
                                                                 st_runs=f"runs/{B.ST}", corpora=None))
                cuts = body_cut(cs, a.work, ce, corpora_dir)
                info["corpora"] = [c.name for c in cs]
                info["mechanical_queries"] = sum(q["mechanical"] for c in cs for q in c.queries.values())
            int8, f4 = L.arm_outs(cs, sc, flags, {}, betas[ce])
            if off is None:
                off_tops = {(c.name, q): (c.lists[B.ST][q][0][0] if c.lists[B.ST][q] else None) for c in cs for q in c.qids}
                pq["OFF"] = nl(arm_rows("OFF", int8, floors, off_tops, cuts))
                off = True
            pq[ARM[(ce, rule)]] = nl(arm_rows(ARM[(ce, rule)], f4, floors, top_ids(cs, sc, flags, betas[ce]), cuts))
            info.setdefault("model_sha256", {})[ce] = sha
            if rule == a.decide_on:
                beta_fit[ce] = best_betas(cs, sc, flags)
    res = dict(seed=SEED, resamples=a.resamples, betas=betas, floors=floors, header_rules=rules, **info,
               arms={k: arm_summary(v) for k, v in pq.items()}, in_sample_best_beta=beta_fit)
    # C1: one warning per query in every arm.
    ref = pq["OFF"]
    differ = sorted({k[1] for arm, rows in pq.items() for k, r in rows.items() if k not in ref or r["below"] != ref[k]["below"]})
    missing = sorted({arm for arm, rows in pq.items() if set(rows) != set(ref)})
    res["C1"] = dict(warning_differs=len(differ), ids=differ[:20], arms_with_other_ids=missing)
    cmp = lambda b, c, keep=None: compare(pq, b, c, keep, SEED, a.resamples)
    res["compare"] = {}
    stop = []
    if differ or missing:
        stop.append(f"C1: the warning differs on {len(differ)} queries / ids differ in {missing}")
    dec = a.decide_on
    l6, qat = ARM[("l6", dec)], ARM[("qat", dec)]
    res["decide_on"] = dec
    if dec in rules:
        main = cmp(l6, qat)
        res["compare"][f"{qat} - {l6}"] = main
        if main.get("cw_abs") and (main["cw_abs"]["point"], main["cw_abs"]["lo"], main["cw_abs"]["hi"]) != (0.0, 0.0, 0.0):
            stop.append("C1: CW absent delta is not exactly 0")
        c2 = sum(pq[l6][k]["top"] != pq[qat][k]["top"] for k in pq[l6] if k in pq[qat])
        c2_pos = sum(pq[l6][k]["top"] != pq[qat][k]["top"] for k in pq[l6] if k in pq[qat] and pq[l6][k]["positive"])
        res["C2"] = dict(top_differs=c2, top_differs_positives=c2_pos)
        if c2 == 0:
            stop.append(f"C2: no query's top row differs between {l6} and {qat}")
        res["compare"][f"{l6} - OFF"] = cmp("OFF", l6)
        res["compare"][f"{qat} - OFF"] = cmp("OFF", qat)
        for x in res.get("corpora", []):
            res["compare"][f"{qat} - {l6} {x}"] = cmp(l6, qat, lambda r, x=x: r["corpus"] == x)
        pos = [r for r in pq[l6].values() if r["positive"]]
        res["body_cut_share"] = dict(k=sum(r["body_cut"] for r in pos), n=len(pos))
        res["compare"][f"{qat} - {l6} body_cut"] = cmp(l6, qat, lambda r: r["body_cut"])
        if not stop:
            v, rr_ = decide(main)
            res["verdict"], res["rules"] = v, rr_
    else:
        stop.append(f"decision arms ({dec} header rule) not run")
    other = "shipped" if dec == "python" else "python"
    if other in rules:
        ol6, oqat = ARM[("l6", other)], ARM[("qat", other)]
        res["compare"][f"{oqat} - {ol6} (context)"] = cmp(ol6, oqat)
        if dec in rules:
            res["compare"][f"{ARM[('l6', 'python')]} - {ARM[('l6', 'shipped')]}"] = cmp(ARM[("l6", "shipped")], ARM[("l6", "python")])
            res["compare"][f"{ARM[('qat', 'python')]} - {ARM[('qat', 'shipped')]}"] = cmp(ARM[("qat", "shipped")], ARM[("qat", "python")])
    res["stop"] = stop
    a.out.mkdir(parents=True, exist_ok=True)
    with open(a.out / "per_query.jsonl", "w") as f:
        for rows in pq.values():
            for r in rows.values():
                f.write(json.dumps(r) + "\n")
    (a.out / "verdict.json").write_text(json.dumps(res, indent=1))
    md = markdown(res)
    (a.out / "verdict.md").write_text(md)
    print(md)
    if stop:
        print("STOP: " + "; ".join(stop), file=sys.stderr)
        sys.exit(2)


def pts3(d):
    return f"{100 * d['point']:+.1f} [{100 * d['lo']:+.1f}, {100 * d['hi']:+.1f}]"


def markdown(res):
    L_ = ["# GM-795 GDScript rerank read", "",
          f"betas {res['betas']}, header rules {res['header_rules']}, decision on {res.get('decide_on')}, seed {res['seed']}, resamples {res['resamples']}", "",
          "| arm | n | positives | absent | r@10 | MRR | CW pos | CW absent | misled |", "|---|---|---|---|---|---|---|---|---|"]
    f = lambda x: "-" if x is None else f"{100 * x:.2f}"
    for arm, s in res["arms"].items():
        L_.append(f"| {arm} | {s['n']} | {s['positives']} | {s['absent']} | {f(s['r10'])} | {f(s['mrr'])} | "
                  f"{f(s['cw_pos'])} | {f(s['cw_abs'])} | {f(s['misled'])} |")
    L_ += ["", "| comparison | n (pos) | d MRR | d r@10 | d CW pos | d CW absent | d misled |", "|---|---|---|---|---|---|---|"]
    for name, d in res["compare"].items():
        if "mrr" not in d:
            L_.append(f"| {name} | 0 | - | - | - | - | - |")
            continue
        L_.append(f"| {name} | {d['n']} ({d['positives']}) | {pts3(d['mrr'])} | {pts3(d['r10'])} | {pts3(d['cw_pos'])} | "
                  f"{pts3(d['cw_abs'])} | {pts3(d['misled'])} |")
    L_ += ["", f"C1: {res['C1']}", f"C2: {res.get('C2')}", f"body cut share (positives): {res.get('body_cut_share')}",
           f"in-sample best beta: { {ce: v['best'] for ce, v in res['in_sample_best_beta'].items()} }", ""]
    if res.get("verdict"):
        L_.append(f"**Verdict: {res['verdict']}** (rules {res['rules']})")
    else:
        L_.append(f"No verdict. Stop: {res['stop']}")
    return "\n".join(L_) + "\n"


# ---- V1: the v2 control ----------------------------------------------------------------------
def v2_control(a):
    work, eval_dir = a.work, HERE / "v2"
    shipped = shipped_betas()
    floors = SFR.structured_floors()
    caches = {"l6": a.l6_cache or work / V1_CACHE["l6"], "qat": a.qat_cache or work / V1_CACHE["qat"]}
    a.out.mkdir(parents=True, exist_ok=True)
    res, ok, rr_ho, rr_nl = {"shipped_betas": shipped, "caches": {k: str(v) for k, v in caches.items()}}, True, {}, {}
    for ce, (beta, t10, tmrr) in V1_TARGET.items():
        cs, sc, flags, sha = G.setup(work, caches[ce], None, ce, eval_dir=eval_dir)
        rows, _ = L.features(cs, sc, flags, floors, beta)
        pop_of = {r["key"]: r["pop"] for r in rows}
        _, f4 = L.arm_outs(cs, sc, flags, pop_of, beta)
        q = L.quality(f4)["nl"]
        got = (round(100 * q["r10"][0], 2), round(100 * q["mrr"][0], 2))
        match = got == (t10, tmrr)
        ok &= match
        res[ce] = dict(beta=beta, sha256=sha, nl_r10=100 * q["r10"][0], nl_mrr=100 * q["mrr"][0], target=[t10, tmrr],
                       match=match)
        print(f"V1 {ce} beta {beta:g}: held-out NL r@10 {got[0]:.2f} / MRR {got[1]:.2f}, target {t10:.2f} / {tmrr:.2f}: "
              f"{'match' if match else 'MISMATCH'}", flush=True)
        with open(a.out / f"v1_stack_{ce}.jsonl", "w") as f:
            for r in L.per_query_rows({"F4": (f4, floors)}):
                f.write(json.dumps(r) + "\n")
        _, f4s = L.arm_outs(cs, sc, flags, pop_of, shipped[ce])
        rr_ho[ce] = {(o["corpus"], o["id"]): R.rr(o) for o in f4s if R.ho(o)}
        rr_nl[ce] = {(o["corpus"], o["id"]): R.rr(o) for o in f4s if R.scored(o)}
    for label, d in (("held_out_nl_positives", rr_ho), ("all_nl_positives", rr_nl)):
        keys = sorted(set(d["l6"]) & set(d["qat"]))
        diff = np.array([d["qat"][k] - d["l6"][k] for k in keys])
        res[f"rr_diff_{label}"] = dict(n=len(keys), sd=float(diff.std(ddof=1)), mean=float(diff.mean()),
                                       betas=[shipped["l6"], shipped["qat"]])
        print(f"V1 RR difference QAT@{shipped['qat']:g} - L6@{shipped['l6']:g}, {label}: n {len(keys)}, "
              f"sd {diff.std(ddof=1):.4f}, mean {diff.mean():+.4f}", flush=True)
    res["reproduced"] = ok
    (a.out / "v1.json").write_text(json.dumps(res, indent=1))
    if not ok:
        print("V1: GM-741's numbers not reproduced", file=sys.stderr)
        sys.exit(1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", type=Path, required=True)
    ap.add_argument("--eval-dir", type=Path, help="eval dir of the GDScript corpora (the private one for the run)")
    ap.add_argument("--l6-cache", type=Path, help="Rust-scored cache of L6 (v2 control default: work/rerank_cache_gm700_rust)")
    ap.add_argument("--qat-cache", type=Path, help="Rust-scored cache of QAT (v2 control default: work/rerank_cache_gm741_qat)")
    ap.add_argument("--header-rule", action="append", choices=T.HEADER_RULES,
                    help="pair-text rule whose arms are built (repeatable; default python, the product's rule; "
                         "shipped = the GDScript rule as shipped before 4.45)")
    ap.add_argument("--decide-on", choices=T.HEADER_RULES, default="python",
                    help="header rule whose L6/QAT arms the section 5 rule is evaluated on (design 9.1 item 5: python, "
                         "the rule the product ships from 4.45); the other rule's arms are context")
    ap.add_argument("--resamples", type=int, default=RESAMPLES)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--v2-control", action="store_true", help="V1: reproduce GM-741 on the v2 eval, print the RR-difference sd")
    a = ap.parse_args()
    if a.v2_control:
        v2_control(a)
        return
    if not (a.eval_dir and a.l6_cache and a.qat_cache):
        ap.error("--eval-dir, --l6-cache and --qat-cache are required (or --v2-control)")
    read(a)


if __name__ == "__main__":
    main()
