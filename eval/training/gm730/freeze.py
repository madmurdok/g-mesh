#!/usr/bin/env python3
"""Freeze each GM-730 route's dev winner (docs/design/GM-730-gpu-training-routes.md,
section 0 "GM-436 D9 rule", sections 1 and 6 S4).

Reads a pulled grid run (`gpu_train.py pull`: <run>/out/<config>/result.json,
one per config of make_jobs.grid(route)), picks the highest dev MRR (ties to
the config name that sorts first; route jina picks one form, LoRA or full),
applies the route's S4 dev gate, and adds the route to final_configs.json.
A route already in final_configs.json is never replaced. The file's sha256 is
written to final_configs.sha256 ("<sha256>  final_configs.json") after every
change; make_jobs.py final checks it.

result.json, as the trainers write it at the end of a grid step:
    {"route", "name", "args": [config args],
     "best": {"epoch", "mrr", "recall@10"}, "base": {"mrr", "recall@10"},
     "gain": {"mrr", "lower", "upper"}}   (best - base, paired over dev queries, clustered by target)

S4 gates: rr: gain.lower > 0; jina: best.mrr - base.mrr >= 0.034 (the
adapter's dev gain); gte: best.mrr >= 0.41; cre: best.mrr >= 0.5448 (J's dev
MRR on the same dev set and batches, docs/design/GM-737-cre-finetune.md
section 4). Route cre also records S1: every config's epoch-0 dev MRR
(`base.mrr`) within 0.003 of the laptop C-0 value given by --base-mrr; a
failure stops the route like S4.

Route jabs (docs/design/GM-738-absent-negatives.md, sections 2.4 and 3) reads
each config's train.json history too: among all (config, epoch >= 1) with dev
MRR >= abs-l0's best dev MRR - 0.010, the lowest pooled dev CW-absent, ties to
the higher MRR, then the config name, then the epoch. S1: abs-l0's epoch-1 dev
MRR within J's 0.5448 +- 0.003. S4: the selection's pooled dev CW-absent minus
abs-l0's (at its best-MRR epoch), paired over dev absent rows clustered by donor
target (10,000 resamples, seed 738): upper < 0 and point <= -0.05. The frozen
args carry --mrr-ref (abs-l0's best dev MRR) so the final run picks its epoch
online by the same band.

Route cre2 (docs/design/GM-761-round2.md, section 4) reads each config's train.json
history: among all (config, epoch >= 1) with dev MRR >= CRE2_MRR_REF - MRR_BAND (CRE-ft's
dev MRR, the --mrr-ref its steps ran with), the highest dev nameMrr, ties to the higher
MRR, then the config name, then the epoch (trainlib.select_epoch "name" across the grid).
S1 as route cre (--base-mrr C-0). S4: such an epoch exists and its nameMrr > C-0n, the
laptop base CRE's dev name MRR (--base-name-mrr): no name forgetting against the base.

usage: freeze.py --route rr|jina|gte|jabs|cre|cre2 --run <pulled run dir> [--final final_configs.json] [--no-teacher]
                 [--base-mrr C0]   (routes cre, cre2: required)
                 [--base-name-mrr C0n]   (route cre2: required)
"""

import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import make_jobs as MJ  # noqa: E402

ADAPTER_DEV_GAIN = 0.034
GTE_DEV_FLOOR = 0.41
REPLICA = "abs-l0"
J_EPOCH1_MRR, J_REPLICA_TOL = 0.5448, 0.003
MRR_BAND = 0.010
ABSENT_GATE_POINT = -0.05
ABSENT_RESAMPLES = 10_000
CRE_DEV_FLOOR = J_EPOCH1_MRR
CRE_BASE_TOL = 0.003


def sha256_file(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


def collect(run_dir):
    """[{name, mrr, result, path, sha256}] for every <run>/out/<step>/result.json."""
    out = []
    for rj in sorted(Path(run_dir).glob("out/*/result.json")):
        r = json.loads(rj.read_text())
        out.append({"name": rj.parent.name, "mrr": float(r["best"]["mrr"]), "result": r, "path": str(rj),
                    "sha256": sha256_file(rj)})
    return out


def best(runs):
    """Highest dev MRR; ties to the name that sorts first."""
    return sorted(runs, key=lambda r: (-r["mrr"], r["name"]))[0]


def s4(route, r):
    """{pass, rule, value} of the route's dev gate on the winner's result.json."""
    if route == "rr":
        v = float(r["gain"]["lower"])
        return {"pass": v > 0, "rule": "paired dev MRR gain lower bound > 0", "value": v}
    if route == "jina":
        v = float(r["best"]["mrr"]) - float(r["base"]["mrr"])
        return {"pass": v >= ADAPTER_DEV_GAIN, "rule": f"dev MRR gain over epoch 0 >= {ADAPTER_DEV_GAIN}", "value": v}
    if route == "cre":
        v = float(r["best"]["mrr"])
        return {"pass": v >= CRE_DEV_FLOOR, "rule": f"dev MRR >= {CRE_DEV_FLOOR} (J's)", "value": v}
    v = float(r["best"]["mrr"])
    return {"pass": v >= GTE_DEV_FLOOR, "rule": f"dev MRR >= {GTE_DEV_FLOOR}", "value": v}


def s1_cre(runs, base_mrr):
    """{pass, rule, value} of route cre's S1: the largest |epoch-0 dev MRR - C-0| over the grid's
    configs within CRE_BASE_TOL."""
    devs = {r["name"]: float(r["result"]["base"]["mrr"]) - float(base_mrr) for r in runs}
    worst = max(devs.values(), key=abs)
    return {"pass": abs(worst) <= CRE_BASE_TOL + 1e-12,
            "rule": f"epoch-0 dev MRR of every config within C-0 {base_mrr} +- {CRE_BASE_TOL}", "value": worst,
            "byConfig": devs}


def select(route, run_dir, teacher=True, base_mrr=None):
    """The final_configs.json entry of `route` from a pulled grid run; route cre needs
    `base_mrr` (C-0) for its S1."""
    if route == "cre" and base_mrr is None:
        raise SystemExit("route cre needs --base-mrr (the laptop C-0 dev MRR) for S1")
    grid = dict(MJ.grid(route, teacher))
    runs = collect(run_dir)
    names = {r["name"] for r in runs}
    missing, extra = sorted(set(grid) - names), sorted(names - set(grid))
    if missing or extra:
        raise SystemExit(f"{run_dir}: grid of {route} incomplete or foreign: missing {missing}, extra {extra}")
    for r in runs:
        if r["result"].get("args") is not None and list(r["result"]["args"]) != grid[r["name"]]:
            raise SystemExit(f"{r['path']}: args {r['result']['args']} differ from the grid's {grid[r['name']]}")
    b = best(runs)
    res = b["result"]
    entry = {"name": b["name"], "args": grid[b["name"]], "best": res["best"], "base": res["base"], "gain": res["gain"],
             "run": str(run_dir), "resultSha256": b["sha256"], "teacher": teacher, "s4": s4(route, res),
             "grid": [{"name": r["name"], "mrr": r["mrr"]} for r in sorted(runs, key=lambda r: r["name"])]}
    if route == "cre":
        entry["s1"] = s1_cre(runs, base_mrr)
    return entry


def jabs_candidates(hist, ref, band=MRR_BAND):
    """[(config name, history row)] of every epoch >= 1 with a dev CW-absent and dev MRR >=
    ref - band, in selection order: lowest cwAbsent, higher MRR, config name, epoch."""
    out = [(n, h) for n, t in hist.items() for h in t["history"]
           if h["epoch"] >= 1 and h.get("cwAbsent") is not None and h["mrr"] >= ref - band - 1e-12]
    return sorted(out, key=lambda x: (x[1]["cwAbsent"], -x[1]["mrr"], x[0], x[1]["epoch"]))


def select_jabs(run_dir, resamples=ABSENT_RESAMPLES):
    """The final_configs.json entry of route jabs (section 2.4 selection, S1, S4)."""
    import trainlib as L
    grid = dict(MJ.grid("jabs"))
    runs = collect(run_dir)
    names = {r["name"] for r in runs}
    missing, extra = sorted(set(grid) - names), sorted(names - set(grid))
    if missing or extra:
        raise SystemExit(f"{run_dir}: grid of jabs incomplete or foreign: missing {missing}, extra {extra}")
    for r in runs:
        if list(r["result"].get("args") or []) != grid[r["name"]]:
            raise SystemExit(f"{r['path']}: args {r['result'].get('args')} differ from the grid's {grid[r['name']]}")
    hist = {r["name"]: json.loads((Path(r["path"]).parent / "train.json").read_text()) for r in runs}
    res = {r["name"]: r["result"] for r in runs}
    l0 = res[REPLICA]
    ref = float(l0["best"]["mrr"])
    e1 = next((h["mrr"] for h in hist[REPLICA]["history"] if h["epoch"] == 1), None)
    s1 = {"pass": e1 is not None and abs(e1 - J_EPOCH1_MRR) <= J_REPLICA_TOL + 1e-12,
          "rule": f"{REPLICA} epoch-1 dev MRR within {J_EPOCH1_MRR} +- {J_REPLICA_TOL}", "value": e1}
    cands = jabs_candidates(hist, ref)
    if not cands:
        raise SystemExit(f"{run_dir}: no (config, epoch >= 1) within {MRR_BAND} of {REPLICA}'s dev MRR {ref}")
    name, h = cands[0]
    dev_abs = lambda n, e: hist[n]["absent"]["devAbsent"][str(e)]["indicators"]  # noqa: E731
    l0_epoch = int(l0["best"]["epoch"])
    gain = L.absent_paired_bootstrap(dev_abs(REPLICA, l0_epoch), dev_abs(name, h["epoch"]), resamples)
    s4 = {"pass": name != REPLICA and gain["upper"] is not None and gain["upper"] < 0
          and gain["point"] <= ABSENT_GATE_POINT,
          "rule": f"pooled dev CW-absent vs {REPLICA}@{l0_epoch}: paired upper < 0 and point <= {ABSENT_GATE_POINT}",
          "value": gain["point"], "gain": gain}
    args = list(grid[name]) + (["--mrr-ref", repr(ref)] if "--select" in grid[name] else [])
    return {"name": name, "epoch": h["epoch"], "args": args, "mrrRef": ref, "band": MRR_BAND,
            "best": {"epoch": h["epoch"], "mrr": h["mrr"], "cwAbsent": h["cwAbsent"]},
            "replica": {"name": REPLICA, "epoch": l0_epoch, "mrr": ref,
                        "cwAbsent": hist[REPLICA]["history"][l0_epoch].get("cwAbsent")},
            "run": str(run_dir), "resultSha256": {r["name"]: r["sha256"] for r in runs}, "teacher": False,
            "s1": s1, "s4": s4,
            "grid": [{"name": n, "epoch": x["epoch"], "mrr": x["mrr"], "cwAbsent": x.get("cwAbsent")}
                     for n in sorted(hist) for x in hist[n]["history"]]}


def cre2_candidates(hist, ref, band=MRR_BAND):
    """[(config name, history row)] of every epoch >= 1 with a dev nameMrr and dev MRR >=
    ref - band, in selection order: highest nameMrr, higher MRR, config name, epoch."""
    out = [(n, h) for n, t in hist.items() for h in t["history"]
           if h["epoch"] >= 1 and h.get("nameMrr") is not None and h["mrr"] >= ref - band - 1e-12]
    return sorted(out, key=lambda x: (-x[1]["nameMrr"], -x[1]["mrr"], x[0], x[1]["epoch"]))


def select_cre2(run_dir, base_mrr, base_name_mrr):
    """The final_configs.json entry of route cre2 (section 4 selection, S1, S4). A grid with no
    eligible epoch gets an entry whose S4 fails, so make_jobs.py writes no final job."""
    if base_mrr is None or base_name_mrr is None:
        raise SystemExit("route cre2 needs --base-mrr (C-0) and --base-name-mrr (C-0n)")
    grid = dict(MJ.grid("cre2"))
    runs = collect(run_dir)
    names = {r["name"] for r in runs}
    missing, extra = sorted(set(grid) - names), sorted(names - set(grid))
    if missing or extra:
        raise SystemExit(f"{run_dir}: grid of cre2 incomplete or foreign: missing {missing}, extra {extra}")
    for r in runs:
        if list(r["result"].get("args") or []) != grid[r["name"]]:
            raise SystemExit(f"{r['path']}: args {r['result'].get('args')} differ from the grid's {grid[r['name']]}")
    hist = {r["name"]: json.loads((Path(r["path"]).parent / "train.json").read_text()) for r in runs}
    ref = float(MJ.CRE2_MRR_REF)
    cands = cre2_candidates(hist, ref)
    floor = ref - MRR_BAND
    if cands:
        name, h = cands[0]
        s4 = {"pass": h["nameMrr"] > base_name_mrr,
              "rule": f"an epoch >= 1 with dev MRR >= {floor:.5f}; its dev nameMrr > C-0n {base_name_mrr}",
              "value": h["nameMrr"]}
        best = {"epoch": h["epoch"], "mrr": h["mrr"], "nameMrr": h["nameMrr"], "nameTop1": h.get("nameTop1")}
    else:
        name, h = None, None
        s4 = {"pass": False, "rule": f"an epoch >= 1 with dev MRR >= {floor:.5f}: none (no config keeps NL)",
              "value": float("nan")}
        best = None
    return {"name": name, "epoch": h["epoch"] if h else None, "args": list(grid[name]) if name else None,
            "mrrRef": ref, "band": MRR_BAND, "best": best, "baseNameMrr": base_name_mrr,
            "run": str(run_dir), "resultSha256": {r["name"]: r["sha256"] for r in runs}, "teacher": False,
            "s1": s1_cre(runs, base_mrr), "s4": s4,
            "grid": [{"name": n, "epoch": x["epoch"], "mrr": x["mrr"], "nameMrr": x.get("nameMrr")}
                     for n in sorted(hist) for x in hist[n]["history"]]}


def freeze(route, run_dir, final_path, teacher=True, base_mrr=None, base_name_mrr=None):
    """Add the route to final_configs.json; returns (entry, file sha256)."""
    final_path = Path(final_path)
    fc = json.loads(final_path.read_text()) if final_path.exists() else {}
    if route in fc:
        raise SystemExit(f"{final_path}: route {route} is already frozen ({fc[route]['name']}); it is never replaced")
    if route == "jabs":
        fc[route] = select_jabs(run_dir)
    elif route == "cre2":
        fc[route] = select_cre2(run_dir, base_mrr, base_name_mrr)
    else:
        fc[route] = select(route, run_dir, teacher, base_mrr)
    tmp = final_path.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(fc, indent=1, sort_keys=True) + "\n")
    tmp.replace(final_path)
    sha = sha256_file(final_path)
    final_path.with_suffix(".sha256").write_text(f"{sha}  {final_path.name}\n")
    return fc[route], sha


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--route", required=True, choices=MJ.ALL_ROUTES)
    ap.add_argument("--run", required=True, type=Path, help="pulled grid run dir (holds out/<config>/result.json)")
    ap.add_argument("--final", type=Path, default=Path("final_configs.json"))
    ap.add_argument("--no-teacher", action="store_true")
    ap.add_argument("--base-mrr", type=float, help="routes cre, cre2: the laptop C-0 dev MRR of the unmodified model (S1)")
    ap.add_argument("--base-name-mrr", type=float, help="route cre2: the laptop C-0n dev name MRR of the base (S4)")
    a = ap.parse_args(argv)
    entry, sha = freeze(a.route, a.run, a.final, not a.no_teacher, a.base_mrr, a.base_name_mrr)
    mrr = f"{entry['best']['mrr']:.4f}" if entry.get("best") else "none"
    print(f"{a.route}: winner {entry['name']} dev MRR {mrr}; S4 {entry['s4']['rule']}: "
          f"{entry['s4']['value']:.4f} -> {'pass' if entry['s4']['pass'] else 'STOP'}")
    if "s1" in entry:
        print(f"{a.route}: S1 {entry['s1']['rule']}: {entry['s1']['value']} -> {'pass' if entry['s1']['pass'] else 'STOP'}")
    print(f"{a.final} sha256 {sha}")
    return 0 if entry["s4"]["pass"] and entry.get("s1", {"pass": True})["pass"] else 2


if __name__ == "__main__":
    sys.exit(main())
