"""GM-735: F4 vs the shipped learned NL verdict on one side of eval v2, by the pre-registered rule.
(design: docs/design/GM-735-nl-verdict-port.md section 4, "Decision rule")

Reads the shipped constants from core-mcp/src/nl_verdict_model.rs (no refit, no threshold change), checks every
v2 NL row's z and verdict against core-mcp/src/testdata/nl_verdict_parity.json, and scores F4 and the model on
the NL rows of one side, at the shipped stack (jina, ce l6, beta 20, K 30). F4 is gm461_learned_verdict.arm_outs
at beta 20 (blend order, shipped floors on the cosine-top row); the model arm is the same outcomes with the
verdict replaced (refuse when z < threshold of the shown row's language).

  --side fit      dry run: no held-out outcome is computed. Checks F4's and the model's kept right tops per
                  shown-row language on FIT (the model must match F4 by construction).
  --side heldout  the one confirmation read.

Rule (paired bootstrap vs F4, 10,000 resamples, seed 735):
  criterion 2: pooled NL dCW (CW pos + CW absent, rerank_eval.gates' "cw", languages weighted equally) passes
               when its one-sided 95% upper bound (95th percentile) is below 0.
  criterion 3: per query language, misled delta point estimate <= +3 pts passes; 95% interval (2.5/97.5) reported.

  python3 gm735_nl_verdict_measure.py --work <v2 work> --side fit|heldout [--cache-dir <dir>] [--out <json>]
  (needs numpy and tokenizers<0.22, e.g. uv run --no-project --python 3.12 --with numpy --with "tokenizers==0.21.*" python ...)
"""
import argparse
import json
import math
import re
import sys
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import gm461_learned_verdict as L  # noqa: E402
import gm701_floor_or_blend as G  # noqa: E402
import rerank_q5_diag as Q5  # noqa: E402
import shipped_floor_rates as SFR  # noqa: E402

R = L.R
ROOT = HERE.parents[1]
RS_PATH = ROOT / "core-mcp/src/nl_verdict_model.rs"
FIXTURE_PATH = ROOT / "core-mcp/src/testdata/nl_verdict_parity.json"
CE = "l6"
SEED = 735
RESAMPLES = 10000
MISLED_MARGIN = 3.0  # points
LANGS = L.LANGS


def stop(msg):
    print(f"STOP: {msg}", file=sys.stderr)
    sys.exit(2)


def shipped_constants():
    src = RS_PATH.read_text()

    def arr(name):
        m = re.search(rf"pub const {name}: \[[^\]]+\] = \[(.*?)\];", src, re.S)
        return m.group(1)

    floats = lambda s: [float(v) for v in re.findall(r"-?\d+\.\d+(?:e-?\d+)?", s)]
    k = dict(columns=re.findall(r'"([^"]+)"', arr("COLUMNS")), mean=floats(arr("MEAN")), sd=floats(arr("SD")),
             weights=floats(arr("WEIGHTS")),
             intercept=float(re.search(r"pub const INTERCEPT: f64 = (\S+);", src).group(1)),
             th={l: float(v) for l, v in re.findall(r'\("(\w+)", (\S+)\)', arr("THRESHOLD_BY_LANGUAGE"))},
             beta=float(re.search(r"pub const STACK_BETA: f64 = (\S+);", src).group(1)),
             window=int(re.search(r"pub const STACK_WINDOW: usize = (\d+);", src).group(1)),
             rerank=re.search(r'pub const STACK_RERANK: &str = "(\w+)";', src).group(1),
             embedding=re.search(r'pub const STACK_EMBEDDING: &str = "(\w+)";', src).group(1),
             sha=re.search(r'pub const STACK_CE_SHA256: &str = "(\w+)";', src).group(1))
    if k["columns"] != L.FULL:
        stop(f"COLUMNS {k['columns']} != gm461 FULL {L.FULL}")
    if not (len(k["mean"]) == len(k["sd"]) == len(k["weights"]) == len(L.FULL)):
        stop("constant arrays have the wrong length")
    if sorted(k["th"]) != sorted(LANGS):
        stop(f"thresholds {sorted(k['th'])} != {LANGS}")
    if (k["embedding"], k["rerank"], k["window"]) != ("jina", CE, L.S.K):
        stop(f"stack {k['embedding']}/{k['rerank']}/K{k['window']} != jina/{CE}/K{L.S.K}")
    if k["beta"] != R.SHIPPED_CE[CE]["betas"]["jina"]:
        stop(f"STACK_BETA {k['beta']} != shipped {R.SHIPPED_CE[CE]['betas']['jina']}")
    return k


def z_of(k, X):
    return k["intercept"] + ((X - np.array(k["mean"])) / np.array(k["sd"])) @ np.array(k["weights"])


def boot_mean(v, lo_q, hi_q):
    """Mean of v and its bootstrap percentiles (rerank_eval's splitmix draws, seed SEED, RESAMPLES)."""
    v = np.asarray(v, dtype=np.float64)
    n = len(v)
    draws = R.splitmix_stream(SEED, RESAMPLES * n).reshape(RESAMPLES, n)
    s = np.sort(v[R.below(draws, n)].mean(axis=1))
    lo, hi = math.floor(lo_q * RESAMPLES), RESAMPLES - 1 - math.floor((1 - hi_q) * RESAMPLES)
    return float(v.mean()), float(s[lo]), float(s[hi])


def side_view(outs, heldout):
    """Copies with `held_out` set so that the side under test reads as held-out for every rerank_eval helper."""
    if heldout:
        return [dict(o) for o in outs]
    return [dict(o, held_out=(not o["held_out"]) if not o["mechanical"] else o["held_out"]) for o in outs]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", type=Path, required=True)
    ap.add_argument("--cache-dir", type=Path)
    ap.add_argument("--side", choices=("fit", "heldout"), required=True)
    ap.add_argument("--out", type=Path)
    a = ap.parse_args()
    heldout = a.side == "heldout"

    k = shipped_constants()
    beta = k["beta"]
    cs, sc, flags, sha = G.setup(a.work, a.cache_dir, None, CE)
    if sha != k["sha"]:
        stop(f"CE sha256 {sha} != STACK_CE_SHA256 {k['sha']}")
    R.SETTINGS["bootstrap_resamples"], R.SETTINGS["bootstrap_seed"] = RESAMPLES, SEED
    floors = SFR.structured_floors()
    rows, _ = L.features(cs, sc, flags, floors, beta)
    pop_of = {r["key"]: r["pop"] for r in rows}
    _, f4 = L.arm_outs(cs, sc, flags, pop_of, beta)

    # ---- shipped z and verdict for every v2 NL row, checked against the parity fixture (no labels) ----
    nl = [r for r in rows if r["pop"] == "NL"]
    z = z_of(k, L.matrix(nl, L.FULL))
    refuse = np.array([z_ < k["th"][r["tlang"]] for z_, r in zip(z, nl)], dtype=bool)
    fx = {(r["corpus"], r["id"]): r for r in json.loads(FIXTURE_PATH.read_text())["nl"]}
    if set(fx) != {r["key"] for r in nl}:
        stop(f"fixture NL rows {len(fx)} != features NL rows {len(nl)}")
    zdiff = max(abs(z_ - fx[r["key"]]["z"]) for z_, r in zip(z, nl))
    vmis = [r["id"] for ref, r in zip(refuse, nl) if bool(ref) != fx[r["key"]]["refuse"]]
    if zdiff > 1e-9 or vmis:
        stop(f"shipped z vs fixture: max |dz| {zdiff:.3g}, verdict mismatches {vmis[:10]}")

    # ---- arms (same outcomes, verdict replaced for NL rows) ----
    zmap = {r["key"]: (f"clf:{r['tlang']}", float(z_)) for r, z_ in zip(nl, z)}
    model_outs, model_floors = L.as_verdict(f4, zmap, {f"clf:{l}": t for l, t in k["th"].items()})
    side_of = {r["key"]: r["ho"] for r in rows}
    for o in f4:
        if not o["mechanical"] and side_of.get((o["corpus"], o["id"]), o["held_out"]) != o["held_out"]:
            stop(f"{o['id']}: outcome held_out != features side")
    f4v, mv = side_view(f4, heldout), side_view(model_outs, heldout)

    side_rows = [r for r in nl if r["ho"] == heldout]
    res = dict(side=a.side, seed=SEED, resamples=RESAMPLES, beta=beta, ce_sha256=sha, floors=floors,
               thresholds=k["th"], fixture_check=dict(rows=len(nl), max_abs_dz=zdiff, verdict_mismatches=0),
               n_nl_side=len(side_rows))

    # kept right tops per shown-row language (the export's matching rule; FIT must reproduce it)
    zk = dict(zip((r["key"] for r in nl), z))
    kept = {}
    for l in LANGS:
        rl = [r for r in side_rows if r["tlang"] == l and r["right"]]
        kept[l] = dict(right=len(rl), F4=sum(not r["floor"] for r in rl), model=sum(zk[r["key"]] >= k["th"][l] for r in rl))
    res["kept_by_shown_language"] = kept

    keep = R.nl_ho_all
    res["counts"] = {arm: dict(pooled=R.gm434(o, fl, keep), **{l: R.gm434(o, fl, keep, l) for l in LANGS})
                     for arm, (o, fl) in (("F4", (f4v, floors)), ("model", (mv, model_floors)))}
    g = Q5.fixed_floors_gates(f4v, mv, floors, model_floors)
    res["pooled"] = dict(dcw=g["cw"], dfa=g["fa"], fa_lang=g["fa_lang"])
    res["differ"] = int(sum((zk[r["key"]] < k["th"][r["tlang"]]) != r["floor"] for r in side_rows))

    # criterion 3: paired misled delta per query language
    mo = {o["id"]: o for o in mv}
    c3 = {}
    for l in LANGS:
        d = []
        for o in f4v:
            if not (keep(o) and o["language"] == l and o["positive"] and o["rank"] == 1):
                continue
            cf, cm = R.clears(o, floors), R.clears(mo[o["id"]], model_floors)
            if cf is None or cm is None:
                continue
            d.append(float(not cm) - float(not cf))
        pt, lo, hi = boot_mean(d, 0.025, 0.975)
        c3[l] = dict(n=len(d), delta_pts=100 * pt, ci95_pts=[100 * lo, 100 * hi],
                     passes=bool(100 * pt <= MISLED_MARGIN + 1e-9))
    res["criterion3_misled"] = c3
    dcw = g["cw"]
    res["criterion2"] = dict(dcw_pts=100 * dcw[0], ci90_pts=[100 * dcw[1], 100 * dcw[2]],
                             upper95_one_sided_pts=100 * dcw[2], passes=bool(dcw[2] < 0))

    text = json.dumps(res, indent=1, default=lambda o: o.item() if hasattr(o, "item") else str(o))
    if a.out:
        a.out.write_text(text)
    print(text)
    if not heldout:
        bad = {l: v for l, v in kept.items() if v["F4"] != v["model"]}
        if bad:
            stop(f"FIT: model kept != F4 kept per shown-row language: {bad}")


if __name__ == "__main__":
    main()
