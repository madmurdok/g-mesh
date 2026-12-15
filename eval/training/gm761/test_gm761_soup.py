"""Tests of soup.py (docs/design/GM-761-round3.md section 8): the pure parts (mix_state, check_sha, sources,
select, mix_position) on toy state dicts, and the mix and cm commands against a fake Env that stands in for the
gm730 modules (no model, no ONNX, no network).

Run: python -m pytest eval/training/gm761/test_gm761_soup.py
"""
import hashlib
import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

torch = pytest.importorskip("torch")
safetensors_torch = pytest.importorskip("safetensors.torch")

sys.path.insert(0, str(Path(__file__).resolve().parent))
import soup as S  # noqa: E402


def toy(seed, dtype=torch.float32):
    g = torch.Generator().manual_seed(seed)
    return {"a.weight": torch.randn(3, 4, generator=g).to(dtype), "b.bias": torch.randn(5, generator=g).to(dtype),
            "c.scale": torch.randn(2, 2, generator=g).to(dtype)}


def raw(t):
    return t.contiguous().view(torch.uint8).flatten().tolist()


def psha(sd):
    h = hashlib.sha256()
    for k in sorted(sd):
        h.update(k.encode())
        h.update(bytes(raw(sd[k])))
    return h.hexdigest()


# ---- mix_state ---------------------------------------------------------------------------------------
def test_mix_endpoints_are_bit_identical_copies_with_equal_params_sha():
    f, n = toy(1), toy(2)
    f["a.weight"][0, 0] = -0.0
    n["b.bias"][0] = -0.0
    m0, m1 = S.mix_state(f, n, 0.0), S.mix_state(f, n, 1.0)
    for k in f:
        assert raw(m0[k]) == raw(f[k]) and raw(m1[k]) == raw(n[k])
        assert m0[k].data_ptr() != f[k].data_ptr() and m1[k].data_ptr() != n[k].data_ptr()
    assert psha(m0) == psha(f) and psha(m1) == psha(n)
    assert torch.signbit(m0["a.weight"][0, 0])  # -0.0 kept


def test_mix_half_is_the_elementwise_mean_in_f_dtype():
    f, n = toy(1), toy(2)
    m = S.mix_state(f, n, 0.5)
    for k in f:
        assert torch.allclose(m[k], 0.5 * f[k] + 0.5 * n[k], atol=1e-7)
    f16, n16 = toy(1, torch.float16), toy(2, torch.float16)
    m16 = S.mix_state(f16, n16, 0.5)
    for k in f16:
        assert m16[k].dtype == torch.float16
        assert torch.equal(m16[k], (0.5 * f16[k].float() + 0.5 * n16[k].float()).to(torch.float16))


def test_mix_follows_lam_off_the_midpoint():
    f, n = toy(1), toy(2)
    m = S.mix_state(f, n, 0.25)
    for k in f:
        assert torch.allclose(m[k], 0.75 * f[k] + 0.25 * n[k], atol=1e-6)
        assert not torch.allclose(m[k], 0.5 * f[k] + 0.5 * n[k], atol=1e-3)
    assert S.mix_position(f, n, m) == pytest.approx(0.25, abs=1e-6)


def test_mix_does_not_change_its_inputs():
    f, n = toy(1), toy(2)
    f0, n0 = {k: v.clone() for k, v in f.items()}, {k: v.clone() for k, v in n.items()}
    S.mix_state(f, n, 0.3)
    assert all(torch.equal(f[k], f0[k]) and torch.equal(n[k], n0[k]) for k in f)


def test_mix_raises_on_different_key_sets():
    f, n = toy(1), toy(2)
    del n["c.scale"]
    with pytest.raises(ValueError, match="keys"):
        S.mix_state(f, n, 0.5)
    n["other"] = torch.zeros(1)
    with pytest.raises(ValueError):
        S.mix_state(f, n, 0.0)


@pytest.mark.parametrize("lam", [0.0, 0.5, 1.0])
def test_mix_raises_on_a_shape_mismatch_before_mixing(lam):
    f, n = toy(1), toy(2)
    n["b.bias"] = torch.zeros(6)
    with pytest.raises(ValueError, match=r"shape.*b\.bias"):
        S.mix_state(f, n, lam)


@pytest.mark.parametrize("lam", [-0.01, 1.01, 2.0])
def test_mix_raises_on_lam_outside_0_1(lam):
    with pytest.raises(ValueError, match="outside"):
        S.mix_state(toy(1), toy(2), lam)


# ---- check_sha, sources ------------------------------------------------------------------------------
def test_check_sha_raises_naming_the_label_and_both_shas_and_passes_on_equal():
    S.check_sha("F", "aa", "aa")
    with pytest.raises(ValueError, match="F: params sha256 aa != recorded bb"):
        S.check_sha("F", "aa", "bb")


def test_sources_reads_each_sha_from_its_own_file(tmp_path):
    f, n = tmp_path / "f", tmp_path / "n"
    for run, step, name, body in ((f, "final", "train.json", {"bestParamsSha256": "sha-F"}),
                                  (f, "shuffled", "export.json", {"weights": {"paramsSha256": "sha-SF"}}),
                                  (n, "final", "export.json", {"weights": {"paramsSha256": "sha-N"}}),
                                  (n, "shuffled", "export.json", {"weights": {"paramsSha256": "sha-SN"}})):
        d = run / "out" / step
        d.mkdir(parents=True, exist_ok=True)
        (d / name).write_text(json.dumps(body))
    # decoys: the files a wrong reader would take
    (n / "out/final/train.json").write_text(json.dumps({"bestParamsSha256": "decoy"}))
    (f / "out/final/export.json").write_text(json.dumps({"weights": {"paramsSha256": "decoy"}}))
    src = S.sources(f, n)
    assert {k: v[1] for k, v in src.items()} == {"F": "sha-F", "N": "sha-N", "SF": "sha-SF", "SN": "sha-SN"}
    assert src["F"][0] == f / "out/final/weights/model.safetensors"
    assert src["SN"][0] == n / "out/shuffled/weights/model.safetensors"


# ---- select ------------------------------------------------------------------------------------------
def dev(**rows):
    return {"lams": {k: {"mrr": m, "nameMrr": nm} for k, (m, nm) in rows.items()}}


def test_select_picks_the_largest_eligible_lam():
    rows, chosen = S.select(dev(**{"0.5": (0.60, 0.30), "0.6": (0.59, 0.28), "0.7": (0.58, 0.20), "0.8": (0.55, 0.40)}),
                            0.56, 0.25)
    assert chosen == 0.6 and [r["eligible"] for r in rows] == [True, True, False, False]
    assert [r["lam"] for r in rows] == [0.5, 0.6, 0.7, 0.8]


def test_select_lam_order_is_numeric_not_textual():
    _, chosen = S.select(dev(**{"0.5": (0.6, 0.3), "0.10": (0.6, 0.3), "0.9": (0.6, 0.3)}), 0.5, 0.2)
    assert chosen == 0.9


def test_select_nl_equal_to_f_is_eligible_and_below_is_not():
    _, chosen = S.select(dev(**{"0.5": (0.57, 0.3)}), 0.57, 0.2)
    assert chosen == 0.5
    _, chosen = S.select(dev(**{"0.5": (0.5699999, 0.3)}), 0.57, 0.2)
    assert chosen is None


def test_select_name_mrr_equal_to_f_is_not_eligible():
    _, chosen = S.select(dev(**{"0.5": (0.6, 0.25)}), 0.5, 0.25)
    assert chosen is None
    _, chosen = S.select(dev(**{"0.5": (0.6, 0.2500001)}), 0.5, 0.25)
    assert chosen == 0.5


def sel_args(tmp_path, dev_rows, f_mrr=0.5, f_name=0.2, **kw):
    d = tmp_path / "dev.json"
    d.write_text(json.dumps(dev_rows))
    return SimpleNamespace(dev_json=d, f_mrr=f_mrr, f_name_mrr=f_name, out=tmp_path / "sel.json", repro_lam=0.5,
                           repro_mrr=kw.get("repro_mrr"), repro_tol=kw.get("repro_tol", 0.0005))


def test_cmd_select_writes_the_record_and_exits_0_when_a_lam_is_chosen(tmp_path):
    a = sel_args(tmp_path, dev(**{"0.5": (0.6, 0.3), "0.6": (0.45, 0.3)}))
    assert S.cmd_select(a) == 0
    r = json.loads(a.out.read_text())
    assert r["chosen"] == 0.5 and r["chosenDev"] == {"mrr": 0.6, "nameMrr": 0.3} and "repro" not in r
    assert [x["eligible"] for x in r["rows"]] == [True, False]


def test_cmd_select_exits_2_when_nothing_is_eligible_and_still_writes_the_file(tmp_path):
    a = sel_args(tmp_path, dev(**{"0.5": (0.4, 0.3)}))
    assert S.cmd_select(a) == 2
    r = json.loads(a.out.read_text())
    assert r["chosen"] is None and r["chosenDev"] is None


def test_cmd_select_repro_is_inclusive_at_the_tolerance_and_a_miss_exits_2(tmp_path):
    rows = dev(**{"0.5": (0.5705, 0.3)})
    a = sel_args(tmp_path, rows, repro_mrr=0.5700, repro_tol=0.0005)
    assert S.cmd_select(a) == 0 and json.loads(a.out.read_text())["repro"]["pass"] is True
    a = sel_args(tmp_path, dev(**{"0.5": (0.5706, 0.3)}), repro_mrr=0.5700, repro_tol=0.0005)
    assert S.cmd_select(a) == 2
    r = json.loads(a.out.read_text())
    assert r["repro"]["pass"] is False and r["chosen"] == 0.5


def test_cmd_select_a_missing_repro_lam_fails_the_repro(tmp_path):
    a = sel_args(tmp_path, dev(**{"0.6": (0.6, 0.3)}), repro_mrr=0.57)
    assert S.cmd_select(a) == 2
    assert json.loads(a.out.read_text())["repro"] == {"lam": 0.5, "mrr": None, "want": 0.57, "tol": 0.0005, "pass": False}


def test_main_select_needs_no_model_and_returns_the_exit_code(tmp_path):
    d = tmp_path / "dev.json"
    d.write_text(json.dumps(dev(**{"0.5": (0.6, 0.3)})))
    out = tmp_path / "s.json"
    assert S.main(["select", str(d), "--f-mrr", "0.5", "--f-name-mrr", "0.2", "--out", str(out)]) == 0
    assert S.main(["select", str(d), "--f-mrr", "0.7", "--f-name-mrr", "0.2", "--out", str(out)]) == 2


def test_mix_refuses_a_lam_outside_0_1_on_the_command_line(capsys):
    with pytest.raises(SystemExit) as e:
        S.parse_args(["mix", "--f-run", "f", "--n-run", "n", "--names-dir", "d", "--lam", "1.5", "--out", "o"])
    assert e.value.code == 2


# ---- mix_position ------------------------------------------------------------------------------------
def test_mix_position_is_lam_for_the_mix_and_one_minus_lam_for_a_swapped_mix():
    f, n = toy(1), toy(2)
    for lam in (0.0, 0.25, 0.8, 1.0):
        right = {k: (1 - lam) * f[k] + lam * n[k] for k in f}
        swapped = {k: lam * f[k] + (1 - lam) * n[k] for k in f}
        assert S.mix_position(f, n, right) == pytest.approx(lam, abs=1e-6)
        assert S.mix_position(f, n, swapped) == pytest.approx(1 - lam, abs=1e-6)
    assert S.mix_position(f, f, f) is None


# ---- mix and cm against a fake Env -------------------------------------------------------------------
class FakeEnv:
    """Same surface as soup.Env: L, X, TE, with_state, load, texts, model, snap, toks, data, a."""

    def __init__(self, cp_pass=True, cos_dist=0.0, ort_mrr=0.6):
        self.cp_pass, self.cos_dist, self.ort_mrr = cp_pass, cos_dist, ort_mrr
        self.cur = None
        self.snap, self.toks, self.data, self.a = "snap", ("t", "t"), "data", "args"
        env = self
        self.L = SimpleNamespace(params_sha256=psha, trainable_state=lambda m: m.state,
                                 summarize=lambda ev: {"mrr": ev})

        def export_dir(m, kind, d, snap):
            Path(d).mkdir(parents=True, exist_ok=True)
            (Path(d) / "model.onnx").write_bytes(b"onnx" + psha(m.state).encode())
            (Path(d) / "tokenizer.json").write_text("{}")
            return {"model.onnx": "x", "tokenizer.json": "y"}

        self.X = SimpleNamespace(
            export_dir=export_dir, PARITY_TOKENS={"cre": 1}, tokenizer=lambda snap, n: "tok",
            parity_embed=lambda m, kind, onnx, tok, texts: {"pass": env.cp_pass, "maxCosDist": 0.0},
            ort_session=lambda p: p, ort_forward=lambda s: s, max_cos_dist=lambda *a: env.cos_dist)

        def save_weights(m, step_dir):
            w = Path(step_dir) / "weights"
            w.mkdir(parents=True, exist_ok=True)
            safetensors_torch.save_file({k: v.contiguous() for k, v in m.state.items()}, str(w / "model.safetensors"))
            return {"sha256": "file", "paramsSha256": psha(m.state)}

        def write_cre_export_json(d, snap, sha, extra):
            (Path(d) / "EXPORT.json").write_text(json.dumps({"weightsSha256": sha, **extra}))
            return "export-json-sha"

        self.TE = SimpleNamespace(save_weights=save_weights, write_cre_export_json=write_cre_export_json,
                                  PARITY_N=3, ort_dev_eval=lambda *a: env.ort_mrr)

    def model(self):
        return SimpleNamespace(state=self.cur if self.cur is not None else toy(0))

    def with_state(self, sd):
        self.cur = sd
        return SimpleNamespace(state=sd)

    def texts(self, n):
        return ["t"] * n

    def load(self, label, path, want):
        sd = safetensors_torch.load_file(str(path))
        S.check_sha(label, psha(sd), want)
        return sd


def make_runs(tmp_path, f, n, sf=None, sn=None):
    """F and N pulled runs on disk with their recorded shas; SF/SN default to the same states."""
    sf, sn = sf or f, sn or n
    for name, run, step, sd in (("f", "f", "final", f), ("f", "f", "shuffled", sf), ("n", "n", "final", n),
                                ("n", "n", "shuffled", sn)):
        d = tmp_path / run / "out" / step
        (d / "weights").mkdir(parents=True, exist_ok=True)
        safetensors_torch.save_file(sd, str(d / "weights" / "model.safetensors"))
        if run == "f" and step == "final":
            (d / "train.json").write_text(json.dumps({"bestParamsSha256": psha(sd)}))
        else:
            (d / "export.json").write_text(json.dumps({"weights": {"paramsSha256": psha(sd)}}))
    return tmp_path / "f", tmp_path / "n"


def mix_args(tmp_path, f_run, n_run, lam, **kw):
    return SimpleNamespace(f_run=f_run, n_run=n_run, lam=lam, out=tmp_path / "soup-run", scratch=tmp_path, **kw)


def test_mix_writes_the_layout_gm737_quant_reads_with_lam_and_both_source_shas(tmp_path):
    f, n = toy(1), toy(2)
    f_run, n_run = make_runs(tmp_path, f, n)
    a = mix_args(tmp_path, f_run, n_run, 0.7)
    assert S.cmd_mix(a, FakeEnv()) == 0
    for step in ("final", "shuffled"):
        d = a.out / "out" / step
        for rel in ("weights/model.safetensors", "onnx-fp32/model.onnx", "onnx-fp32/tokenizer.json",
                    "onnx-fp32/EXPORT.json", "export.json"):
            assert (d / rel).is_file(), (step, rel)
        e = json.loads((d / "export.json").read_text())
        assert e["cp"]["pass"] is True and e["weights"]["paramsSha256"]
        assert e["soup"]["lam"] == 0.7 and e["soup"]["F"] == psha(f) and e["soup"]["N"] == psha(n)
        assert json.loads((d / "onnx-fp32/EXPORT.json").read_text())["soup"] == e["soup"]
    saved = safetensors_torch.load_file(str(a.out / "out/final/weights/model.safetensors"))
    assert S.mix_position(f, n, saved) == pytest.approx(0.7, abs=1e-6)
    assert psha(saved) == json.loads((a.out / "out/final/export.json").read_text())["weights"]["paramsSha256"]


def test_mix_shuffled_soup_records_the_base_sha_and_whether_the_sources_equal_it(tmp_path):
    f, n = toy(1), toy(2)
    f_run, n_run = make_runs(tmp_path, f, n, sf=toy(0), sn=toy(5))
    assert S.cmd_mix(mix_args(tmp_path, f_run, n_run, 0.5), FakeEnv()) == 0
    sh = json.loads((tmp_path / "soup-run/out/shuffled/export.json").read_text())["soup"]
    assert sh["baseParamsSha256"] == psha(toy(0)) and sh["FEqualsBase"] is True and sh["NEqualsBase"] is False
    assert sh["F"] == psha(toy(0)) and sh["N"] == psha(toy(5))
    assert "baseParamsSha256" not in json.loads((tmp_path / "soup-run/out/final/export.json").read_text())["soup"]


def test_mix_exits_1_on_a_c_p_failure(tmp_path):
    f_run, n_run = make_runs(tmp_path, toy(1), toy(2))
    assert S.cmd_mix(mix_args(tmp_path, f_run, n_run, 0.5), FakeEnv(cp_pass=False)) == 1


def test_mix_refuses_a_source_whose_params_sha_is_not_the_recorded_one(tmp_path):
    f_run, n_run = make_runs(tmp_path, toy(1), toy(2))
    (n_run / "out/final/export.json").write_text(json.dumps({"weights": {"paramsSha256": "wrong"}}))
    with pytest.raises(ValueError, match="N: params sha256 .* != recorded wrong"):
        S.cmd_mix(mix_args(tmp_path, f_run, n_run, 0.5), FakeEnv())
    assert not (tmp_path / "soup-run").exists()


def cm_setup(tmp_path, lam=0.8, chosen="lam", runlam="lam", saved=None, **envkw):
    """F/N runs, a mixed pseudo-run written by hand (independent of mix_state) and a soup_select.json."""
    f, n = toy(1), toy(2)
    f_run, n_run = make_runs(tmp_path, f, n)
    run = tmp_path / "soup-run"
    d = run / "out/final"
    (d / "weights").mkdir(parents=True)
    saved = saved if saved is not None else {k: (1 - lam) * f[k] + lam * n[k] for k in f}
    safetensors_torch.save_file(saved, str(d / "weights/model.safetensors"))
    (d / "onnx-fp32").mkdir()
    (d / "onnx-fp32/model.onnx").write_bytes(b"x")
    (d / "export.json").write_text(json.dumps({"soup": {"lam": lam if runlam == "lam" else runlam}}))
    sel = tmp_path / "sel.json"
    sel.write_text(json.dumps({"chosen": lam if chosen == "lam" else chosen,
                               "chosenDev": {"mrr": 0.6, "nameMrr": 0.3}}))
    a = SimpleNamespace(f_run=f_run, n_run=n_run, run=run, select=sel, out=tmp_path / "cm.json", scratch=tmp_path)
    return a, FakeEnv(**envkw), f, n


def run_cm(a, env):
    assert S.cmd_cm(a, env) == 0
    return json.loads(a.out.read_text())


def test_cm_passes_when_endpoints_onnx_position_and_s_lam_all_hold(tmp_path):
    a, env, f, n = cm_setup(tmp_path)
    r = run_cm(a, env)
    c = r["cm"]
    assert (c["lam0ParamsSha256"], c["fWant"]) == (psha(f), psha(f))
    assert (c["lam1ParamsSha256"], c["nWant"]) == (psha(n), psha(n))
    assert (c["tol"], c["texts"], c["posTol"], c["posLam"]) == (1e-5, 100, 1e-6, 0.8)
    assert c["mixPosition"] == pytest.approx(0.8, abs=1e-6) and c["savedPosition"] == pytest.approx(0.8, abs=1e-6)
    assert c["savedEqualsMix"] is True and c["pass"] is True
    assert r["slam"] == {"lam": 0.8, "runLam": 0.8, "tol": 0.002, "devMrr": 0.6, "ortMrr": 0.6, "pass": True}
    assert r["pass"] is True


def test_cm_fails_when_the_saved_weights_sit_at_one_minus_lam(tmp_path):
    f, n = toy(1), toy(2)
    swapped = {k: 0.8 * f[k] + 0.2 * n[k] for k in f}  # the lam-0.8 mix with F and N swapped
    a, env, *_ = cm_setup(tmp_path, saved=swapped)
    c = run_cm(a, env)["cm"]
    assert c["savedPosition"] == pytest.approx(0.2, abs=1e-6) and c["mixPosition"] == pytest.approx(0.8, abs=1e-6)
    assert c["savedEqualsMix"] is False and c["pass"] is False


def test_cm_fails_when_the_in_memory_mix_is_not_at_lam(tmp_path, monkeypatch):
    a, env, *_ = cm_setup(tmp_path)
    real = S.mix_state
    monkeypatch.setattr(S, "mix_state", lambda f, n, lam: real(f, n, lam if lam in (0.0, 1.0) else 1.0 - lam))
    c = run_cm(a, env)["cm"]
    assert c["mixPosition"] == pytest.approx(0.2, abs=1e-6) and c["pass"] is False


def test_cm_position_tolerance_is_1e_6(tmp_path):
    f, n = toy(1), toy(2)
    a, env, *_ = cm_setup(tmp_path, saved={k: (1 - 0.8) * f[k] + 0.8 * n[k] for k in f})
    assert run_cm(a, env)["cm"]["pass"] is True
    shifted = {k: (1 - 0.8001) * f[k] + 0.8001 * n[k] for k in f}  # position 0.8001: off by 1e-4
    (tmp_path / "b").mkdir()
    a, env, *_ = cm_setup(tmp_path / "b", saved=shifted)
    assert run_cm(a, env)["cm"]["pass"] is False


def test_cm_with_no_chosen_lam_fails_both_parts(tmp_path):
    a, env, *_ = cm_setup(tmp_path, chosen=None)
    r = run_cm(a, env)
    assert r["cm"]["pass"] is False and r["cm"]["posLam"] is None
    assert r["slam"]["pass"] is False and r["pass"] is False


def test_cm_fails_when_the_onnx_of_lam_0_is_not_f_s_within_tol(tmp_path):
    a, env, *_ = cm_setup(tmp_path, cos_dist=2e-5)
    r = run_cm(a, env)
    assert r["cm"]["onnxMaxCosDist"] == 2e-5 and r["cm"]["pass"] is False and r["slam"]["pass"] is True
    (tmp_path / "ok").mkdir()
    a, env, *_ = cm_setup(tmp_path / "ok", cos_dist=1e-5)
    assert run_cm(a, env)["cm"]["pass"] is True  # tolerance inclusive


def test_cm_s_lam_needs_the_run_lam_to_be_the_chosen_one_and_torch_to_match_ort(tmp_path):
    a, env, *_ = cm_setup(tmp_path, runlam=0.5)
    r = run_cm(a, env)
    assert r["slam"]["pass"] is False and r["cm"]["pass"] is True and r["pass"] is False
    (tmp_path / "m").mkdir()
    a, env, *_ = cm_setup(tmp_path / "m", ort_mrr=0.6025)
    assert run_cm(a, env)["slam"]["pass"] is False
