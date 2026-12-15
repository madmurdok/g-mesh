#!/usr/bin/env python3
"""GM-761: FIT-only diagnosis of the CRE stack's D6 failure (design: docs/design/GM-761-cre-d6-diagnosis.md).

Every arm is stack F4 (blend order, verdict = cosine top's cosine vs the floor of the cosine top's language),
K = 30, on the FIT half only: rows of the held-out side (sha256(id)[0] odd) are dropped by the loader before any
metric, and `fit_only` raises on any that reaches one. The setup and the per-query flags come from the GM-759
code, imported (gm701 `setup`, gm461 `features`/`arm_outs`/`per_query_rows`/`tune_beta_on_fit`, gm697
`load`/`name_fit`/`matched_floors`, gm452 `vector`/`paired`-order/`run`); none of their CLIs runs.

Arms: J40 jina l6 beta 40 shipped floors (the base of every delta); J20 jina beta 20; F CRE-ft l6 beta 40 CRE
floors; Fq CRE-ft qat beta 10 CRE floors; B base CRE l6, FIT-tuned beta, its own name_fit FIT floors; Fm CRE-ft
l6 beta 40, jina-matched cosine-pool floors.

Per arm, population (NL, NAME) and query language: ranking (top-1 of the shown row, r@10, MRR, embedding-only
top-1, window recall@30), separability (AUC_pos, AUC_abs of the cosine top's cosine), gate rates (misled,
CW pos, CW absent), the exact ranking/verdict split of the CW-pos delta, the per-language floor sweep and its
feasible set, the "stack-matched misled" refit with a 5-fold out-of-fold estimate, and paired stratified
bootstrap intervals (gm452's draw order, seed 761). Controls D1-D7 (design section 6) stop the run (exit 2).

Round 2 (design docs/design/GM-761-round2.md sections 7-8): with --cand-run the arms N (candidate int8, CE l6) and Nq
(qat CE) join, each with a FIT-tuned beta and floors = rule 3.5 refit on all of FIT starting from name_fit(candidate);
with --shuf-run the arm S (shuffled control, l6) joins for G4. `round_gates` reads G0-G4 off the finished result.

Round 3 (design docs/design/GM-761-round3.md section 4): --misled-margin m (points) makes the refit of every arm in
REFIT_ARMS aim at J40's name misled minus m (rule 3.5m; D5 stays at m = 0), and --cm-json adds the gates G0/C-M and
G0/S-lam read from soup.py cm's cm.json (a missing file fails both).

  python3 gm761_d6_diag.py --work <v2 work> --out-dir <dir> [--arms J40,F,...] [--resamples 10000]
      [--base-cre-cache-dir <work>/rerank_cache_gm761]
      [--cand-run runs/<run> --cand-l6-cache-dir <dir> --cand-qat-cache-dir <dir>] [--shuf-run runs/<run> --shuf-l6-cache-dir <dir>]
      [--misled-margin <points>] [--cm-json <cm.json>]
Writes <out-dir>/diag.json, diag.md and floors_refit.json (arm F refit on all of FIT, flat {lang: floor}); with N / Nq
also floors_refit_N.json, floors_refit_Nq.json, beta_N.json, beta_Nq.json, round_gate.json. Exit 0 pass, 3 go-only
failure, 1 other gate failure, 2 stopped by a control.
"""
import argparse
import json
import os
import re
import sys
import time
import warnings
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gm452_paired_bootstrap as PB  # noqa: E402
import gm461_learned_verdict as LV  # noqa: E402
import gm697_floor_refit as FR  # noqa: E402
import gm699_separability as S  # noqa: E402
import gm701_floor_or_blend as G  # noqa: E402
import shipped_floor_rates as SFR  # noqa: E402

B, R = S.B, S.R
LANGS = tuple(R.LANGS)
POPS = ("NL", "NAME")
CELLS = LANGS + ("pooled",)
SEED, RESAMPLES, FOLDS = 761, 10000, 5
SWEEP = [round(0.20 + 0.01 * i, 2) for i in range(61)]
REFIT_GRID = [round(0.01 * i, 2) for i in range(101)]
R2_BOUND, R5_BOUND, POOLED_BOUND, RANK_TERM_BOUND = 0.03, 0.01, 0.02, 0.015
EPS = 1e-12
D3_TOL = 1e-12
REPO = HERE.parents[1]

RUNS = {"jina": "runs/jina-v2-base-code-int8-structured", "cre": "runs/gm737-cre-full-int8sq-structured",
        "base": "runs/coderankembed-int8sq-structured", "cand": None, "shuf": None}
ARMS = {
    "J40": dict(run="jina", ce="l6", beta=S.BETA, floors="shipped"),
    "J20": dict(run="jina", ce="l6", beta=R.SHIPPED_CE["l6"]["betas"]["jina"], floors="shipped"),
    "F": dict(run="cre", ce="l6", beta=R.SHIPPED_CE["l6"]["betas"]["cre"], floors="cre"),
    "Fq": dict(run="cre", ce="qat", beta=R.SHIPPED_CE["qat"]["betas"]["cre"], floors="cre"),
    "B": dict(run="base", ce="l6", beta="fit", floors="name_fit"),
    "Fm": dict(run="cre", ce="l6", beta=R.SHIPPED_CE["l6"]["betas"]["cre"], floors="matched"),
    "N": dict(run="cand", ce="l6", beta="fit", floors="name_fit"),
    "Nq": dict(run="cand", ce="qat", beta="fit", floors="name_fit"),
    "S": dict(run="shuf", ce="l6", beta="fit", floors="name_fit"),
}
BASE_ARMS = ("J40", "J20", "F", "Fq", "B", "Fm")
ROUND_ARMS = ("N", "Nq")
REFIT_ARMS = ("F", "Fq", "B") + ROUND_ARMS
G2_POOLED_LO, G2_LANG_POINT, G3_SHARE = -0.01, -0.02, 0.5
G3_LANGS = ("go", "rust")
RATIO = ("top1", "r10", "mrr", "emb1", "win30", "misled", "cw_pos", "cw_abs")
METRICS = RATIO + ("auc_pos", "auc_abs")


class HeldOutLeak(Exception):
    """A held-out (TEST) row reached a metric."""


class ControlFailed(Exception):
    pass


def fit_only(recs):
    """D1: every metric input passes here; a held-out row raises."""
    bad = [r["id"] for r in recs if r["ho"]]
    if bad:
        raise HeldOutLeak(f"{len(bad)} held-out rows reached a metric")
    return recs


def cre_floors(path=REPO / "core/src/embedding/variant.rs"):
    """CRE_FLOORS as checked out in variant.rs, parsed: ({lang: floor}, default)."""
    src = Path(path).read_text()
    body = src[src.index("const CRE_FLOORS: Floors ="):]
    body = body[body.index("{") + 1:body.index("}")]
    got = {m[0]: float(m[1]) for m in re.findall(r"\b(go|python|rust|typescript|default): ([0-9.]+)", body)}
    return {l: got[l] for l in LANGS}, got["default"]


# ---- loading ----------------------------------------------------------------------------------
def shown_tops(cs, sc, flags, beta):
    """(corpus, id) -> qualified name of the shown (blend top-1) row, ordered as gm463.f4_skip orders it."""
    res = {}
    for c in cs:
        for q in c.qids:
            lst = c.lists[B.ST][q]
            n = min(S.K, len(lst))
            if n == 0:
                continue
            if flags[(c.name, q)]:
                t = 0
            else:
                s_ = np.array([sc(c, q, nid) for nid, _ in lst[:n]]) + beta * np.array([x for _, x in lst[:n]])
                t = int(np.lexsort((np.arange(n), -s_))[0])
            nid = lst[t][0]
            res[(c.name, q)] = c.rows[nid].get("qualifiedName") or str(nid)
    return res


class Arm:
    """FIT-only per-query table of one arm, rows sorted by query id."""

    def __init__(self, name, recs, floors, beta, meta):
        fit_only(recs)
        recs = sorted(recs, key=lambda r: r["id"])
        self.name, self.floors, self.beta, self.meta = name, dict(floors), beta, meta
        self.ids = [r["id"] for r in recs]
        if len(set(self.ids)) != len(self.ids):
            raise ControlFailed(f"{name}: duplicate query ids across corpora")
        self.at = {q: i for i, q in enumerate(self.ids)}
        col = lambda k, dt: np.array([r[k] for r in recs], dtype=dt)
        self.pop, self.lang, self.clang = col("pop", object), col("lang", object), col("clang", object)
        self.pos, self.rank1, self.hit10 = col("pos", bool), col("rank1", bool), col("hit10", bool)
        self.rr, self.cos1 = col("rr", float), col("cos1", float)
        self.emb1, self.win30 = col("emb1", bool), col("win30", bool)
        self.top = [r["top"] for r in recs]
        self.fixed_below = None

    def below(self, floors=None):
        if floors is None and self.fixed_below is not None:
            return self.fixed_below
        fl = floors or self.floors
        return self.cos1 < np.array([fl[l] for l in self.clang])

    def view(self, name, floors=None, fixed_below=None):
        a = object.__new__(Arm)
        a.__dict__.update(self.__dict__)
        a.name = name
        if floors is not None:
            a.floors = dict(floors)
        a.fixed_below = fixed_below
        return a


def load_arm(name, cs, sc, flags, beta, floors, meta):
    """Arm table plus the D2 comparison against gm461.per_query_rows on the FIT rows."""
    rows, disagree = LV.features(cs, sc, flags, floors, beta)
    pop_of = {r["key"]: r["pop"] for r in rows}
    _, f4 = LV.arm_outs(cs, sc, flags, pop_of, beta)
    f4 = [o for o in f4 if not G.name_held_out(o["id"])]  # TEST rows leave here, before any metric
    feat = {r["key"]: r for r in rows if not r["ho"]}
    tops = shown_tops(cs, sc, flags, beta)
    by_key = {(c.name, q): c for c in cs for q in c.qids}
    recs, dropped = [], {"empty_window": 0, "no_floor_language": 0}
    for o in f4:
        k = (o["corpus"], o["id"])
        r = feat.get(k)
        if r is None:
            dropped["empty_window"] += 1
            continue
        if o["top"] is None or floors.get(o["top_language"]) is None:
            dropped["no_floor_language"] += 1
            continue
        c = by_key[k]
        exp = c.expected[o["id"]]
        recs.append(dict(id=o["id"], corpus=o["corpus"], pop=r["pop"], lang=o["language"], ho=r["ho"],
                         pos=bool(o["positive"]), rank1=o["rank"] == 1,
                         hit10=o["rank"] is not None and o["rank"] <= 10, rr=R.rr(o),
                         cos1=float(o["top"]), clang=o["top_language"], emb1=bool(r["cos_right"]),
                         win30=any(nid in exp for nid, _ in c.lists[B.ST][o["id"]][:S.K]), top=tops[k]))
    fit_disagree = sum(1 for q in disagree if not G.name_held_out(q))
    arm = Arm(name, recs, floors, beta, dict(meta, dropped=dropped, prose_vs_mechanical_disagree_fit=fit_disagree))
    pq = LV.per_query_rows({"F4": (f4, floors)})
    fit_only(pq)
    below = arm.below()
    diff = []
    for x in pq:
        i = arm.at.get(x["id"])
        if i is None:
            diff.append((x["id"], "missing"))
            continue
        mine = dict(pop=arm.pop[i], language=arm.lang[i], positive=bool(arm.pos[i]), rank1=bool(arm.rank1[i]),
                    below=bool(below[i]))
        mine["misled"] = mine["positive"] and mine["rank1"] and mine["below"]
        mine["cw"] = (not mine["below"]) and not (mine["positive"] and mine["rank1"])
        bad = [k for k, v in mine.items() if x[k] != v]
        if bad:
            diff.append((x["id"], bad))
    extra = len(arm.ids) - len(pq)
    d2 = dict(rows=len(pq), differ=len(diff), extra_rows=extra, first=diff[:5], ok=not diff and extra == 0)
    return arm, d2


def setup(work, run, ce, cache_dir):
    t0 = time.monotonic()
    cs, sc, flags, sha = G.setup(work, cache_dir, RUNS[run], ce)
    return cs, sc, flags, dict(run=RUNS[run], ce=ce, cache_dir=str(cache_dir), ce_sha=sha,
                               setup_s=round(time.monotonic() - t0, 1))


def gm697_fit_outs(work, run):
    """gm697.load outcomes (cosine order) of `run`, FIT side only."""
    outs = FR.load(work / RUNS[run], HERE / "v2")
    return [o for o in outs if not G.name_held_out(o["id"])]


# ---- metrics ----------------------------------------------------------------------------------
def ratio(W, num, den, empty=np.nan):
    n, d = W @ num.astype(float), W @ den.astype(float)
    with np.errstate(invalid="ignore", divide="ignore"):
        return np.where(d > 0, n / np.where(d > 0, d, 1.0), empty)


def wauc(W, score, right, wrong):
    """AUROC of `score`, right vs wrong rows (ties 0.5), each row weighted by W's column; one value per W row."""
    sp, sn = score[right], score[wrong]
    if not len(sp) or not len(sn):
        return np.full(W.shape[0], np.nan)
    K = (sp[:, None] > sn[None, :]) + 0.5 * (sp[:, None] == sn[None, :])
    wp, wn = W[:, right], W[:, wrong]
    num = ((wp @ K) * wn).sum(1)
    den = wp.sum(1) * wn.sum(1)
    with np.errstate(invalid="ignore", divide="ignore"):
        return np.where(den > 0, num / np.where(den > 0, den, 1.0), np.nan)


def cell_stats(arm, idx, below, W):
    """Metric arrays (one value per W row) over rows `idx` of `arm` with verdict `below`."""
    pos, r1, bl = arm.pos[idx], arm.rank1[idx], below[idx]
    nr1 = pos & ~r1
    s = dict(
        top1=ratio(W, pos & r1, pos), r10=ratio(W, pos & arm.hit10[idx], pos), mrr=ratio(W, pos * arm.rr[idx], pos),
        emb1=ratio(W, pos & arm.emb1[idx], pos), win30=ratio(W, pos & arm.win30[idx], pos),
        misled=ratio(W, pos & r1 & bl, pos & r1), cw_pos=ratio(W, nr1 & ~bl, pos), cw_abs=ratio(W, ~pos & ~bl, ~pos),
        s=ratio(W, nr1 & ~bl, nr1, empty=0.0),
        auc_pos=wauc(W, arm.cos1[idx], pos & r1, nr1), auc_abs=wauc(W, arm.cos1[idx], pos & r1, ~pos))
    return s


def cell_rows(base, cand, pop, cell):
    """gm452 order: per language (LANGS order) the paired ids sorted; returns (base idx, cand idx, group sizes)."""
    bi, ci, sizes = [], [], []
    for l in (LANGS if cell == "pooled" else (cell,)):
        sel = [q for q in base.ids if q in cand.at and base.pop[base.at[q]] == pop and base.lang[base.at[q]] == l]
        if sel:
            bi += [base.at[q] for q in sel]
            ci += [cand.at[q] for q in sel]
            sizes.append(len(sel))
    return np.array(bi, dtype=int), np.array(ci, dtype=int), sizes


def draw_weights(sizes, rng, resamples):
    """Resample counts (resamples x n), drawn exactly as gm452.run draws: per resample, per group in order."""
    n = sum(sizes)
    off = np.cumsum([0] + sizes[:-1])
    idx = np.empty((resamples, n), dtype=np.int64)
    for r in range(resamples):
        for g, o in zip(sizes, off):
            idx[r, o:o + g] = o + rng.integers(0, g, g)
    flat = (np.arange(resamples)[:, None] * n + idx).ravel()
    return np.bincount(flat, minlength=resamples * n).reshape(resamples, n).astype(float)


def ci(point, draws):
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", RuntimeWarning)
        lo, hi = (np.nanpercentile(draws, [2.5, 97.5]) if draws is not None and draws.size else (np.nan, np.nan))
    return dict(point=float(point), lo=float(lo), hi=float(hi))


def split_terms(sb, sc):
    """Ranking and verdict terms of the CW-pos delta (design 3.3); they sum to it exactly."""
    a_b, a_c, s_b, s_c = sb["top1"], sc["top1"], sb["s"], sc["s"]
    return -(a_c - a_b) * (s_b + s_c) / 2, (s_c - s_b) * ((1 - a_b) + (1 - a_c)) / 2


def pair_cell(base, cand, pop, cell, resamples, seed, gm452_check):
    bi, ci_, sizes = cell_rows(base, cand, pop, cell)
    if not len(bi):
        return None
    bb, cb = base.below(), cand.below()
    one = np.ones((1, len(bi)))
    pb, pc = cell_stats(base, bi, bb, one), cell_stats(cand, ci_, cb, one)
    W = draw_weights(sizes, np.random.default_rng(seed), resamples) if resamples else None
    db = dc = None
    if W is not None:
        db, dc = cell_stats(base, bi, bb, W), cell_stats(cand, ci_, cb, W)
    out = {"n": int(len(bi)), "base": {m: float(pb[m][0]) for m in METRICS}, "cand": {m: float(pc[m][0]) for m in METRICS},
           "delta": {}}
    for m in METRICS:
        out["delta"][m] = ci(pc[m][0] - pb[m][0], None if W is None else dc[m] - db[m])
    rt, vt = split_terms(pb, pc)
    out["delta"]["rank_term"] = ci(rt[0], None if W is None else split_terms(db, dc)[0])
    out["delta"]["verdict_term"] = ci(vt[0], None if W is None else split_terms(db, dc)[1])
    # D3: the two terms sum to the CW-pos delta, at the point and in every resample
    d3 = [abs(rt[0] + vt[0] - (pc["cw_pos"][0] - pb["cw_pos"][0]))]
    if W is not None:
        rtw, vtw = split_terms(db, dc)
        d3.append(float(np.nanmax(np.abs(rtw + vtw - (dc["cw_pos"] - db["cw_pos"])), initial=0.0)))
    out["d3_max_abs_diff"] = float(np.nanmax(d3))
    if W is not None and gm452_check is not None:
        groups, o = [], 0
        for g in sizes:
            sl = slice(o, o + g)
            mats = [np.array([PB.vector(a.pos[i], a.rank1[i], bl[i]) for i in ix[sl]]) for a, ix, bl in
                    ((base, bi, bb), (cand, ci_, cb))]
            groups.append(tuple(mats))
            o += g
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", RuntimeWarning)
            p, lo, hi = PB.run(groups, np.random.default_rng(seed), resamples)
        worst = 0.0
        for k, m in enumerate(PB.METRICS):
            d = out["delta"][m]
            for got, want in ((d["point"], p[k]), (d["lo"], lo[k]), (d["hi"], hi[k])):
                if not (np.isnan(got) and np.isnan(want)):
                    worst = max(worst, abs(got - want))
        gm452_check.append(worst)
    return out


def pair(base, cand, resamples, seed, gm452_check=None):
    return {f"{pop}/{cell}": r for pop in POPS for cell in CELLS
            if (r := pair_cell(base, cand, pop, cell, resamples, seed, gm452_check)) is not None}


def levels(arm):
    """Each arm's own point metrics per population and cell."""
    res, below = {}, arm.below()
    for pop in POPS:
        for cell in CELLS:
            idx = np.array([i for i in range(len(arm.ids)) if arm.pop[i] == pop and (cell == "pooled" or arm.lang[i] == cell)],
                           dtype=int)
            if len(idx):
                st = cell_stats(arm, idx, below, np.ones((1, len(idx))))
                res[f"{pop}/{cell}"] = dict(n=int(len(idx)), **{m: float(st[m][0]) for m in METRICS})
    return res


# ---- gates, sweep, refit --------------------------------------------------------------------------
def gates(pr):
    """D6 cells of a candidate vs J40 (pass = within bound); per-language cells on the point, pooled on the upper."""
    g = {}
    cell = lambda k, m: pr.get(k, {}).get("delta", {}).get(m)
    for name, key, m, bound, side in [("R1", "NL/pooled", "cw_pos", POOLED_BOUND, "hi"),
                                      ("R3", "NAME/pooled", "cw_pos", POOLED_BOUND, "hi"),
                                      ("R5/pooled", "NAME/pooled", "misled", POOLED_BOUND, "hi")] + \
                                     [(f"R2/{l}", f"NL/{l}", "cw_pos", R2_BOUND, "point") for l in LANGS] + \
                                     [(f"R5/{l}", f"NAME/{l}", "misled", R5_BOUND, "point") for l in LANGS]:
        d = cell(key, m)
        if d is None:
            continue
        v = d[side]
        g[name] = dict(value=v, bound=bound, on=side, ok=bool(not np.isnan(v) and v <= bound + EPS))
    return g


class Paired:
    """Rows of `cand` paired with J40 by id, for fast point rates under other floors."""

    def __init__(self, base, cand):
        ids = [q for q in base.ids if q in cand.at]
        self.bi = np.array([base.at[q] for q in ids], dtype=int)
        self.ci = np.array([cand.at[q] for q in ids], dtype=int)
        self.base, self.cand = base, cand
        self.pop, self.lang = base.pop[self.bi], base.lang[self.bi]
        self.base_below = base.below()[self.bi]

    def rates(self, arm, ix, below, mask):
        pos, r1 = arm.pos[ix][mask], arm.rank1[ix][mask]
        bl = below[mask]
        q = lambda n, d: n.sum() / d.sum() if d.sum() else np.nan
        return dict(misled=q(pos & r1 & bl, pos & r1), cw_pos=q(pos & ~r1 & ~bl, pos))

    def deltas(self, cand_below, mask=None):
        """Point deltas cand - J40 of the D6 cells, cand verdict `cand_below` (over the paired rows)."""
        m0 = np.ones(len(self.bi), bool) if mask is None else mask
        res = {}
        for pop, met, name in (("NL", "cw_pos", "R2"), ("NAME", "misled", "R5")):
            for l in LANGS:
                mk = m0 & (self.pop == pop) & (self.lang == l)
                res[f"{name}/{l}"] = self.rates(self.cand, self.ci, cand_below, mk)[met] - \
                    self.rates(self.base, self.bi, self.base_below, mk)[met]
        for pop, met, name in (("NL", "cw_pos", "R1"), ("NAME", "cw_pos", "R3"), ("NAME", "misled", "R5/pooled")):
            mk = m0 & (self.pop == pop)
            res[name] = self.rates(self.cand, self.ci, cand_below, mk)[met] - \
                self.rates(self.base, self.bi, self.base_below, mk)[met]
        return res


def sweep(pp, floors):
    """Design 3.4: per language, the candidate's floor over SWEEP (others fixed), point deltas vs J40 on FIT."""
    res = {}
    for L in LANGS:
        pts, feas = [], []
        for f in SWEEP:
            d = pp.deltas(pp.cand.below(dict(floors, **{L: f}))[pp.ci])
            pts.append(dict(floor=f, **{k: float(v) for k, v in d.items()}))
            if d[f"R2/{L}"] <= R2_BOUND + EPS and d[f"R5/{L}"] <= R5_BOUND + EPS:
                feas.append(f)
        res[L] = dict(feasible=feas, points=pts)
    return res


def misled_of(arm, ix, below, mask):
    pos, r1 = arm.pos[ix][mask], arm.rank1[ix][mask]
    d = (pos & r1).sum()
    return (pos & r1 & below[mask]).sum() / d if d else None


def refit(pp, floors, mask=None, margin=0.0, info=None):
    """Rule 3.5: per language the largest 2-dp floor whose stack name misled (rows `mask`) is <= J40's there,
    other languages at `floors`. A language with no rank-1 name positive on either side keeps its floor.
    Rule 3.5m: with `margin` (a fraction, 0.015 = 1.5 points) the target is J40's misled minus the margin,
    clamped at 0 (then the floor is the largest with no misled row). `info`, when a dict, gets
    {lang: {"target", "clamped"}} for every fitted language."""
    m0 = np.ones(len(pp.bi), bool) if mask is None else mask
    out = {}
    for L in LANGS:
        mk = m0 & (pp.pop == "NAME") & (pp.lang == L)
        target = misled_of(pp.base, pp.bi, pp.base_below, mk)
        if target is None or misled_of(pp.cand, pp.ci, pp.cand.below()[pp.ci], mk) is None:
            out[L] = floors[L]
            continue
        clamped = target - margin < 0.0
        target = 0.0 if clamped else target - margin
        if info is not None:
            info[L] = {"target": float(target), "clamped": bool(clamped)}
        best = None
        for f in REFIT_GRID:
            m = misled_of(pp.cand, pp.ci, pp.cand.below(dict(floors, **{L: f}))[pp.ci], mk)
            if m <= target + EPS:
                best = f
        if best is None:
            raise ControlFailed(f"rule 3.5: no floor in the grid reaches J40's name misled for {L}")
        out[L] = best
    return out


def fold_of(pp, seed=SEED, k=FOLDS):
    """Fold id per paired row: stratified by population x language, rows of a stratum in id order, permuted."""
    rng = np.random.default_rng(seed)
    fold = np.empty(len(pp.bi), dtype=int)
    for pop in POPS:
        for l in LANGS:
            ix = np.flatnonzero((pp.pop == pop) & (pp.lang == l))
            ix = ix[rng.permutation(len(ix))]
            fold[ix] = np.arange(len(ix)) % k
    return fold


def oof(pp, floors, seed=SEED, k=FOLDS, margin=0.0, infos=None):
    """Out-of-fold verdict of the candidate under rule 3.5 (fit on k-1 folds, applied to the held fold); `margin`
    as in `refit`; `infos`, when a list, gets each fold fit's `refit` info."""
    fold = fold_of(pp, seed, k)
    below = np.zeros(len(pp.bi), bool)
    fits = []
    for f in range(k):
        inf = {} if infos is not None else None
        fl = refit(pp, floors, fold != f, margin, inf)
        if infos is not None:
            infos.append(inf)
        fits.append(fl)
        b = pp.cand.below(fl)[pp.ci]
        below[fold == f] = b[fold == f]
    full = np.zeros(len(pp.cand.ids), bool)
    full[pp.ci] = below
    return pp.cand.view(pp.cand.name + "-oof", fixed_below=full), fits, fold


# ---- controls ---------------------------------------------------------------------------------------
def d1_selftest():
    """D1 at runtime: a planted held-out row must raise."""
    try:
        fit_only([dict(id="planted", ho=True)])
    except HeldOutLeak:
        return True
    return False


def d7_shuffle(arm, resamples, seed):
    """AUC_pos of the cosine top's cosine with rank-1 labels permuted over all FIT positives; CI must cover 0.5."""
    rng = np.random.default_rng(seed)
    pos = np.flatnonzero(arm.pos)
    lab = arm.rank1.copy()
    lab[pos] = arm.rank1[pos][rng.permutation(len(pos))]
    sh = arm.view(arm.name + "-shuffled")
    sh.rank1 = lab
    order, sizes = [], []
    for pop in POPS:
        for l in LANGS:
            ix = [i for i in pos if arm.pop[i] == pop and arm.lang[i] == l]
            if ix:
                order += ix
                sizes.append(len(ix))
    idx = np.array(order, dtype=int)
    one = np.ones((1, len(idx)))
    p = cell_stats(sh, idx, sh.below(), one)["auc_pos"][0]
    W = draw_weights(sizes, np.random.default_rng(seed), max(resamples, 200))
    c = ci(p, cell_stats(sh, idx, sh.below(), W)["auc_pos"])
    # Under exchangeable labels E[AUC] = 0.5; the mean of 200 permutations must sit within 4 SE of it.
    perm = []
    for _ in range(200):
        lab2 = arm.rank1.copy()
        lab2[pos] = arm.rank1[pos][rng.permutation(len(pos))]
        sh.rank1 = lab2
        perm.append(cell_stats(sh, idx, sh.below(), one)["auc_pos"][0])
    sh.rank1 = lab
    perm = np.array(perm)
    se = perm.std(ddof=1) / np.sqrt(len(perm))
    ci_ok = bool(c["lo"] <= 0.5 <= c["hi"])
    mean_ok = bool(abs(perm.mean() - 0.5) <= 4 * se)
    return dict(c, perm_mean=float(perm.mean()), perm_se=float(se), ci_ok=ci_ok, mean_ok=mean_ok,
                ok=ci_ok and mean_ok)


def top_differ(a, b):
    return sum(1 for q in a.ids if q in b.at and a.top[a.at[q]] != b.top[b.at[q]])


# ---- decision inputs ----------------------------------------------------------------------------
def decide(res):
    """Mechanical reading of the pre-registered rules (design section 4) for arm F."""
    if "F" not in res["pairs_vs_J40"]:
        return {"evaluated": False, "why": "arm F not run"}
    g_fit, g_oof = res["gates"]["F"], res["gates"]["F-oof"]
    failing = {"R2/go", "R5/rust", "R5/typescript", "R5/pooled"} | {k for k, v in g_fit.items() if not v["ok"]}
    failing_langs = sorted({k.split("/")[1] for k in failing if k.split("/")[-1] in LANGS})
    oof_ok = all(g_oof[k]["ok"] for k in failing if k in g_oof) and g_oof["R1"]["ok"] and g_oof["R3"]["ok"]
    feas = {l: bool(res["sweep"]["F"][l]["feasible"]) for l in failing_langs}
    out = dict(evaluated=True, failing_cells=sorted(failing), failing_langs=failing_langs,
               fit_gates_F={k: v["ok"] for k, v in g_fit.items()}, oof_gates_F={k: v["ok"] for k, v in g_oof.items()},
               feasible_F=feas)
    if oof_ok:
        out["branch"] = "D-F: refit CRE floors (branch 2)"
        return out
    if all(feas.values()):
        out["branch"] = "D-Fm: floors marginal (owner question Q3)"
        return out
    out["branch"] = "D-M: another fine-tune round (branch 3)"
    pf, pb = res["pairs_vs_J40"]["F"], res.get("pairs_B_vs_F")
    per = {}
    for l in (l for l, ok in feas.items() if not ok):
        pops = sorted({"NL" if k.startswith("R2") else "NAME" for k in failing if k.endswith("/" + l)})
        for pop in pops:
            d = pf[f"{pop}/{l}"]["delta"]
            dr = d["top1"]["hi"] < 0 or (d["rank_term"]["point"] > RANK_TERM_BOUND and
                                          (d["rank_term"]["lo"] > 0 or d["rank_term"]["hi"] < 0))
            ds = d["top1"]["hi"] >= 0 and (d["auc_pos"]["hi"] < 0 or d["auc_abs"]["hi"] < 0)
            if pb is None:
                dx = None
            else:
                e = pb[f"{pop}/{l}"]["delta"]
                dx = e["top1"]["lo"] > 0 or e["auc_pos"]["lo"] > 0 or \
                    (bool(res["sweep"].get("B", {}).get(l, {}).get("feasible")) and not feas[l])
            per[f"{pop}/{l}"] = {"D-R": bool(dr), "D-S": bool(ds),
                                 "D-X": "n/a (arm B not run)" if dx is None else bool(dx),
                                 "D-W": "n/a (arm B not run)" if dx is None else (not dx)}
    out["model_rules"] = per
    return out


def round_gates(res, cm=None, misled_margin=None):
    """Design 7: G0-G4 of the candidate, read off a finished result. Every missing input is a failed gate.
    exit: 0 all pass; 3 only go cells fail (G1 R2/go, R5/go; G3 go); 1 anything else.
    Round 3: `cm` (soup.py cm's cm.json as a dict; {} when the file is missing) adds G0/C-M and G0/S-lam, each
    passing only on `"pass": true`; `misled_margin` (points) is recorded as misledMargin, with targetClamped
    (per N/Nq: the languages whose rule-3.5m target was clamped at 0, in-sample and per fold). With both None the
    result is round 2's."""
    items = {}  # id -> ok, flat so the exit rule reads one list

    def put(gid, ok, **detail):
        items[gid] = dict(ok=bool(ok), **detail)

    ctl = res.get("controls", {})
    for k in ("D1", "D2", "D3", "D4", "D5", "D6", "D7", "gm452_run_agrees"):
        put(f"G0/{k}", ctl.get(k, {}).get("ok") is True)
    d6 = ctl.get("D6", {}).get("shown_top_differs", {})
    for k in ("N vs F", "Nq vs N"):
        put(f"G0/D6/{k}", d6.get(k, 0) > 0)
    if cm is not None:
        for gid, key in (("G0/C-M", "cm"), ("G0/S-lam", "slam")):
            part = cm.get(key) if isinstance(cm.get(key), dict) else {}
            put(gid, part.get("pass") is True, **({"why": "missing"} if not part else {}))
    for view in ("N-refit-insample", "N-oof", "Nq-refit-insample", "Nq-oof"):
        g = res.get("gates", {}).get(view)
        if not g:
            put(f"G1/{view}", False, why="missing")
            continue
        for cell, v in g.items():
            put(f"G1/{view}/{cell}", v["ok"], value=v["value"], bound=v["bound"])
    nf = res.get("pairs_N_vs_F", {})
    d = nf.get("NL/pooled", {}).get("delta", {}).get("r10")
    put("G2/pooled", d is not None and d["lo"] >= G2_POOLED_LO - EPS, lo=None if d is None else d["lo"], bound=G2_POOLED_LO)
    for l in LANGS:
        d = nf.get(f"NL/{l}", {}).get("delta", {}).get("r10")
        put(f"G2/{l}", d is not None and d["point"] >= G2_LANG_POINT - EPS, point=None if d is None else d["point"],
            bound=G2_LANG_POINT)
    bf = res.get("pairs_B_vs_F", {})
    for l in G3_LANGS:
        n = nf.get(f"NAME/{l}", {}).get("delta", {}).get("top1")
        b = bf.get(f"NAME/{l}", {}).get("delta", {}).get("top1")
        bar = None if b is None else G3_SHARE * b["point"]
        ok = n is not None and bar is not None and n["lo"] > 0 and n["point"] >= bar - EPS
        put(f"G3/{l}", ok, lo=None if n is None else n["lo"], point=None if n is None else n["point"], bar=bar)
    sb = res.get("pairs_S_vs_B", {})
    for pop in POPS:
        d = sb.get(f"{pop}/pooled", {}).get("delta", {}).get("top1")
        put(f"G4/{pop}", d is not None and d["lo"] <= 0, lo=None if d is None else d["lo"])
    failing = sorted(k for k, v in items.items() if not v["ok"])
    go_only = bool(failing) and all(
        k in ("G1/%s/%s/go" % (v, c) for v in ("N-refit-insample", "N-oof", "Nq-refit-insample", "Nq-oof")
              for c in ("R2", "R5")) or k == "G3/go" for k in failing)
    code = 0 if not failing else 3 if go_only else 1
    verdict = {0: "pass: TEST run", 3: "go-only failure: Go specialist, no TEST run", 1: "fail: report, owner question"}[code]
    out = dict(exit=code, verdict=verdict, failing=failing, items=items)
    if misled_margin is not None:
        out["misledMargin"] = misled_margin
        out["targetClamped"] = {n: res.get("refit", {}).get(n, {}).get("targetClamped") for n in ROUND_ARMS}
    return out


# ---- output ---------------------------------------------------------------------------------------
def pts(x):
    return "n/a" if x is None or (isinstance(x, float) and np.isnan(x)) else f"{100 * x:+.1f}"


def lvl(x):
    return "n/a" if x is None or np.isnan(x) else f"{x:.3f}"


def markdown(res):
    L = ["# GM-761 D6 diagnosis (FIT half only)", "",
         f"seed {res['seed']}, resamples {res['resamples']}, arms {', '.join(res['arms'])}. "
         "Deltas are candidate minus J40, points (x100); intervals are paired stratified percentile 95%.", ""]
    L += ["## Arms", "", "| arm | run | CE | beta | floors | FIT rows | dropped |", "|---|---|---|---|---|---|---|"]
    for a, m in res["arm_meta"].items():
        fl = " / ".join(f"{m['floors'][l]:.2f}" for l in LANGS)
        L.append(f"| {a} | {m['run']} | {m['ce']} | {m['beta']:g} | {fl} | {m['rows']} | {m['dropped']} |")
    L += ["", "## Controls", "", "| control | ok | detail |", "|---|---|---|"]
    for k, v in res["controls"].items():
        L.append(f"| {k} | {v.get('ok')} | {json.dumps({x: y for x, y in v.items() if x != 'ok'}, default=str)[:300]} |")
    L += ["", "## Levels (point, FIT)", ""]
    for a, lv in res["levels"].items():
        L += [f"### {a}", "", "| cell | n | top-1 | r@10 | MRR | emb top-1 | win@30 | misled | CW pos | CW abs | AUC_pos | AUC_abs |",
              "|---|---|---|---|---|---|---|---|---|---|---|---|"]
        for k, v in lv.items():
            L.append(f"| {k} | {v['n']} | " + " | ".join(lvl(v[m]) for m in METRICS) + " |")
        L.append("")
    show = ("top1", "r10", "emb1", "win30", "misled", "cw_pos", "cw_abs", "auc_pos", "auc_abs", "rank_term", "verdict_term")
    blocks = [(f"{a} vs J40", p) for a, p in res["pairs_vs_J40"].items()]
    if res.get("pairs_B_vs_F"):
        blocks.append(("B vs F (forgetting)", res["pairs_B_vs_F"]))
    if res.get("pairs_N_vs_F"):
        blocks.append(("N vs F (G2, G3)", res["pairs_N_vs_F"]))
    if res.get("pairs_S_vs_B"):
        blocks.append(("S vs B (G4)", res["pairs_S_vs_B"]))
    for title, p in blocks:
        L += [f"## {title}", "", "| cell | n | " + " | ".join(show) + " |", "|---|---|" + "---|" * len(show)]
        for k, v in p.items():
            L.append(f"| {k} | {v['n']} | " + " | ".join(
                f"{pts(v['delta'][m]['point'])} [{pts(v['delta'][m]['lo'])}, {pts(v['delta'][m]['hi'])}]" for m in show) + " |")
        L.append("")
    L += ["## D6 cells on FIT (pass = within bound)", "", "| arm | " + " | ".join(next(iter(res["gates"].values())).keys()) + " |",
          "|---|" + "---|" * len(next(iter(res["gates"].values())))]
    for a, g in res["gates"].items():
        L.append(f"| {a} | " + " | ".join(f"{pts(v['value'])} {'ok' if v['ok'] else 'FAIL'}" for v in g.values()) + " |")
    L += ["", "## Floor sweep: feasible floors per language (dR2_L <= +3.0 and dR5_L <= +1.0, in-sample)", "",
          "| arm | " + " | ".join(LANGS) + " |", "|---|" + "---|" * len(LANGS)]
    for a, sw in res["sweep"].items():
        L.append(f"| {a} | " + " | ".join(
            (f"{sw[l]['feasible'][0]:.2f}-{sw[l]['feasible'][-1]:.2f} ({len(sw[l]['feasible'])})" if sw[l]["feasible"] else "empty")
            for l in LANGS) + " |")
    L += ["", "## Rule 3.5 refit (all of FIT) and out-of-fold folds", ""]
    for a, r in res["refit"].items():
        L.append(f"- {a}: refit {r['floors']}; fold fits {r['fold_floors']}")
    L += ["", "## Decision inputs (mechanical reading of design section 4)", "", "```",
          json.dumps(res["decision"], indent=1, default=str), "```", ""]
    return "\n".join(L)


def jdefault(o):
    if isinstance(o, (np.integer,)):
        return int(o)
    if isinstance(o, (np.floating,)):
        return float(o)
    if isinstance(o, np.bool_):
        return bool(o)
    return str(o)


# ---- main -----------------------------------------------------------------------------------------
def parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--work", type=Path, required=True)
    ap.add_argument("--out-dir", type=Path, required=True)
    ap.add_argument("--arms", default=None, help=f"comma list of {list(ARMS)}; J40 is required; default: the six "
                    f"{list(BASE_ARMS)}, plus N,Nq with --cand-run and S with --shuf-run")
    ap.add_argument("--resamples", type=int, default=RESAMPLES)
    ap.add_argument("--seed", type=int, default=SEED)
    ap.add_argument("--l6-cache-dir", type=Path, help="default <work>/rerank_cache_gm700_rust")
    ap.add_argument("--qat-cache-dir", type=Path, help="default <work>/rerank_cache_gm741_qat")
    ap.add_argument("--base-cre-cache-dir", type=Path, help="l6 cache with base CRE's windows (default <work>/rerank_cache_gm761)")
    ap.add_argument("--cand-run", help="run dir (under --work) of the candidate int8 for arms N and Nq")
    ap.add_argument("--cand-l6-cache-dir", type=Path, help="default <work>/rerank_cache_gm761r2_l6")
    ap.add_argument("--cand-qat-cache-dir", type=Path, help="default <work>/rerank_cache_gm761r2_qat")
    ap.add_argument("--shuf-run", help="run dir (under --work) of the shuffled control int8 for arm S")
    ap.add_argument("--shuf-l6-cache-dir", type=Path, help="default <work>/rerank_cache_gm761r2_shuf_l6")
    ap.add_argument("--misled-margin", type=float, default=None,
                    help="rule 3.5m margin m in points (1.5 = 0.015 of name misled) for the refit of every REFIT_ARMS "
                         "arm; D5 stays at 0; default: none (rule 3.5, round_gate.json without misledMargin)")
    ap.add_argument("--cm-json", type=Path, help="soup.py cm output; adds G0/C-M and G0/S-lam (missing file = failed)")
    a = ap.parse_args(argv)
    if a.misled_margin is not None and a.misled_margin < 0:
        ap.error("--misled-margin must be >= 0")
    if a.arms is None:
        a.arms = ",".join(BASE_ARMS + (ROUND_ARMS if a.cand_run else ()) + (("S",) if a.shuf_run else ()))
    a.arms = [x.strip() for x in a.arms.split(",") if x.strip()]
    bad = [x for x in a.arms if x not in ARMS]
    if bad or "J40" not in a.arms:
        ap.error(f"--arms: unknown {bad}" if bad else "--arms must include J40")
    if "Fm" in a.arms and "F" not in a.arms:
        ap.error("--arms: Fm needs F")
    if set(a.arms) & set(ROUND_ARMS) and not a.cand_run:
        ap.error("--arms: N and Nq need --cand-run")
    if "S" in a.arms and not a.shuf_run:
        ap.error("--arms: S needs --shuf-run")
    if "S" in a.arms and "B" not in a.arms:
        ap.error("--arms: S needs B")
    if set(a.arms) & set(ROUND_ARMS) and not {"F", "B"} <= set(a.arms):
        ap.error("--arms: N and Nq need F and B (G2, G3)")
    if "Nq" in a.arms and "N" not in a.arms:
        ap.error("--arms: Nq needs N")
    a.l6_cache_dir = a.l6_cache_dir or a.work / "rerank_cache_gm700_rust"
    a.qat_cache_dir = a.qat_cache_dir or a.work / "rerank_cache_gm741_qat"
    a.base_cre_cache_dir = a.base_cre_cache_dir or a.work / "rerank_cache_gm761"
    a.cand_l6_cache_dir = a.cand_l6_cache_dir or a.work / "rerank_cache_gm761r2_l6"
    a.cand_qat_cache_dir = a.cand_qat_cache_dir or a.work / "rerank_cache_gm761r2_qat"
    a.shuf_l6_cache_dir = a.shuf_l6_cache_dir or a.work / "rerank_cache_gm761r2_shuf_l6"
    return a


def stop(res, out_dir, msg):
    res["stopped"] = msg
    (out_dir / "diag.json").write_text(json.dumps(res, indent=1, default=jdefault))
    print(f"STOP: {msg}", file=sys.stderr)
    sys.exit(2)


def main(argv=None):
    a = parse_args(argv)
    RUNS["cand"], RUNS["shuf"] = a.cand_run, a.shuf_run
    a.out_dir.mkdir(parents=True, exist_ok=True)
    t0 = time.monotonic()
    res = {"seed": a.seed, "resamples": a.resamples, "arms": a.arms, "loadavg_start": os.getloadavg(),
           "controls": {}, "arm_meta": {}, "timing_s": {}}
    margin = (a.misled_margin or 0.0) / 100.0
    if a.misled_margin is not None:
        res["misledMargin"] = a.misled_margin
    ctl = res["controls"]
    ctl["D1"] = dict(ok=d1_selftest(), how="loader drops sha256-odd rows; planted held-out row raises in fit_only")
    if not ctl["D1"]["ok"]:
        stop(res, a.out_dir, "D1: a planted held-out row did not raise")
    shipped = SFR.structured_floors()
    cref, cre_default = cre_floors()
    res["cre_floors_variant_rs"] = dict(cref, default=cre_default)
    cache = {"l6": a.l6_cache_dir, "qat": a.qat_cache_dir}
    if "B" in a.arms and not a.base_cre_cache_dir.is_dir():
        stop(res, a.out_dir, f"arm B needs base CRE's l6 cache: {a.base_cre_cache_dir} is not a directory")
    run_cache = {("cand", "l6"): a.cand_l6_cache_dir, ("cand", "qat"): a.cand_qat_cache_dir,
                 ("shuf", "l6"): a.shuf_l6_cache_dir, ("base", "l6"): a.base_cre_cache_dir}
    for (r_, c_), d_ in run_cache.items():
        if any(ARMS[n]["run"] == r_ and ARMS[n]["ce"] == c_ for n in a.arms) and not d_.is_dir():
            stop(res, a.out_dir, f"arms of run {r_}/{c_} need the cache {d_}, which is not a directory")

    arms, d2 = {}, {}
    groups = {}
    for name in a.arms:
        sp = ARMS[name]
        groups.setdefault((sp["run"], sp["ce"]), []).append(name)
    for (run, ce), names in groups.items():
        t = time.monotonic()
        cs, sc, flags, meta = setup(a.work, run, ce, run_cache.get((run, ce), cache[ce]))
        for name in names:
            sp = ARMS[name]
            if name == "Fm":
                continue  # built from F's table below
            if sp["floors"] == "shipped":
                floors = shipped
            elif sp["floors"] == "cre":
                floors = cref
            else:
                nf = FR.name_fit(gm697_fit_outs(a.work, run), "fit")
                if set(nf) < set(LANGS):
                    stop(res, a.out_dir, f"{name}: name_fit has no floor for {sorted(set(LANGS) - set(nf))}")
                floors = {l: nf[l][2] for l in LANGS}
            beta, tuned = sp["beta"], None
            if beta == "fit":
                (beta, key, added), n_fit = LV.tune_beta_on_fit(cs, sc)
                tuned = dict(fit_r10=key[0], fit_mrr=key[1], grid_added=added, fit_queries=n_fit)
            arm, d2[name] = load_arm(name, cs, sc, flags, beta, floors, dict(meta, beta_tuned=tuned))
            arms[name] = arm
        if "Fm" in names:
            jina_fit = gm697_fit_outs(a.work, "jina")
            mf, rates, selfm = FR.matched_floors(gm697_fit_outs(a.work, "cre"), jina_fit, shipped)
            if set(mf) < set(LANGS):
                stop(res, a.out_dir, f"Fm: matched floors missing {sorted(set(LANGS) - set(mf))}")
            mf = {l: mf[l] for l in LANGS}
            res["Fm_matched"] = dict(floors=mf, rates=rates, base_self_match=selfm,
                                     base_self_match_within_tol=all(abs(selfm[l] - shipped[l]) <= FR.MATCH_TOL + 1e-9 for l in LANGS),
                                     pool="FIT side only (sha256-even ids); gm697's own CLI pool also counts held-out names")
            arms["Fm"] = arms["F"].view("Fm", floors=mf)
            arms["Fm"].meta = dict(arms["F"].meta)
            _, d2["Fm"] = load_arm("Fm", cs, sc, flags, arms["F"].beta, mf, meta)
        del cs, sc, flags
        res["timing_s"][f"setup {run}/{ce}"] = round(time.monotonic() - t, 1)
    for name, arm in arms.items():
        res["arm_meta"][name] = dict(arm.meta, beta=arm.beta, floors=arm.floors, rows=len(arm.ids))

    # cheap controls first
    ctl["D2"] = dict(ok=all(v["ok"] for v in d2.values()), per_arm=d2)
    if not ctl["D2"]["ok"]:
        stop(res, a.out_dir, "D2: per-query flags differ from gm461.per_query_rows on FIT")
    if "F" in arms:
        nf = FR.name_fit(gm697_fit_outs(a.work, "cre"), "fit")
        got = {l: nf[l][2] if l in nf else None for l in LANGS}
        ctl["D4"] = dict(ok=all(got[l] is not None and abs(got[l] - cref[l]) < 1e-9 for l in LANGS), name_fit=got,
                         variant_rs=cref)
        if not ctl["D4"]["ok"]:
            stop(res, a.out_dir, "D4: name_fit(F, fit) does not reproduce CRE_FLOORS")
    else:
        ctl["D4"] = dict(ok=None, skipped="arm F not run")
    j40 = arms["J40"]
    pp_self = Paired(j40, j40)
    try:
        self_fl = refit(pp_self, j40.floors)
    except ControlFailed as e:
        stop(res, a.out_dir, f"D5: {e}")
    d5 = pp_self.deltas(j40.below(self_fl)[pp_self.ci])
    ctl["D5"] = dict(ok=all(d5[f"R5/{l}"] == 0 for l in LANGS), refit=self_fl, dR5={l: d5[f"R5/{l}"] for l in LANGS})
    if not ctl["D5"]["ok"]:
        stop(res, a.out_dir, "D5: J40 refit against itself changes name misled")
    d6 = {}
    d6_pairs = (("F", "J40"), ("B", "F"), ("Fq", "F"), ("N", "F"), ("Nq", "N"))
    for x, y in d6_pairs:
        if x in arms and y in arms:
            d6[f"{x} vs {y}"] = top_differ(arms[x], arms[y])
    ctl["D6"] = dict(ok=all(v > 0 for v in d6.values()), shown_top_differs=d6,
                     skipped=[f"{x} vs {y}" for x, y in d6_pairs if f"{x} vs {y}" not in d6])
    if not ctl["D6"]["ok"]:
        stop(res, a.out_dir, "D6: two arms show the same top on every FIT query")

    # sweep and refit (points), out-of-fold arms
    res["sweep"], res["refit"], paired_arms = {}, {}, {}
    for name, arm in arms.items():
        if name in ("J40", "S"):
            continue
        pp = Paired(j40, arm)
        res["sweep"][name] = sweep(pp, arm.floors)
        if name in REFIT_ARMS:
            try:
                info, infos = {}, []
                full = refit(pp, arm.floors, margin=margin, info=info)
                oarm, fits, _ = oof(pp, arm.floors, a.seed, margin=margin, infos=infos)
            except ControlFailed as e:
                stop(res, a.out_dir, f"{name}: {e}")
            res["refit"][name] = dict(floors=full, fold_floors=fits)
            if a.misled_margin is not None:
                res["refit"][name]["targetClamped"] = {
                    "insample": {l: v["clamped"] for l, v in info.items()},
                    "folds": [{l: v["clamped"] for l, v in fi.items()} for fi in infos]}
                res["refit"][name]["targets"] = {"insample": info, "folds": infos}
            paired_arms[f"{name}-oof"] = oarm
            paired_arms[f"{name}-refit-insample"] = arm.view(f"{name}-refit", floors=full)
        paired_arms[name] = arm
    res["timing_s"]["sweep+refit"] = round(time.monotonic() - t0, 1)

    # bootstrap
    gm452_check = []
    res["levels"] = {n: levels(x) for n, x in arms.items()}
    res["pairs_vs_J40"] = {}
    order = [n for n in ("J20", "F", "Fq", "B", "Fm", "N", "Nq") if n in paired_arms] + \
        [n for n in paired_arms if n.endswith("-oof") or n.endswith("-insample")]
    for n in order:
        res["pairs_vs_J40"][n] = pair(j40, paired_arms[n], a.resamples, a.seed, gm452_check)
    if "B" in arms and "F" in arms:
        res["pairs_B_vs_F"] = pair(arms["F"], arms["B"], a.resamples, a.seed, gm452_check)
    if "N" in arms and "F" in arms:
        res["pairs_N_vs_F"] = pair(arms["F"], arms["N"], a.resamples, a.seed, gm452_check)
    if "S" in arms and "B" in arms:
        res["pairs_S_vs_B"] = pair(arms["B"], arms["S"], a.resamples, a.seed, gm452_check)
    res["timing_s"]["bootstrap"] = round(time.monotonic() - t0, 1)
    extra = [res[k] for k in ("pairs_B_vs_F", "pairs_N_vs_F", "pairs_S_vs_B") if k in res]
    d3 = max(v["d3_max_abs_diff"] for p in list(res["pairs_vs_J40"].values()) + extra for v in p.values())
    ctl["D3"] = dict(ok=bool(d3 <= D3_TOL), max_abs_diff=d3)
    ctl["gm452_run_agrees"] = dict(ok=bool(not gm452_check or max(gm452_check) <= 1e-12),
                                   max_abs_diff=max(gm452_check) if gm452_check else None, cells=len(gm452_check))
    if "F" in arms:
        ctl["D7"] = d7_shuffle(arms["F"], a.resamples, a.seed)
    else:
        ctl["D7"] = dict(ok=None, skipped="arm F not run")
    for k in ("D3", "gm452_run_agrees", "D7"):
        if ctl[k]["ok"] is False:
            stop(res, a.out_dir, f"{k} failed")

    res["gates"] = {n: gates(p) for n, p in res["pairs_vs_J40"].items()}
    res["decision"] = decide(res)
    res["loadavg_end"] = os.getloadavg()
    res["timing_s"]["total"] = round(time.monotonic() - t0, 1)
    (a.out_dir / "diag.json").write_text(json.dumps(res, indent=1, default=jdefault))
    (a.out_dir / "diag.md").write_text(markdown(json.loads(json.dumps(res, default=jdefault))))
    if "F" in res["refit"]:
        (a.out_dir / "floors_refit.json").write_text(json.dumps(res["refit"]["F"]["floors"], indent=1) + "\n")
    for n in ROUND_ARMS:
        if n in res["refit"]:
            (a.out_dir / f"floors_refit_{n}.json").write_text(json.dumps(res["refit"][n]["floors"], indent=1) + "\n")
            (a.out_dir / f"beta_{n}.json").write_text(json.dumps(
                dict(beta=arms[n].beta, tuned=arms[n].meta.get("beta_tuned")), indent=1, default=jdefault) + "\n")
    code = 0
    if "N" in arms:
        cm = None
        if a.cm_json is not None:
            try:
                cm = json.loads(a.cm_json.read_text())
            except (OSError, ValueError):
                cm = {}
            cm = cm if isinstance(cm, dict) else {}
        rg = round_gates(res, cm, a.misled_margin)
        (a.out_dir / "round_gate.json").write_text(json.dumps(rg, indent=1, default=jdefault) + "\n")
        code = rg["exit"]
    print(json.dumps({"controls": {k: v.get("ok") for k, v in ctl.items()}, "decision": res["decision"].get("branch"),
                      "timing_s": res["timing_s"],
                      "round_gate": rg["verdict"] if "N" in arms else None}, default=jdefault))
    if code:
        sys.exit(code)


if __name__ == "__main__":
    main()
