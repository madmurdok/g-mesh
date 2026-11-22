#!/usr/bin/env python3
"""The pre-registered go rule of the retrained embedder J' (docs/design/GM-738-absent-negatives.md,
section 4, D4). Reads gm452_paired_bootstrap.py --out JSONs and the name misled rates; prints
each clause with its value; exit 0 go, 1 no-go.

Stage A (embedder, J' vs J, each at its own D6 floors: bootstrap run mode, --floors d6,
base = J, candidate = J'):
  A1  NL pooled CW absent: upper < 0
  A2  NL pooled CW positives: upper <= +3 pts
  A3  held-out NL MRR: J' >= J - 0.010 (point; the JSON's nl_mrr)
Stage B (stack mode: base = today's stack, candidate = J' + L6), the D3 clauses:
  CWP   NL pooled CW positives upper < 0, and NL CW positives point <= 0 in every language
  CWA   NL pooled CW absent upper <= +5 pts
  NAME  name misled <= 3% in every language at the candidate's floors (--*-name-rates:
        a flat {language: rate} JSON, rates as fractions)
B1 (the decision) is stage B with J' at matched false-alarm floors, plus
  MIS   NL pooled misled point <= +2 pts (else the match failed and B1 is void).
B0 (D3 as-is, J' at its D6 floors) is reported next to it and decides nothing.

Go = stage A passes and B1 passes. With --stage-a-only, go = stage A passes (the gate
before the L6 re-scoring).

usage: gm738_go_rule.py --stage-a A.json [--stage-a-only]
           [--b1 B1.json --b1-name-rates R1.json] [--b0 B0.json --b0-name-rates R0.json]
"""
import argparse
import json
import sys
from pathlib import Path

LANGS = ("go", "python", "rust", "typescript")
A_CWP_UPPER = 0.03
A_MRR_DROP = 0.010
B_CWA_UPPER = 0.05
NAME_MISLED = 0.03
B1_MISLED_POINT = 0.02


def row(d, key, metric):
    r = d["rows"].get(key)
    if r is None:
        raise SystemExit(f"STOP: bootstrap JSON has no row {key}")
    return r[metric]


def stage_a(d):
    """[(clause, pass, value text)] of stage A."""
    cwa, cwp = row(d, "NL/pooled", "cw_abs"), row(d, "NL/pooled", "cw_pos")
    mrr = d.get("nl_mrr") or {}
    if mrr.get("base") is None or mrr.get("cand") is None:
        raise SystemExit("STOP: the stage A JSON has no nl_mrr (run gm452_paired_bootstrap.py in run mode)")
    return [("A1 NL pooled CW absent upper < 0", cwa["hi"] < 0, f"{100 * cwa['hi']:+.1f} pts"),
            (f"A2 NL pooled CW positives upper <= +{100 * A_CWP_UPPER:.0f} pts", cwp["hi"] <= A_CWP_UPPER + 1e-12,
             f"{100 * cwp['hi']:+.1f} pts"),
            (f"A3 held-out NL MRR J' >= J - {A_MRR_DROP}", mrr["cand"] >= mrr["base"] - A_MRR_DROP - 1e-12,
             f"J' {mrr['cand']:.4f} vs J {mrr['base']:.4f}")]


def stage_b(d, name_rates, matched):
    """[(clause, pass, value text)] of the D3 clauses (B1 adds MIS)."""
    cwp = row(d, "NL/pooled", "cw_pos")
    per_lang = {l: row(d, f"NL/{l}", "cw_pos")["point"] for l in LANGS}
    cwa = row(d, "NL/pooled", "cw_abs")
    out = [("CWP NL pooled CW positives upper < 0", cwp["hi"] < 0, f"{100 * cwp['hi']:+.1f} pts"),
           ("CWP NL CW positives point <= 0 in every language", all(v <= 1e-12 for v in per_lang.values()),
            " ".join(f"{l} {100 * v:+.1f}" for l, v in per_lang.items())),
           (f"CWA NL pooled CW absent upper <= +{100 * B_CWA_UPPER:.0f} pts", cwa["hi"] <= B_CWA_UPPER + 1e-12,
            f"{100 * cwa['hi']:+.1f} pts")]
    missing = [l for l in LANGS if l not in name_rates]
    if missing:
        raise SystemExit(f"STOP: name misled rates miss {missing}")
    out.append((f"NAME misled <= {100 * NAME_MISLED:.0f}% in every language",
                all(name_rates[l] <= NAME_MISLED + 1e-12 for l in LANGS),
                " ".join(f"{l} {100 * name_rates[l]:.1f}%" for l in LANGS)))
    if matched:
        mis = row(d, "NL/pooled", "misled")
        out.append((f"MIS NL pooled misled point <= +{100 * B1_MISLED_POINT:.0f} pts (the match held)",
                    mis["point"] <= B1_MISLED_POINT + 1e-12, f"{100 * mis['point']:+.1f} pts"))
    return out


def report(label, clauses):
    ok = all(p for _, p, _ in clauses)
    for c, p, v in clauses:
        print(f"{label} {'pass' if p else 'FAIL'}: {c}: {v}")
    print(f"{label}: {'PASS' if ok else 'FAIL'}")
    return ok


def load(path):
    return json.loads(Path(path).read_text())


def decide(a_json, b1=None, b1_rates=None, b0=None, b0_rates=None, stage_a_only=False):
    """(go, {stage: pass}); prints every clause."""
    res = {"A": report("stage A", stage_a(a_json))}
    if b0 is not None:
        res["B0"] = report("B0 (D3 as-is, reported)", stage_b(b0, b0_rates, matched=False))
    if stage_a_only:
        return res["A"], res
    if b1 is None:
        print("B1: not given; no go decision without it")
        return False, res
    res["B1"] = report("B1 (D3 at matched false alarm)", stage_b(b1, b1_rates, matched=True))
    return res["A"] and res["B1"], res


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--stage-a", required=True)
    ap.add_argument("--stage-a-only", action="store_true")
    ap.add_argument("--b1")
    ap.add_argument("--b1-name-rates")
    ap.add_argument("--b0")
    ap.add_argument("--b0-name-rates")
    a = ap.parse_args(argv)
    for s, r in (("b1", a.b1_name_rates), ("b0", a.b0_name_rates)):
        if getattr(a, s) and not r:
            ap.error(f"--{s} needs --{s}-name-rates")
    go, _ = decide(load(a.stage_a), load(a.b1) if a.b1 else None, load(a.b1_name_rates) if a.b1 else None,
                   load(a.b0) if a.b0 else None, load(a.b0_name_rates) if a.b0 else None, a.stage_a_only)
    print(f"GM-738 go rule: {'GO' if go else 'NO-GO'}")
    return 0 if go else 1


if __name__ == "__main__":
    sys.exit(main())
