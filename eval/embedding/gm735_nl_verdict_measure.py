"""GM-735: F4 vs the shipped learned NL verdict on one side of eval v2, by the pre-registered rule.
(design: docs/design/GM-735-nl-verdict-port.md section 4, "Decision rule"; per-CE stacks and the shipped arm:
docs/design/GM-802-verdict-refit-qat.md section 4)

Reads the shipped constants of the --ce stack from core-mcp/src/nl_verdict_model_<ce>.rs (no refit, no threshold
change), checks every v2 NL row's z and verdict against core-mcp/src/testdata/nl_verdict_parity_<ce>.json, and
scores F4 and the verdict on the NL rows of one side, at that stack (jina, the CE, its pinned beta, K 30). F4 is
gm461_learned_verdict.arm_outs at that beta (blend order, shipped floors on the cosine-top row). Two verdict arms,
both the same outcomes with the verdict replaced (refuse when z < threshold of the shown row's language):
  model    every NL row (the GM-735 shape); reported, and the arm the FIT kept-count check reads.
  shipped  what production ships: a row whose shown language is in nl_verdict.rs' FLOOR_LANGUAGES entry for
           the stack keeps F4's verdict. Criteria 2 and 3 read this arm.

  --side fit      dry run: no held-out outcome is computed. Checks F4's and the model's kept right tops per
                  shown-row language on FIT (the model must match F4 by construction).
  --side heldout  the one confirmation read.

Rule (paired bootstrap vs F4, 10,000 resamples, seed 735), on the shipped arm:
  criterion 2: pooled NL dCW (CW pos + CW absent, rerank_eval.gates' "cw", languages weighted equally) over the
               query languages DECISIVE_LANGS passes when its one-sided 95% upper bound (95th percentile) is
               below 0. The all-language dCW is reported per arm.
  criterion 3: per query language of DECISIVE_LANGS, misled delta point estimate <= +3 pts passes; 95% interval
               (2.5/97.5) reported. TypeScript's delta is reported per arm.

  python3 gm735_nl_verdict_measure.py --work <v2 work> [--ce l6|qat] --side fit|heldout [--cache-dir <dir>]
          [--out <json>]   (--ce defaults to qat; the cache defaults to <work>/CACHE_DIR[ce] of the export script)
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
import gm735_nl_verdict_export as X  # noqa: E402
import rerank_q5_diag as Q5  # noqa: E402
import shipped_floor_rates as SFR  # noqa: E402

R = L.R
ROOT = HERE.parents[1]
VERDICT_RS = ROOT / "core-mcp/src/nl_verdict.rs"
SEED = 735
RESAMPLES = 10000
MISLED_MARGIN = 3.0  # points
LANGS = L.LANGS
DECISIVE_LANGS = ["go", "python", "rust"]  # query languages criteria 2 and 3 decide on (GM-802 section 4)


def stop(msg):
    print(f"STOP: {msg}", file=sys.stderr)
    sys.exit(2)


def shipped_constants(ce):
    src = X.rs_path(ce).read_text()

    def arr(name):
        return re.search(rf"^    {name}: &?\[(.*?)\],$", src, re.S | re.M).group(1)

    def field(name, pat):
        return re.search(rf"^ +{name}: {pat},$", src, re.M).group(1)

    floats = lambda s: [float(v) for v in re.findall(r"-?\d+\.\d+(?:e-?\d+)?", s)]
    k = dict(columns=re.findall(r'"([^"]+)"', arr("columns")), mean=floats(arr("mean")), sd=floats(arr("sd")),
             weights=floats(arr("weights")), intercept=float(field("intercept", r"(\S+)")),
             th={l: float(v) for l, v in re.findall(r'\("(\w+)", (\S+)\)', arr("threshold_by_language"))},
             beta=float(field("beta", r"(\S+)")), window=int(field("window", r"(\d+)")),
             rerank=field("rerank", r'"(\w+)"'), embedding=field("embedding", r'"(\w+)"'),
             sha=field("ce_sha256", r'"(\w+)"'))
    if k["columns"] != L.FULL:
        stop(f"columns {k['columns']} != gm461 FULL {L.FULL}")
    if not (len(k["mean"]) == len(k["sd"]) == len(k["weights"]) == len(L.FULL)):
        stop("constant arrays have the wrong length")
    if sorted(k["th"]) != sorted(LANGS):
        stop(f"thresholds {sorted(k['th'])} != {LANGS}")
    if (k["embedding"], k["rerank"], k["window"]) != ("jina", ce, L.S.K):
        stop(f"stack {k['embedding']}/{k['rerank']}/K{k['window']} != jina/{ce}/K{L.S.K}")
    if k["beta"] != R.SHIPPED_CE[ce]["betas"]["jina"]:
        stop(f"stack beta {k['beta']} != shipped {R.SHIPPED_CE[ce]['betas']['jina']}")
    return k


def floor_languages(ce):
    """nl_verdict.rs' FLOOR_LANGUAGES entry for --ce: shown-row languages whose prose pages keep F4 in production."""
    m = re.search(r"pub\(super\) const FLOOR_LANGUAGES: &\[\(&str, &\[&str\]\)\] =\s*&\[(.*?)\];",
                  VERDICT_RS.read_text(), re.S)
    if m is None:
        stop(f"no FLOOR_LANGUAGES in {VERDICT_RS.relative_to(ROOT)}")
    entries = {stack: re.findall(r'"(\w+)"', langs)
               for stack, langs in re.findall(r'\(\s*"(\w+)"\s*,\s*&\[(.*?)\]\s*\)', m.group(1), re.S)}
    if ce not in entries:
        stop(f"no FLOOR_LANGUAGES entry for {ce} in {VERDICT_RS.relative_to(ROOT)}")
    return entries[ce]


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


def shipped_arm(f4, model_outs, model_floors, f4_floors, floor_keys):
    """The model arm with F4's own outcome (and floors) restored for the queries in floor_keys. as_verdict gives a
    query absent from z no verdict at all (top None), so dropping those keys from z would remove them from the
    arm instead of keeping F4 for them."""
    f4_by = {(o["corpus"], o["id"]): o for o in f4}
    outs = [dict(f4_by[(o["corpus"], o["id"])]) if (o["corpus"], o["id"]) in floor_keys else o for o in model_outs]
    if set(f4_floors) & set(model_floors):
        stop(f"F4 floor keys {sorted(f4_floors)} collide with the model's {sorted(model_floors)}")
    return outs, {**f4_floors, **model_floors}


def misled_deltas(f4v, f4_floors, arm, arm_floors, keep):
    """Criterion 3: paired misled delta per query language, arm vs F4."""
    mo = {o["id"]: o for o in arm}
    c3 = {}
    for l in LANGS:
        d = []
        for o in f4v:
            if not (keep(o) and o["language"] == l and o["positive"] and o["rank"] == 1):
                continue
            cf, cm = R.clears(o, f4_floors), R.clears(mo[o["id"]], arm_floors)
            if cf is None or cm is None:
                continue
            d.append(float(not cm) - float(not cf))
        pt, lo, hi = boot_mean(d, 0.025, 0.975)
        c3[l] = dict(n=len(d), delta_pts=100 * pt, ci95_pts=[100 * lo, 100 * hi],
                     passes=bool(100 * pt <= MISLED_MARGIN + 1e-9))
    return c3


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", type=Path, required=True)
    ap.add_argument("--ce", choices=sorted(X.BETA_PIN), default="qat")
    ap.add_argument("--cache-dir", type=Path)
    ap.add_argument("--side", choices=("fit", "heldout"), required=True)
    ap.add_argument("--out", type=Path)
    a = ap.parse_args()
    heldout = a.side == "heldout"

    k = shipped_constants(a.ce)
    beta = k["beta"]
    cs, sc, flags, sha = G.setup(a.work, a.cache_dir or a.work / X.CACHE_DIR[a.ce], None, a.ce)
    if sha != k["sha"]:
        stop(f"CE sha256 {sha} != stack ce_sha256 {k['sha']}")
    R.SETTINGS["bootstrap_resamples"], R.SETTINGS["bootstrap_seed"] = RESAMPLES, SEED
    floors = SFR.structured_floors()
    rows, _ = L.features(cs, sc, flags, floors, beta)
    pop_of = {r["key"]: r["pop"] for r in rows}
    _, f4 = L.arm_outs(cs, sc, flags, pop_of, beta)

    # ---- shipped z and verdict for every v2 NL row, checked against the parity fixture (no labels) ----
    nl = [r for r in rows if r["pop"] == "NL"]
    z = z_of(k, L.matrix(nl, L.FULL))
    refuse = np.array([z_ < k["th"][r["tlang"]] for z_, r in zip(z, nl)], dtype=bool)
    fx = {(r["corpus"], r["id"]): r for r in json.loads(X.fixture_path(a.ce).read_text())["nl"]}
    if set(fx) != {r["key"] for r in nl}:
        stop(f"fixture NL rows {len(fx)} != features NL rows {len(nl)}")
    zdiff = max(abs(z_ - fx[r["key"]]["z"]) for z_, r in zip(z, nl))
    vmis = [r["id"] for ref, r in zip(refuse, nl) if bool(ref) != fx[r["key"]]["refuse"]]
    if zdiff > 1e-9 or vmis:
        stop(f"shipped z vs fixture: max |dz| {zdiff:.3g}, verdict mismatches {vmis[:10]}")

    # ---- arms (same outcomes, verdict replaced for NL rows) ----
    zmap = {r["key"]: (f"clf:{r['tlang']}", float(z_)) for r, z_ in zip(nl, z)}
    model_outs, model_floors = L.as_verdict(f4, zmap, {f"clf:{l}": t for l, t in k["th"].items()})
    floor_langs = floor_languages(a.ce)
    floor_keys = {r["key"] for r in nl if r["tlang"] in floor_langs}
    shipped_outs, shipped_floors = shipped_arm(f4, model_outs, model_floors, floors, floor_keys)
    side_of = {r["key"]: r["ho"] for r in rows}
    for o in f4:
        if not o["mechanical"] and side_of.get((o["corpus"], o["id"]), o["held_out"]) != o["held_out"]:
            stop(f"{o['id']}: outcome held_out != features side")
    f4v = side_view(f4, heldout)
    arms = {"model": (side_view(model_outs, heldout), model_floors),
            "shipped": (side_view(shipped_outs, heldout), shipped_floors)}

    side_rows = [r for r in nl if r["ho"] == heldout]
    res = dict(side=a.side, ce=a.ce, seed=SEED, resamples=RESAMPLES, beta=beta, ce_sha256=sha, floors=floors,
               thresholds=k["th"], floor_languages=floor_langs,
               fixture_check=dict(rows=len(nl), max_abs_dz=zdiff, verdict_mismatches=0), n_nl_side=len(side_rows),
               n_nl_side_floor_language=sum(r["key"] in floor_keys for r in side_rows))

    # kept right tops per shown-row language (the export's matching rule; FIT must reproduce it)
    zk = dict(zip((r["key"] for r in nl), z))
    kept = {}
    for l in LANGS:
        rl = [r for r in side_rows if r["tlang"] == l and r["right"]]
        kept[l] = dict(right=len(rl), F4=sum(not r["floor"] for r in rl), model=sum(zk[r["key"]] >= k["th"][l] for r in rl))
    res["kept_by_shown_language"] = kept

    keep = R.nl_ho_all
    res["counts"] = {arm: dict(pooled=R.gm434(o, fl, keep), **{l: R.gm434(o, fl, keep, l) for l in LANGS})
                     for arm, (o, fl) in (("F4", (f4v, floors)), *arms.items())}
    decisive = lambda outs: [o for o in outs if o["language"] in DECISIVE_LANGS]
    for name, (o, fl) in arms.items():
        g = Q5.fixed_floors_gates(f4v, o, floors, fl)  # all four query languages (the GM-735 shape), reported
        f4d, od = decisive(f4v), decisive(o)
        dcw = Q5.fixed_floors_gates(f4d, od, floors, fl)["cw"]
        res[name] = dict(pooled_all_languages=dict(dcw=g["cw"], dfa=g["fa"], fa_lang=g["fa_lang"]),
                         criterion2=dict(languages=DECISIVE_LANGS, dcw_pts=100 * dcw[0],
                                         ci90_pts=[100 * dcw[1], 100 * dcw[2]],
                                         upper95_one_sided_pts=100 * dcw[2], passes=bool(dcw[2] < 0)),
                         criterion3_misled=misled_deltas(f4v, floors, o, fl, keep))
    res["differ"] = int(sum((zk[r["key"]] < k["th"][r["tlang"]]) != r["floor"] for r in side_rows))
    res["differ_shipped"] = int(sum((zk[r["key"]] < k["th"][r["tlang"]]) != r["floor"]
                                    for r in side_rows if r["key"] not in floor_keys))
    # the decision reads the shipped arm
    res["criterion2"] = res["shipped"]["criterion2"]
    res["criterion3_misled"] = {l: res["shipped"]["criterion3_misled"][l] for l in DECISIVE_LANGS}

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
