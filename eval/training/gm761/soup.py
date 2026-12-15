#!/usr/bin/env python3
"""GM-761 round 3: weight soup of CRE-ft (F) and the round-2 candidate (N), theta = (1 - lam) F + lam N
(design docs/design/GM-761-round3.md, sections 3, 4 and 6).

  soup.py dev    --f-run <gm737-cre-final run> --n-run <gm761-cre2-final run> --names-dir <names-v1>
                 --lams 0.5,0.6,0.7,0.8 --out soup_dev.json [--threads N]
  soup.py select soup_dev.json --f-mrr <C-Fn mrr> --f-name-mrr <C-Fn nameMrr> --out soup_select.json
                 [--repro-lam 0.5 --repro-mrr <P1 NL dev MRR> --repro-tol 0.0005]
  soup.py mix    --f-run ... --n-run ... --names-dir ... --lam L --out <run dir>
  soup.py cm     --f-run ... --n-run ... --names-dir ... --run <mix run dir> --select soup_select.json --out cm.json

dev: per lam, the torch fp32 CPU dev NL MRR and name metrics (train_encoder.dev_eval_all(..., names=True), as the
  round-2 `pre` stage measures C-0n and C-Fn) of the soup loaded into base CRE.
select: rule S-lam: eligible when NL MRR >= F's (no band) and name MRR > F's; the largest eligible lam is chosen.
  Exit 2 when none is eligible (soup_select.json is still written), or when the reproduction check fails.
mix: a pseudo-run in the layout gm737/run_measure.sh quant reads: out/final/{weights/model.safetensors, onnx-fp32/,
  export.json} from the soup of F and N, out/shuffled/... from the soup of the two shuffled controls; export.json
  carries C-P (export.parity_embed) and `soup` (lam and the two source params sha256).
cm: G0/C-M (lam 0 and lam 1 reproduce F's and N's params sha256; the fp32 ONNX of lam 0 matches F's own fp32 ONNX;
  the mix at the chosen lam and the run's saved weights sit at lam on the F -> N line, mix_position within 1e-6)
  and G0/S-lam (the chosen lam's torch dev NL MRR equals ORT's on the mixed fp32 ONNX); writes cm.json.

Every source state dict is checked against its recorded params sha256 before use: F against its train.json
bestParamsSha256, N and both shuffled controls against their export.json weights.paramsSha256 (N's train.json
holds the pre-merge LoRA params).
"""
import argparse
import json
import shutil
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
G730 = HERE.parent / "gm730"

CM_TEXTS = 100
CM_TOL = 1e-5
POS_TOL = 1e-6
SLAM_TOL = 0.002


# ---- pure parts -------------------------------------------------------------------------------------
def mix_state(sF, sN, lam):
    """(1 - lam) * sF + lam * sN per tensor, in sF's dtype. lam 0 and lam 1 return copies of sF and sN, so the
    endpoints are bit-identical to the sources."""
    if set(sF) != set(sN):
        raise ValueError(f"state dicts differ in {len(set(sF) ^ set(sN))} keys")
    bad = sorted(k for k in sF if tuple(sF[k].shape) != tuple(sN[k].shape))
    if bad:
        raise ValueError(f"state dicts differ in shape for {len(bad)} keys: {bad[:5]}")
    lam = float(lam)
    if not 0.0 <= lam <= 1.0:
        raise ValueError(f"lam {lam} outside [0, 1]")
    if lam == 0.0:
        return {k: v.clone() for k, v in sF.items()}
    if lam == 1.0:
        return {k: v.clone() for k, v in sN.items()}
    return {k: ((1.0 - lam) * sF[k].float() + lam * sN[k].float()).to(sF[k].dtype) for k in sF}


def sources(f_run, n_run):
    """{label: (weights path, wanted params sha256)} for F, N and the two shuffled controls SF, SN."""
    f_run, n_run = Path(f_run), Path(n_run)

    def rd(p):
        return json.loads(Path(p).read_text())

    def w(run, step):
        return run / "out" / step / "weights" / "model.safetensors"

    return {"F": (w(f_run, "final"), rd(f_run / "out/final/train.json")["bestParamsSha256"]),
            "N": (w(n_run, "final"), rd(n_run / "out/final/export.json")["weights"]["paramsSha256"]),
            "SF": (w(f_run, "shuffled"), rd(f_run / "out/shuffled/export.json")["weights"]["paramsSha256"]),
            "SN": (w(n_run, "shuffled"), rd(n_run / "out/shuffled/export.json")["weights"]["paramsSha256"])}


def check_sha(label, got, want):
    if got != want:
        raise ValueError(f"{label}: params sha256 {got} != recorded {want}")


def select(dev, f_mrr, f_name_mrr):
    """Rule S-lam on soup_dev.json's `lams` ({lam: {mrr, nameMrr, ...}}): (rows, chosen lam or None)."""
    rows = []
    for k, r in sorted(dev["lams"].items(), key=lambda kv: float(kv[0])):
        ok = r["mrr"] >= f_mrr and r["nameMrr"] > f_name_mrr
        rows.append(dict(lam=float(k), mrr=r["mrr"], nameMrr=r["nameMrr"], eligible=bool(ok)))
    eligible = [r["lam"] for r in rows if r["eligible"]]
    return rows, (max(eligible) if eligible else None)


def mix_position(sF, sN, sM):
    """Where sM lies on the line from sF to sN: sum((M - F)(N - F)) / sum((N - F)^2) over every tensor, in
    float64 (lam for a correct (1 - lam) F + lam N; 1 - lam for a swapped formula). None when F == N."""
    num = den = 0.0
    for k in sF:
        f = sF[k].double()
        d = sN[k].double() - f
        num += float(((sM[k].double() - f) * d).sum())
        den += float((d * d).sum())
    return num / den if den else None


def lam_key(lam):
    return f"{float(lam):g}"


# ---- torch parts ------------------------------------------------------------------------------------
class Env:
    """The gm730 modules, the parsed trainer args, the dev data and the tokenizers, loaded once."""

    def __init__(self, names_dir, threads, scratch):
        sys.path.insert(0, str(G730))
        import train_encoder as TE
        import trainlib as L
        self.TE, self.L, self.X = TE, L, L.export_module()
        self.a = TE.parse(["--model", "cre", "--stage", "grid", "--out", str(scratch), "--device", "cpu",
                           "--threads", str(threads), "--lr", "1e-5", "--names-dir", str(names_dir)])
        self.dev = L.setup_torch(self.a)
        self.data = TE.Data(self.a)
        self.snap = L.S.path_of(TE.MODELS["cre"][1])
        self.toks = (L.tokenizer(self.snap, self.a.max_len_query), L.tokenizer(self.snap, self.a.max_len_doc))
        self._model = None

    def model(self):
        if self._model is None:
            self._model = self.TE.load_model("cre", self.a, self.dev)
        return self._model

    def load(self, label, path, want):
        from safetensors.torch import load_file
        sd = load_file(str(path))
        check_sha(label, self.L.params_sha256(sd), want)
        return sd

    def with_state(self, sd):
        m = self.model()
        self.L.load_trainable(m, sd)
        m.eval()
        return m

    def dev_eval(self, sd):
        ev, _, nm = self.TE.dev_eval_all(self.with_state(sd), self.toks, self.data, self.dev, self.a, names=True)
        return dict(nm, mrr=self.L.summarize(ev)["mrr"])

    def texts(self, n):
        return [t["structured"] for t in self.data.dev_nodes][:n]


def load_sources(env, a, labels):
    src = sources(a.f_run, a.n_run)
    return {k: env.load(k, *src[k]) for k in labels}, {k: src[k][1] for k in labels}


def cmd_dev(a, env):
    sd, shas = load_sources(env, a, ("F", "N"))
    out = Path(a.out)
    res = {"sources": {k: dict(path=str(sources(a.f_run, a.n_run)[k][0]), paramsSha256=v) for k, v in shas.items()},
           "lams": {}}
    for lam in [float(x) for x in a.lams.split(",") if x.strip()]:
        t = time.monotonic()
        r = env.dev_eval(mix_state(sd["F"], sd["N"], lam))
        res["lams"][lam_key(lam)] = dict(r, seconds=round(time.monotonic() - t, 1))
        print(lam_key(lam), json.dumps(res["lams"][lam_key(lam)]), flush=True)
        out.write_text(json.dumps(res, indent=1) + "\n")
    return 0


def cmd_select(a):
    dev = json.loads(Path(a.dev_json).read_text())
    rows, chosen = select(dev, a.f_mrr, a.f_name_mrr)
    res = {"rule": "S-lam", "fMrr": a.f_mrr, "fNameMrr": a.f_name_mrr, "rows": rows, "chosen": chosen,
           "chosenDev": dev["lams"][lam_key(chosen)] if chosen is not None else None}
    rc = 0 if chosen is not None else 2
    if a.repro_mrr is not None:
        r = dev["lams"].get(lam_key(a.repro_lam))
        got = None if r is None else r["mrr"]
        res["repro"] = {"lam": a.repro_lam, "mrr": got, "want": a.repro_mrr, "tol": a.repro_tol,
                        "pass": got is not None and abs(got - a.repro_mrr) <= a.repro_tol + 1e-12}
        if not res["repro"]["pass"]:
            rc = 2
    Path(a.out).write_text(json.dumps(res, indent=1) + "\n")
    print(json.dumps({"chosen": chosen, "repro": res.get("repro")}))
    return rc


def export_step(env, sd, step_dir, soup):
    """step_dir/{weights, onnx-fp32, export.json} for the soup state `sd`, as train_encoder.export_final writes
    them for a cre final (weights, fp32 ONNX, EXPORT.json, C-P)."""
    TE, X = env.TE, env.X
    m = env.with_state(sd)
    shutil.rmtree(step_dir, ignore_errors=True)
    step_dir.mkdir(parents=True)
    weights = TE.save_weights(m, step_dir)
    fp32_dir = step_dir / "onnx-fp32"
    res = {"fp32": {"dir": fp32_dir.name, "files": X.export_dir(m, "cre", fp32_dir, env.snap)}, "weights": weights,
           "soup": soup}
    res["fp32"]["files"]["EXPORT.json"] = TE.write_cre_export_json(fp32_dir, env.snap, weights["sha256"], {"soup": soup})
    res["cp"] = X.parity_embed(m, "cre", fp32_dir / "model.onnx", X.tokenizer(env.snap, X.PARITY_TOKENS["cre"]),
                               env.texts(TE.PARITY_N))
    res["bytes"] = {"fp32": (fp32_dir / "model.onnx").stat().st_size}
    (step_dir / "export.json").write_text(json.dumps(res, indent=1) + "\n")
    return res


def cmd_mix(a, env):
    sd, shas = load_sources(env, a, ("F", "N", "SF", "SN"))
    base_sha = env.L.params_sha256(env.L.trainable_state(env.model()))
    run = Path(a.out)
    for step, (f, n) in (("final", ("F", "N")), ("shuffled", ("SF", "SN"))):
        soup = {"lam": float(a.lam), "F": shas[f], "N": shas[n]}
        if step == "shuffled":
            soup.update(baseParamsSha256=base_sha, FEqualsBase=shas[f] == base_sha, NEqualsBase=shas[n] == base_sha)
        r = export_step(env, mix_state(sd[f], sd[n], a.lam), run / "out" / step, soup)
        print(step, json.dumps({"cp": r["cp"], "paramsSha256": r["weights"]["paramsSha256"], "soup": soup}), flush=True)
        if not r["cp"]["pass"]:
            print(f"{step}: C-P failed", file=sys.stderr)
            return 1
    return 0


def cmd_cm(a, env):
    sd, shas = load_sources(env, a, ("F", "N"))
    L, X = env.L, env.X
    res = {"cm": {"fWant": shas["F"], "nWant": shas["N"]}}
    c = res["cm"]
    c["lam0ParamsSha256"] = L.params_sha256(mix_state(sd["F"], sd["N"], 0.0))
    c["lam1ParamsSha256"] = L.params_sha256(mix_state(sd["F"], sd["N"], 1.0))
    f_onnx = Path(a.f_run) / "out/final/onnx-fp32/model.onnx"
    with tempfile.TemporaryDirectory(dir=a.scratch) as tmp:
        m = env.with_state(mix_state(sd["F"], sd["N"], 0.0))
        X.export_dir(m, "cre", Path(tmp) / "lam0", env.snap)
        c["onnxMaxCosDist"] = X.max_cos_dist(X.ort_forward(X.ort_session(Path(tmp) / "lam0" / "model.onnx")),
                                             X.ort_forward(X.ort_session(f_onnx)),
                                             X.tokenizer(env.snap, X.PARITY_TOKENS["cre"]), env.texts(CM_TEXTS), 16, "cls")
    c.update(onnxRef=str(f_onnx), texts=CM_TEXTS, tol=CM_TOL)
    sel = json.loads(Path(a.select).read_text())
    run = Path(a.run)
    exp = json.loads((run / "out/final/export.json").read_text())
    # the interpolation branch of mix_state, at the chosen lam: the mix and the run's saved weights must sit at
    # lam on the F -> N line, which a swapped or lam-ignoring formula does not
    from safetensors.torch import load_file
    lam = sel.get("chosen")
    if lam is not None:
        mixed = mix_state(sd["F"], sd["N"], lam)
        saved = load_file(str(run / "out/final/weights/model.safetensors"))
        c.update(posLam=lam, posTol=POS_TOL, mixPosition=mix_position(sd["F"], sd["N"], mixed),
                 savedPosition=mix_position(sd["F"], sd["N"], saved),
                 savedEqualsMix=L.params_sha256(saved) == L.params_sha256(mixed))
        pos_ok = all(p is not None and abs(p - lam) <= POS_TOL for p in (c["mixPosition"], c["savedPosition"])) \
            and c["savedEqualsMix"]
        del mixed, saved
    else:
        pos_ok = False
        c["posLam"] = None
    c["pass"] = bool(c["lam0ParamsSha256"] == c["fWant"] and c["lam1ParamsSha256"] == c["nWant"]
                     and c["onnxMaxCosDist"] <= CM_TOL and pos_ok)
    s = res["slam"] = {"lam": sel.get("chosen"), "runLam": exp.get("soup", {}).get("lam"), "tol": SLAM_TOL}
    if sel.get("chosen") is not None:
        s["devMrr"] = sel["chosenDev"]["mrr"]
        s["ortMrr"] = L.summarize(env.TE.ort_dev_eval(run / "out/final/onnx-fp32/model.onnx", env.toks, env.data,
                                                      env.a))["mrr"]
        s["pass"] = bool(s["runLam"] == s["lam"] and abs(s["devMrr"] - s["ortMrr"]) <= SLAM_TOL)
    else:
        s["pass"] = False
    res["pass"] = bool(c["pass"] and s["pass"])
    Path(a.out).write_text(json.dumps(res, indent=1) + "\n")
    print(json.dumps(res))
    return 0


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)

    def model_args(p):
        p.add_argument("--f-run", type=Path, required=True, help="the pulled gm737-cre-final run (F)")
        p.add_argument("--n-run", type=Path, required=True, help="the pulled gm761-cre2-final run (N)")
        p.add_argument("--names-dir", type=Path, required=True)
        p.add_argument("--threads", type=int, default=4)
        p.add_argument("--scratch", type=Path, default=None, help="trainer --out and temp dir (default: a temp dir)")

    p = sub.add_parser("dev")
    model_args(p)
    p.add_argument("--lams", default="0.5,0.6,0.7,0.8")
    p.add_argument("--out", type=Path, required=True)
    p = sub.add_parser("select")
    p.add_argument("dev_json", type=Path)
    p.add_argument("--f-mrr", type=float, required=True)
    p.add_argument("--f-name-mrr", type=float, required=True)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--repro-lam", type=float, default=0.5)
    p.add_argument("--repro-mrr", type=float, default=None)
    p.add_argument("--repro-tol", type=float, default=0.0005)
    p = sub.add_parser("mix")
    model_args(p)
    p.add_argument("--lam", type=float, required=True)
    p.add_argument("--out", type=Path, required=True, help="pseudo-run dir (gets out/final and out/shuffled)")
    p = sub.add_parser("cm")
    model_args(p)
    p.add_argument("--run", type=Path, required=True, help="the mix pseudo-run dir")
    p.add_argument("--select", type=Path, required=True, help="soup_select.json")
    p.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    if a.cmd == "mix" and not 0.0 <= a.lam <= 1.0:
        ap.error("--lam must be in [0, 1]")
    return a


def main(argv=None):
    a = parse_args(argv)
    if a.cmd == "select":
        return cmd_select(a)
    with tempfile.TemporaryDirectory() as tmp:
        if a.scratch is None:
            a.scratch = Path(tmp)
        a.scratch.mkdir(parents=True, exist_ok=True)
        env = Env(a.names_dir, a.threads, a.scratch / "trainer")
        return {"dev": cmd_dev, "mix": cmd_mix, "cm": cmd_cm}[a.cmd](a, env)


if __name__ == "__main__":
    sys.exit(main())
