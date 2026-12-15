#!/usr/bin/env python3
"""Fallback G's dev reproduce check (docs/design/GM-761-round3.md section 3).

The final run's own dev at the fixed epoch must reproduce the grid's numbers recorded in the
hand-written final_configs entry (NL MRR within `mrrTol`, name MRR within `nameMrrTol`), and the
run must have kept that epoch (`selection.rule` fixed and `config.epoch` the entry's epoch). Exit 0 reproduced, 2 a miss or a malformed run.

  repro_dev.py --run <pulled gm761-cre3-final run> --final final_configs_cre3.json --route cre3 [--out FILE]
"""
import argparse
import json
import sys
from pathlib import Path


def check(entry, train):
    """(ok, report dict) of a final run's train.json against the entry's grid dev numbers."""
    ep, ref, tol = entry["epoch"], entry["dev"], entry["reproduce"]
    hist = [h for h in train.get("history", []) if h.get("epoch") == ep]
    sel = train.get("selection") or {}
    rep = {"epoch": ep, "selection": sel, "gridMrr": ref["mrr"], "gridNameMrr": ref["nameMrr"]}
    if not hist or "nameMrr" not in hist[0]:
        return False, {**rep, "pass": False, "problem": f"no epoch {ep} dev row with nameMrr in the run's history"}
    rep.update(mrr=hist[0]["mrr"], nameMrr=hist[0]["nameMrr"])
    rep["mrrDiff"] = abs(rep["mrr"] - ref["mrr"])
    rep["nameMrrDiff"] = abs(rep["nameMrr"] - ref["nameMrr"])
    kept = sel.get("rule") == "fixed" and (train.get("config") or {}).get("epoch") == ep
    rep["pass"] = bool(kept and rep["mrrDiff"] <= tol["mrrTol"] and rep["nameMrrDiff"] <= tol["nameMrrTol"])
    if not kept:
        rep["problem"] = f"selection {sel} is not the fixed epoch {ep}"
    return rep["pass"], rep


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--run", required=True, type=Path)
    ap.add_argument("--final", required=True, type=Path)
    ap.add_argument("--route", required=True)
    ap.add_argument("--out", type=Path)
    a = ap.parse_args(argv)
    entry = json.loads(a.final.read_text())[a.route]
    tj = a.run.expanduser() / "out" / "final" / "train.json"
    if not tj.exists():
        print(f"{tj}: missing; --run must be a pulled final run")
        return 2
    ok, rep = check(entry, json.loads(tj.read_text()))
    if a.out:
        a.out.write_text(json.dumps(rep, indent=1, sort_keys=True) + "\n")
    tol = entry["reproduce"]
    if "mrr" in rep:
        body = (f"NL {rep['mrr']:.5f} vs grid {rep['gridMrr']:.5f} (diff {rep['mrrDiff']:.5f}, tol {tol['mrrTol']}); "
                f"names {rep['nameMrr']:.5f} vs {rep['gridNameMrr']:.5f} (diff {rep['nameMrrDiff']:.5f}, tol {tol['nameMrrTol']})")
        if "problem" in rep:
            body += f"; {rep['problem']}"
    else:
        body = rep["problem"]
    print(f"dev reproduce epoch {rep['epoch']}: {body} -> {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 2


if __name__ == "__main__":
    sys.exit(main())
