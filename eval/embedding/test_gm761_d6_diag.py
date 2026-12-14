"""Unit tests for gm761_d6_diag.py on synthetic per-query tables (no real data, no GPU, no gm* CLI runs).

Run: python3 -m pytest eval/embedding/test_gm761_d6_diag.py
"""
import sys
from pathlib import Path

import numpy as np
import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gm761_d6_diag as D  # noqa: E402

ALL_FLOORS = {l: 0.45 for l in D.LANGS}


def rec(i, pop="NL", lang="go", pos=True, rank1=False, cos1=0.5, ho=False, clang=None):
    return dict(id=i, ho=ho, pop=pop, lang=lang, clang=clang or lang, pos=pos, rank1=rank1, hit10=rank1,
                rr=1.0 if rank1 else 0.5, cos1=cos1, emb1=rank1, win30=True, top=f"t{i}")


def arm(name, recs, floors=None, beta=40):
    return D.Arm(name, recs, floors or ALL_FLOORS, beta, {})


def random_recs(seed, n_per=12, prefix=""):
    rng = np.random.default_rng(seed)
    out = []
    for pop in D.POPS:
        for l in D.LANGS:
            for k in range(n_per):
                pos = bool(rng.random() < 0.8)
                out.append(rec(f"{prefix}{pop}-{l}-{k:03d}", pop, l, pos, bool(pos and rng.random() < 0.6),
                               float(rng.uniform(0.2, 0.8))))
    return out


# ---- D1 ---------------------------------------------------------------------------------------
def test_d1_held_out_row_raises_before_any_table():
    recs = [rec("a"), rec("b", ho=True), rec("c")]
    with pytest.raises(D.HeldOutLeak):
        D.fit_only(recs)
    with pytest.raises(D.HeldOutLeak):
        arm("X", recs)


def test_d1_fit_rows_pass_through_and_selftest():
    recs = [rec("a"), rec("b")]
    assert D.fit_only(recs) is recs
    assert arm("X", recs).ids == ["a", "b"]
    assert D.d1_selftest() is True


# ---- D3 ---------------------------------------------------------------------------------------
def test_d3_split_identity_on_random_pairs():
    base = arm("J40", random_recs(1))
    cand = arm("F", random_recs(2))
    for pop in D.POPS:
        for cell in D.CELLS:
            out = D.pair_cell(base, cand, pop, cell, 40, D.SEED, None)
            assert out["d3_max_abs_diff"] <= 1e-12
            d = out["delta"]
            assert d["rank_term"]["point"] + d["verdict_term"]["point"] == pytest.approx(d["cw_pos"]["point"], abs=1e-12)


def test_d3_split_terms_toy_value():
    sb = {"top1": np.array([0.5]), "s": np.array([0.4])}
    sc = {"top1": np.array([0.75]), "s": np.array([0.2])}
    rt, vt = D.split_terms(sb, sc)
    assert rt[0] == pytest.approx(-0.25 * 0.3)
    assert vt[0] == pytest.approx(-0.2 * (0.5 + 0.25) / 2)
    cw = (1 - 0.75) * 0.2 - (1 - 0.5) * 0.4
    assert rt[0] + vt[0] == pytest.approx(cw, abs=1e-12)


# ---- sweep / Feas_L ---------------------------------------------------------------------------
def sweep_toy():
    """go only. NL non-rank-1 positives cos1 .305/.405/.505/.605; NAME rank-1 positives cos1 .305/.555.
    Base floor go 0.45. CW pos(f) = #(cos1 >= f)/4 vs base 0.5; misled(f) = share(cos1 < f) vs base 0.5."""
    def rows():
        r = [rec(f"nl{i}", "NL", "go", True, False, c) for i, c in enumerate((0.305, 0.405, 0.505, 0.605))]
        r += [rec(f"nm{i}", "NAME", "go", True, True, c) for i, c in enumerate((0.305, 0.555))]
        return r
    base = arm("J40", rows(), dict(ALL_FLOORS, go=0.45))
    cand = arm("F", rows(), dict(ALL_FLOORS, go=0.40))
    return D.Paired(base, cand), dict(ALL_FLOORS, go=0.40)


def test_sweep_grid_is_020_to_080_step_001():
    assert D.SWEEP[0] == 0.2 and D.SWEEP[-1] == 0.8 and len(D.SWEEP) == 61


def test_sweep_feasible_set_matches_hand_computation():
    pp, floors = sweep_toy()
    res = D.sweep(pp, floors)["go"]
    assert res["feasible"] == [round(0.41 + 0.01 * i, 2) for i in range(15)]  # 0.41 .. 0.55
    pts = {p["floor"]: p for p in res["points"]}
    assert pts[0.40]["R2/go"] == pytest.approx(0.25)
    assert pts[0.41]["R2/go"] == pytest.approx(0.0)
    assert pts[0.55]["R5/go"] == pytest.approx(0.0)
    assert pts[0.56]["R5/go"] == pytest.approx(0.5)
    assert pts[0.51]["R2/go"] == pytest.approx(-0.25)


# ---- rule 3.5 ---------------------------------------------------------------------------------
def test_refit_takes_largest_floor_and_keeps_ties():
    pp, floors = sweep_toy()
    out = D.refit(pp, floors)
    assert out["go"] == 0.55  # misled == J40's 0.5 at 0.55 (tie keeps the larger floor); 0.56 gives 1.0
    for l in ("python", "rust", "typescript"):
        assert out[l] == floors[l]  # no rank-1 name positive: floor kept


def test_refit_mask_restricts_the_fitting_rows():
    pp, floors = sweep_toy()
    only_low = np.array([i.startswith("nl") or i == "nm0" for i in pp.base.ids])[pp.bi]
    # only the 0.305 name row is fitted: J40 misled 1.0 there, so every grid floor qualifies
    assert D.refit(pp, floors, only_low)["go"] == 1.0


def test_refit_raises_when_no_floor_reaches_target():
    # cos1 < 0 is below every grid floor, so the candidate is misled at all of them; J40's floor -1 never refuses
    b = arm("J40", [rec("n0", "NAME", "go", True, True, -0.5)], dict(ALL_FLOORS, go=-1.0))
    c = arm("F", [rec("n0", "NAME", "go", True, True, -0.5)], dict(ALL_FLOORS, go=0.4))
    with pytest.raises(D.ControlFailed):
        D.refit(D.Paired(b, c), c.floors)


# ---- folds ------------------------------------------------------------------------------------
def fold_pp():
    return D.Paired(arm("J40", random_recs(3, 23)), arm("F", random_recs(4, 23)))


def test_folds_deterministic_for_seed_761_and_seed_dependent():
    pp = fold_pp()
    a, b = D.fold_of(pp), D.fold_of(pp, D.SEED)
    assert D.SEED == 761 and D.FOLDS == 5
    assert np.array_equal(a, b)
    assert not np.array_equal(a, D.fold_of(pp, 762))


def test_folds_stratified_by_population_and_language():
    pp = fold_pp()
    fold = D.fold_of(pp)
    assert set(fold.tolist()) == set(range(5))
    for pop in D.POPS:
        for l in D.LANGS:
            sel = (pp.pop == pop) & (pp.lang == l)
            counts = np.bincount(fold[sel], minlength=5)
            assert counts.sum() == 23 and counts.max() - counts.min() <= 1


def test_oof_verdict_comes_from_other_folds_only():
    pp = fold_pp()
    view, fits, fold = D.oof(pp, ALL_FLOORS)
    assert len(fits) == 5 and view.fixed_below is not None
    f = 2
    expect = pp.cand.below(fits[f])[pp.ci][fold == f]
    assert np.array_equal(view.fixed_below[pp.ci][fold == f], expect)


# ---- D7 ---------------------------------------------------------------------------------------
def d7_toy(leak):
    rng = np.random.default_rng(5)
    out = []
    for pop in D.POPS:
        for l in D.LANGS:
            for k in range(40):
                r1 = bool(rng.random() < 0.5)
                cos = (0.7 if r1 else 0.3) + rng.uniform(-0.05, 0.05) if leak else rng.uniform(0.2, 0.8)
                out.append(rec(f"{pop}-{l}-{k}", pop, l, True, r1, float(cos)))
    return arm("F", out)


def test_d7_exchangeable_labels_cover_half():
    r = D.d7_shuffle(d7_toy(False), 200, D.SEED)
    assert r["ci_ok"] and r["mean_ok"] and r["ok"]


def test_d7_shuffle_removes_a_planted_label_leak():
    leaky = d7_toy(True)
    idx = np.arange(len(leaky.ids))
    raw = D.cell_stats(leaky, idx, leaky.below(), np.ones((1, len(idx))))["auc_pos"][0]
    assert raw > 0.95  # the toy really separates the real labels
    r = D.d7_shuffle(leaky, 200, D.SEED)
    assert abs(r["point"] - 0.5) < 0.1 and r["ok"]


# ---- helpers the tests above lean on ----------------------------------------------------------
def test_wauc_ties_and_empty_class():
    score = np.array([0.9, 0.5, 0.5, 0.1])
    right, wrong = np.array([1, 1, 0, 0], bool), np.array([0, 0, 1, 1], bool)
    assert D.wauc(np.ones((1, 4)), score, right, wrong)[0] == pytest.approx(3.5 / 4)
    assert np.isnan(D.wauc(np.ones((1, 4)), score, right, np.zeros(4, bool))[0])


def test_cre_floors_parsed_from_source(tmp_path):
    p = tmp_path / "variant.rs"
    p.write_text("const CRE_FLOORS: Floors = Floors { go: 0.38, python: 0.50, rust: 0.44, typescript: 0.48,"
                 " default: 0.40 };\nconst OTHER: Floors = Floors { go: 0.9 };")
    assert D.cre_floors(p) == ({"go": 0.38, "python": 0.50, "rust": 0.44, "typescript": 0.48}, 0.40)


def test_oof_fit_of_each_fold_excludes_that_fold():
    pp = fold_pp()
    _, fits, fold = D.oof(pp, ALL_FLOORS)
    for f in range(5):
        assert fits[f] == D.refit(pp, ALL_FLOORS, fold != f)
    full = D.refit(pp, ALL_FLOORS)
    assert any(fit != full for fit in fits)


def test_d7_reports_not_ok_when_the_labels_are_not_shuffled(monkeypatch):
    class Identity:
        def __init__(self, g):
            self.g = g

        def permutation(self, n):
            return np.arange(n)

        def __getattr__(self, k):
            return getattr(self.g, k)

    real = np.random.default_rng
    monkeypatch.setattr(D.np.random, "default_rng", lambda s: Identity(real(s)))
    r = D.d7_shuffle(d7_toy(True), 200, D.SEED)
    assert r["point"] > 0.95 and not r["ci_ok"] and not r["ok"]
