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


def test_refit_margin_zero_is_the_round_2_floors_and_margin_lowers_the_floor():
    pp, floors = sweep_toy()
    base = D.refit(pp, floors)
    assert D.refit(pp, floors, margin=0.0) == base and base["go"] == 0.55
    info = {}
    out = D.refit(pp, floors, margin=0.015, info=info)
    # J40 misled 0.5 on go; target 0.485 admits only a floor with no misled row: cos1 .305 is not below 0.30
    assert out["go"] == 0.30
    assert out["go"] <= base["go"]
    assert all(out[l] == floors[l] for l in D.LANGS if l != "go")
    assert info["go"]["clamped"] is False and info["go"]["target"] == pytest.approx(0.485)
    assert set(info) == {"go"}  # only languages with rank-1 name positives are fitted
    cand_below = pp.cand.below(dict(floors, go=out["go"]))[pp.ci]
    mk = (pp.pop == "NAME") & (pp.lang == "go")
    assert D.misled_of(pp.cand, pp.ci, cand_below, mk) <= 0.5 - 0.015 + D.EPS


def test_refit_clamps_the_target_at_zero_when_the_margin_exceeds_j40_misled():
    pp, floors = sweep_toy()
    info = {}
    out = D.refit(pp, floors, margin=0.6, info=info)  # 0.5 - 0.6 < 0
    assert info["go"] == {"target": 0.0, "clamped": True}
    assert out["go"] == 0.30  # largest floor with no misled row; no ControlFailed
    again = {}
    assert D.refit(pp, floors, margin=0.5, info=again)["go"] == 0.30  # exactly 0: not below zero
    assert again["go"] == {"target": 0.0, "clamped": False}


def test_oof_passes_the_margin_to_every_fold_fit_and_records_each_fold():
    pp = fold_pp()
    infos = []
    _, fits, fold = D.oof(pp, ALL_FLOORS, margin=0.02, infos=infos)
    assert len(infos) == D.FOLDS
    for f in range(D.FOLDS):
        want_info = {}
        assert fits[f] == D.refit(pp, ALL_FLOORS, fold != f, 0.02, want_info)
        assert infos[f] == want_info
    _, fits0, _ = D.oof(pp, ALL_FLOORS)
    assert fits0 == D.oof(pp, ALL_FLOORS, margin=0.0)[1]
    assert any(a != b for a, b in zip(fits, fits0)) and all(a[l] <= b[l] for a, b in zip(fits, fits0) for l in D.LANGS)


def test_d5_refits_j40_against_itself_without_the_margin():
    import ast
    tree = ast.parse(Path(D.__file__).read_text())
    [main] = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "main"]
    calls = [c for c in ast.walk(main) if isinstance(c, ast.Call) and isinstance(c.func, ast.Name) and c.func.id == "refit"
             and c.args and isinstance(c.args[0], ast.Name) and c.args[0].id == "pp_self"]
    assert len(calls) == 1
    assert len(calls[0].args) == 2 and calls[0].keywords == []
    # why it must stay at m = 0: with a margin the self refit would move the floors
    j40 = arm("J40", [rec("a", "NAME", "go", True, True, 0.305), rec("b", "NAME", "go", True, True, 0.555)],
              dict(ALL_FLOORS, go=0.45))
    pp = D.Paired(j40, j40)
    assert pp.deltas(j40.below(D.refit(pp, j40.floors))[pp.ci])["R5/go"] == 0
    assert pp.deltas(j40.below(D.refit(pp, j40.floors, margin=0.015))[pp.ci])["R5/go"] < 0


def test_misled_margin_argument_is_in_points_default_none_and_negative_is_refused(capsys):
    assert args().misled_margin is None and args().cm_json is None
    assert args("--misled-margin", "1.5").misled_margin == 1.5
    assert args("--misled-margin", "0").misled_margin == 0.0
    assert args("--cm-json", "x/cm.json").cm_json == Path("x/cm.json")
    assert "--misled-margin must be >= 0" in refuses(capsys, "--misled-margin", "-0.1")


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


# ---- round 2: arms N, Nq, S and round_gates (design 7 and 12, behaviour 9 and 10) ------------------
import copy  # noqa: E402

D6_VIEWS = ("N-refit-insample", "N-oof", "Nq-refit-insample", "Nq-oof")
CELLS = ["R1", "R3", "R5/pooled"] + [f"R2/{l}" for l in D.LANGS] + [f"R5/{l}" for l in D.LANGS]


def delta(point=0.0, lo=None, hi=None):
    return {"point": point, "lo": point - 0.01 if lo is None else lo, "hi": point + 0.01 if hi is None else hi}


def passing():
    """A finished result on which every gate G0-G4 passes, with margin."""
    res = {"controls": {k: {"ok": True} for k in ("D1", "D2", "D3", "D4", "D5", "D7", "gm452_run_agrees")},
           "gates": {v: {c: dict(ok=True, value=0.0, bound=0.02) for c in CELLS} for v in D6_VIEWS},
           "pairs_N_vs_F": {"NL/pooled": {"delta": {"r10": delta(0.0, lo=0.0)}}},
           "pairs_B_vs_F": {}, "pairs_S_vs_B": {}}
    res["controls"]["D6"] = {"ok": True, "shown_top_differs": {"F vs J40": 5, "N vs F": 3, "Nq vs N": 2}}
    for l in D.LANGS:
        res["pairs_N_vs_F"][f"NL/{l}"] = {"delta": {"r10": delta(0.0)}}
    for l in D.G3_LANGS:
        res["pairs_N_vs_F"][f"NAME/{l}"] = {"delta": {"top1": delta(0.06, lo=0.02)}}
        res["pairs_B_vs_F"][f"NAME/{l}"] = {"delta": {"top1": delta(0.08)}}
    for pop in D.POPS:
        res["pairs_S_vs_B"][f"{pop}/pooled"] = {"delta": {"top1": delta(-0.01, lo=-0.03)}}
    return res


def gate(res):
    return D.round_gates(res)


def mutated(fn):
    res = passing()
    fn(res)
    return gate(res)


def test_round_gates_exit_0_when_every_gate_passes():
    g = gate(passing())
    assert (g["exit"], g["failing"]) == (0, [])
    assert g["verdict"].startswith("pass")
    assert {"G0/D1", "G0/D6/N vs F", "G0/D6/Nq vs N", "G2/pooled", "G3/go", "G3/rust", "G4/NL", "G4/NAME",
            "G1/N-oof/R2/go", "G1/Nq-refit-insample/R5/pooled"} <= set(g["items"])
    assert len([k for k in g["items"] if k.startswith("G1/")]) == 4 * len(CELLS)


@pytest.mark.parametrize("view", D6_VIEWS)
@pytest.mark.parametrize("cell", ["R2/go", "R5/go"])
def test_round_gates_exit_3_when_only_go_cells_of_g1_fail(view, cell):
    g = mutated(lambda r: r["gates"][view][cell].update(ok=False))
    assert (g["exit"], g["failing"]) == (3, [f"G1/{view}/{cell}"])
    assert "go-only" in g["verdict"]


def test_round_gates_exit_3_when_only_g3_go_fails_or_go_cells_and_g3_go_fail_together():
    g = mutated(lambda r: r["pairs_N_vs_F"]["NAME/go"]["delta"]["top1"].update(lo=0.0))
    assert (g["exit"], g["failing"]) == (3, ["G3/go"])

    def both(r):
        r["gates"]["N-oof"]["R5/go"]["ok"] = False
        r["gates"]["Nq-oof"]["R2/go"]["ok"] = False
        r["pairs_N_vs_F"]["NAME/go"]["delta"]["top1"].update(point=0.0, lo=-0.1)
    g = mutated(both)
    assert g["exit"] == 3 and g["failing"] == ["G1/N-oof/R5/go", "G1/Nq-oof/R2/go", "G3/go"]


@pytest.mark.parametrize("view,cell", [("N-oof", "R2/python"), ("N-oof", "R5/rust"), ("Nq-refit-insample", "R1"),
                                       ("N-refit-insample", "R3"), ("Nq-oof", "R5/pooled"), ("N-oof", "R5/typescript")])
def test_round_gates_exit_1_when_a_non_go_g1_cell_fails(view, cell):
    g = mutated(lambda r: r["gates"][view][cell].update(ok=False))
    assert (g["exit"], g["failing"]) == (1, [f"G1/{view}/{cell}"])
    assert "fail" in g["verdict"]


def test_round_gates_exit_1_when_a_go_cell_fails_together_with_anything_else():
    def go_plus_g2(r):
        r["gates"]["N-oof"]["R2/go"]["ok"] = False
        r["pairs_N_vs_F"]["NL/pooled"]["delta"]["r10"]["lo"] = -0.02
    g = mutated(go_plus_g2)
    assert g["exit"] == 1 and set(g["failing"]) == {"G1/N-oof/R2/go", "G2/pooled"}


def test_round_gates_a_missing_view_fails_g1_and_is_not_a_go_only_failure():
    g = mutated(lambda r: r["gates"].pop("Nq-oof"))
    assert (g["exit"], g["failing"]) == (1, ["G1/Nq-oof"])
    assert g["items"]["G1/Nq-oof"]["why"] == "missing"


@pytest.mark.parametrize("lo,ok", [(-0.01, True), (-0.0100001, False), (0.0, True)])
def test_round_gates_g2_pooled_bound_is_a_lower_bound_of_minus_one_point(lo, ok):
    g = mutated(lambda r: r["pairs_N_vs_F"]["NL/pooled"]["delta"]["r10"].update(lo=lo))
    assert g["items"]["G2/pooled"]["ok"] is ok
    assert g["exit"] == (0 if ok else 1)


@pytest.mark.parametrize("point,ok", [(-0.02, True), (-0.0200001, False)])
def test_round_gates_g2_each_language_is_a_point_bound_of_minus_two_points(point, ok):
    for lang in D.LANGS:
        g = mutated(lambda r: r["pairs_N_vs_F"][f"NL/{lang}"]["delta"]["r10"].update(point=point))
        assert g["items"][f"G2/{lang}"]["ok"] is ok and g["exit"] == (0 if ok else 1), lang


def test_round_gates_g2_missing_cells_fail():
    g = mutated(lambda r: r["pairs_N_vs_F"].pop("NL/rust"))
    assert g["items"]["G2/rust"]["ok"] is False and g["exit"] == 1


def test_round_gates_g3_bar_is_half_of_b_minus_f_read_from_the_run_not_typed():
    # B - F is +8 points: the bar is +4; N at 3.9 fails, at 4.0 passes
    g = mutated(lambda r: r["pairs_N_vs_F"]["NAME/rust"]["delta"]["top1"].update(point=0.039))
    assert g["items"]["G3/rust"]["ok"] is False and g["items"]["G3/rust"]["bar"] == pytest.approx(0.04)
    g = mutated(lambda r: r["pairs_N_vs_F"]["NAME/rust"]["delta"]["top1"].update(point=0.04))
    assert g["items"]["G3/rust"]["ok"] is True

    def b_larger(r):
        r["pairs_B_vs_F"]["NAME/go"]["delta"]["top1"].update(point=0.20)
    g = mutated(b_larger)  # N's +6 points no longer reaches half of +20
    assert g["items"]["G3/go"]["bar"] == pytest.approx(0.10) and g["items"]["G3/go"]["ok"] is False
    assert g["exit"] == 3

    def b_smaller(r):
        r["pairs_B_vs_F"]["NAME/go"]["delta"]["top1"].update(point=0.02)
        r["pairs_N_vs_F"]["NAME/go"]["delta"]["top1"].update(point=0.01, lo=0.001)
    assert mutated(b_smaller)["items"]["G3/go"]["ok"] is True


def test_round_gates_g3_needs_a_positive_lower_bound_and_the_run_b_vs_f_cell():
    g = mutated(lambda r: r["pairs_N_vs_F"]["NAME/rust"]["delta"]["top1"].update(lo=0.0))
    assert g["items"]["G3/rust"]["ok"] is False and g["exit"] == 1  # a rust failure is not go-only
    g = mutated(lambda r: r.update(pairs_B_vs_F={}))
    assert {k for k in g["failing"]} == {"G3/go", "G3/rust"} and g["exit"] == 1


@pytest.mark.parametrize("lo,ok", [(0.0, True), (-0.04, True), (1e-9, False)])
def test_round_gates_g4_the_shuffled_control_lower_bound_must_not_be_above_zero(lo, ok):
    for pop in D.POPS:
        g = mutated(lambda r: r["pairs_S_vs_B"][f"{pop}/pooled"]["delta"]["top1"].update(lo=lo))
        assert g["items"][f"G4/{pop}"]["ok"] is ok and g["exit"] == (0 if ok else 1)


def test_round_gates_g4_without_the_s_arm_fails():
    g = mutated(lambda r: r.update(pairs_S_vs_B={}))
    assert g["failing"] == ["G4/NAME", "G4/NL"] and g["exit"] == 1


def test_round_gates_g0_every_control_and_the_two_new_d6_cells_must_pass():
    for k in ("D1", "D2", "D3", "D4", "D5", "D6", "D7", "gm452_run_agrees"):
        g = mutated(lambda r: r["controls"][k].update(ok=False))
        assert g["failing"] == [f"G0/{k}"] and g["exit"] == 1, k
        g = mutated(lambda r: r["controls"].pop(k))
        want = ["G0/D6", "G0/D6/N vs F", "G0/D6/Nq vs N"] if k == "D6" else [f"G0/{k}"]
        assert g["failing"] == want, k
    g = mutated(lambda r: r["controls"]["D4"].update(ok=None, skipped="arm F not run"))
    assert g["failing"] == ["G0/D4"]  # a skipped control is not a pass
    for cell in ("N vs F", "Nq vs N"):
        g = mutated(lambda r: r["controls"]["D6"]["shown_top_differs"].update({cell: 0}))
        assert g["failing"] == [f"G0/D6/{cell}"] and g["exit"] == 1
        g = mutated(lambda r: r["controls"]["D6"]["shown_top_differs"].pop(cell))
        assert g["failing"] == [f"G0/D6/{cell}"]


def test_round_gates_an_empty_result_fails_everything_with_exit_1():
    g = gate({})
    assert g["exit"] == 1 and all(not v["ok"] for v in g["items"].values())
    assert {"G2/pooled", "G3/go", "G4/NL", "G1/N-oof"} <= set(g["failing"])


def test_round_gates_does_not_change_its_input():
    res = passing()
    before = copy.deepcopy(res)
    gate(res)
    assert res == before


# ---- arms and arguments ------------------------------------------------------------------------
def args(*extra):
    return D.parse_args(["--work", "w", "--out-dir", "o"] + list(extra))


def refuses(capsys, *extra):
    with pytest.raises(SystemExit) as e:
        args(*extra)
    assert e.value.code == 2
    return capsys.readouterr().err


def test_the_candidate_arms_run_on_the_candidate_run_with_the_fit_beta_and_name_fit_floors():
    assert D.ARMS["N"] == dict(run="cand", ce="l6", beta="fit", floors="name_fit")
    assert D.ARMS["Nq"] == dict(run="cand", ce="qat", beta="fit", floors="name_fit")
    assert D.ARMS["S"] == dict(run="shuf", ce="l6", beta="fit", floors="name_fit")
    assert D.ROUND_ARMS == ("N", "Nq") and {"N", "Nq"} <= set(D.REFIT_ARMS) and "S" not in D.REFIT_ARMS
    assert D.RUNS["cand"] is None and D.RUNS["shuf"] is None  # set from --cand-run / --shuf-run


def test_default_arms_add_n_and_nq_with_a_cand_run_and_s_with_a_shuf_run():
    assert args().arms == list(D.BASE_ARMS)
    assert args("--cand-run", "runs/c").arms == list(D.BASE_ARMS) + ["N", "Nq"]
    assert args("--cand-run", "runs/c", "--shuf-run", "runs/s").arms == list(D.BASE_ARMS) + ["N", "Nq", "S"]
    a = args("--cand-run", "runs/c", "--shuf-run", "runs/s", "--arms", "J40,F,B,N,S")
    assert a.arms == ["J40", "F", "B", "N", "S"]
    assert a.cand_l6_cache_dir == Path("w") / "rerank_cache_gm761r2_l6"
    assert a.cand_qat_cache_dir == Path("w") / "rerank_cache_gm761r2_qat"
    assert a.shuf_l6_cache_dir == Path("w") / "rerank_cache_gm761r2_shuf_l6"


def test_arm_combinations_that_would_make_a_gate_unreadable_are_refused(capsys):
    assert "need --cand-run" in refuses(capsys, "--arms", "J40,F,B,N")
    assert "S needs --shuf-run" in refuses(capsys, "--arms", "J40,B,S")
    assert "S needs B" in refuses(capsys, "--arms", "J40,S", "--shuf-run", "s")
    assert "need F and B" in refuses(capsys, "--arms", "J40,F,N", "--cand-run", "c")
    assert "need F and B" in refuses(capsys, "--arms", "J40,B,N", "--cand-run", "c")
    assert "Nq needs N" in refuses(capsys, "--arms", "J40,F,B,Nq", "--cand-run", "c")
    assert "must include J40" in refuses(capsys, "--arms", "F,B")
    assert "unknown" in refuses(capsys, "--arms", "J40,Z")


def test_d1_still_raises_for_a_held_out_row_in_the_new_arms():
    clean = [rec("a"), rec("b")]
    for name in ("N", "Nq", "S"):
        assert arm(name, clean).ids == ["a", "b"]
        with pytest.raises(D.HeldOutLeak):
            arm(name, clean + [rec("c", ho=True)])


def test_n_and_nq_build_pair_gate_refit_and_oof_on_a_toy_like_f():
    j40 = arm("J40", random_recs(1))
    for name in ("N", "Nq"):
        cand = arm(name, random_recs(2))
        pp = D.Paired(j40, cand)
        full = D.refit(pp, cand.floors)
        oarm, fits, fold = D.oof(pp, cand.floors, D.SEED)
        assert set(full) == set(D.LANGS) and len(fits) == D.FOLDS
        for view in (cand.view(f"{name}-refit", floors=full), oarm):
            pr = D.pair(j40, view, 60, D.SEED)
            g = D.gates(pr)
            assert {"R1", "R3", "R5/pooled", "R2/go", "R5/go"} <= set(g)
            assert all(isinstance(v["ok"], bool) for v in g.values())


def test_top_differ_counts_the_queries_where_two_arms_show_a_different_top():
    a = arm("F", [rec("a"), rec("b"), rec("c")])
    b = arm("N", [rec("a"), rec("b"), rec("c")])
    assert D.top_differ(a, b) == 0
    recs = [rec("a"), rec("b"), rec("c")]
    recs[1]["top"] = "other"
    assert D.top_differ(a, arm("N", recs)) == 1


# ---- round 3: C-M and S-lam gates, margin record -----------------------------------------------------
def cm_ok(**over):
    c = {"cm": {"pass": True}, "slam": {"pass": True}, "pass": True}
    c.update(over)
    return c


def test_round_gates_without_cm_and_margin_is_round_2s_output():
    res = passing()
    g = D.round_gates(res)
    assert g == D.round_gates(res, None, None)
    assert "G0/C-M" not in g["items"] and "G0/S-lam" not in g["items"]
    assert "misledMargin" not in g and "targetClamped" not in g


def test_round_gates_a_passing_cm_adds_two_passing_items():
    g = D.round_gates(passing(), cm_ok())
    assert (g["exit"], g["failing"]) == (0, [])
    assert g["items"]["G0/C-M"]["ok"] is True and g["items"]["G0/S-lam"]["ok"] is True


@pytest.mark.parametrize("cm,failing", [
    ({}, ["G0/C-M", "G0/S-lam"]),
    (cm_ok(cm={"pass": False}), ["G0/C-M"]),
    (cm_ok(slam={"pass": False}), ["G0/S-lam"]),
    (cm_ok(cm={"pass": "true"}), ["G0/C-M"]),
    (cm_ok(cm={"pass": 1}), ["G0/C-M"]),
    (cm_ok(slam={}), ["G0/S-lam"]),
    (cm_ok(cm=None), ["G0/C-M"]),
])
def test_round_gates_a_missing_or_failing_cm_part_fails_its_gate_with_exit_1(cm, failing):
    g = D.round_gates(passing(), cm)
    assert g["failing"] == failing and g["exit"] == 1


def test_round_gates_an_absent_cm_part_says_why_and_a_failing_one_does_not():
    g = D.round_gates(passing(), {})
    assert g["items"]["G0/C-M"]["why"] == "missing" and g["items"]["G0/S-lam"]["why"] == "missing"
    assert "why" not in D.round_gates(passing(), cm_ok(cm={"pass": False}))["items"]["G0/C-M"]


def test_round_gates_a_cm_failure_is_not_a_go_only_failure():
    res = passing()
    res["gates"]["N-oof"]["R2/go"]["ok"] = False
    assert D.round_gates(res, cm_ok())["exit"] == 3
    assert D.round_gates(res, cm_ok(cm={"pass": False}))["exit"] == 1


def test_round_gates_records_the_misled_margin_and_the_clamp_per_arm():
    res = passing()
    res["refit"] = {"N": {"targetClamped": {"insample": {"go": True}, "folds": [{"go": False}]}}, "Nq": {}}
    g = D.round_gates(res, cm_ok(), 1.5)
    assert g["misledMargin"] == 1.5
    assert g["targetClamped"] == {"N": {"insample": {"go": True}, "folds": [{"go": False}]}, "Nq": None}
    assert D.round_gates(res, None, 0.0)["misledMargin"] == 0.0  # recorded for 0 too; only None omits it
