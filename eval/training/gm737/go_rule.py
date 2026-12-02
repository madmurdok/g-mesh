#!/usr/bin/env python3
"""GM-737 pre-registered go rule (docs/design/GM-737-cre-finetune.md, section 6, D5 a).

Reads the two `debug-embed-eval report --json` files of the candidate arm and the cost pass
of `measure_costs.sh`, prints one line per clause and the verdict.

    go_rule.py --ga <report vs jina int8>.json --gb <report vs J>.json --arm <candidate>
               [--costs <measure_costs.sh OUT dir: costs.toml, log.txt>]

Clauses:
  S8    G-A report validity: no `validity.errors` and every control passes; a failure makes
        the run inconclusive (no verdict, reported as NO-GO).
  G-A   D9 vs jina int8: the quality-candidate gates Q1-Q5 of the arm all pass (Q1/Q2: the
        paired lower bounds of dr@10 and dMRR > 0; Q5: false-alarm delta point <= 0 and
        upper <= +5 pts, pooled).
  G-B   vs J (its validity line fails on floor parity for a fine-tuned reference, so the
        paired bounds are read from the arm's gates and falseAlarmDelta, not the verdict):
        dMRR lower > 0 (Q2 of a quality-role arm is exactly that bound), dr@10 lower >= -1.0
        pt, Q5 upper vs J <= +5 pts. The report JSON carries the dr@10 lower bound only as
        Q1's text, rounded to 0.1 pt, so the bound is taken at the low end of its rounding
        interval (printed - 0.05 pt): a printed -1.0 (true value in [-1.05, -0.95]) fails, a
        printed -0.9 passes.
  C     costs, from costs.toml (medians of the timed rounds): pass time <= 1.5x jina int8,
        max RSS <= 1.2x, model size <= 162 MB; query latency printed, not gated. A cost pass
        whose load gate warned (a `WARN` line in log.txt) is under load. No --costs fails C.

Verdict and exit status (a failing clause decides before the load does):
  0  GO              G-A, G-B and C pass on a cost pass with no load warning
  4  GO pending costs  G-A, G-B and C pass, but the cost pass ran under load
  1  NO-GO           anything else, a missing cost pass included (the first failing clause is named)
  2  bad input
"""

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

JINA_INT8 = "jina-v2-base-code-int8-structured"
J_ARM = "gm730-jina-full-int8-structured"
GA_GATES = ("Q1", "Q2", "Q3", "Q4", "Q5")
GB_R10_LOWER_MIN_PTS = -1.0
R10_PRINT_HALF_STEP_PTS = 0.05  # Q1's text rounds the bound to 0.1 pt
GB_Q5_UPPER_MAX = 0.05
COST_PASS_MAX = 1.5
COST_RSS_MAX = 1.2
COST_SIZE_MAX_BYTES = 162_000_000
EPS = 1e-12
GO, NO_GO, BAD, PENDING = 0, 1, 2, 4
Q1_QUALITY = re.compile(r"^recall@10 lower bound ([+-]?\d+(?:\.\d+)?) pts must be > 0$")
Q2_QUALITY = re.compile(r"^MRR lower bound ([+-]?\d+(?:\.\d+)?) must be > 0$")


class BadInput(Exception):
    pass


def load_report(path, reference, arm):
    try:
        r = json.loads(Path(path).read_text())
    except (OSError, ValueError) as e:
        raise BadInput(f"{path}: {e}")
    if r.get("reference") != reference:
        raise BadInput(f"{path}: reference {r.get('reference')!r}, expected {reference!r}")
    if arm not in r.get("arms", {}):
        raise BadInput(f"{path}: no arm {arm!r}")
    return r


def gates_of(report, arm, path):
    gates = {g["id"]: g for g in report["arms"][arm].get("gates") or []}
    missing = [g for g in GA_GATES if g not in gates]
    if missing:
        raise BadInput(f"{path}: arm {arm} has no gates {missing}")
    return gates


def validity(report):
    """(ok, detail) of the report's validity block: no errors, every control passes."""
    v = report.get("validity") or {}
    errors = list(v.get("errors") or [])
    failed = sorted(n for n, c in (v.get("controls") or {}).items() if not c.get("passes"))
    if not v.get("controls"):
        failed.append("no controls")
    ok = not errors and not failed
    return ok, f"errors {errors or 'none'}; failed controls {failed or 'none'}"


def ga_clauses(report, arm, path):
    g = gates_of(report, arm, path)
    return [(f"G-A {q} vs jina int8", bool(g[q]["passed"]), g[q]["detail"]) for q in GA_GATES]


def gb_clauses(report, arm, path):
    a = report["arms"][arm]
    g = gates_of(report, arm, path)
    m1, m2 = Q1_QUALITY.match(g["Q1"]["detail"]), Q2_QUALITY.match(g["Q2"]["detail"])
    if not m1 or not m2:
        raise BadInput(f"{path}: Q1/Q2 of {arm} are not the quality-role bounds: {g['Q1']['detail']!r}, "
                       f"{g['Q2']['detail']!r}")
    r10_printed = float(m1.group(1))
    r10_lower = r10_printed - R10_PRINT_HALF_STEP_PTS
    fa = a.get("falseAlarmDelta") or {}
    if fa.get("upper") is None:
        raise BadInput(f"{path}: arm {arm} has no falseAlarmDelta.upper")
    upper = float(fa["upper"])
    return [
        ("G-B dMRR lower > 0 vs J", bool(g["Q2"]["passed"]), g["Q2"]["detail"]),
        (f"G-B dr@10 lower >= {GB_R10_LOWER_MIN_PTS} pt vs J", r10_lower >= GB_R10_LOWER_MIN_PTS - 1e-9,
         f"lower printed {r10_printed:+.1f} pts, taken as {r10_lower:+.2f} (the low end of its 0.1 pt rounding)"),
        (f"G-B Q5 upper <= +{GB_Q5_UPPER_MAX * 100:.0f} pts vs J", upper <= GB_Q5_UPPER_MAX + EPS,
         f"false-alarm delta point {float(fa.get('point', float('nan'))) * 100:+.1f} pts, upper {upper * 100:+.1f} pts"),
    ]


def cost_clauses(costs_dir, arm, reference=JINA_INT8):
    """(clauses, under load, detail) of a measure_costs.sh OUT dir."""
    toml_path, log_path = Path(costs_dir) / "costs.toml", Path(costs_dir) / "log.txt"
    try:
        rows = {v["name"]: v for v in tomllib.loads(toml_path.read_text()).get("variant", [])}
        log = log_path.read_text()
    except (OSError, ValueError) as e:
        raise BadInput(f"{costs_dir}: {e}")
    for n in (arm, reference):
        if n not in rows:
            raise BadInput(f"{toml_path}: no variant {n}")
    c, r = rows[arm], rows[reference]
    pass_x = c["pass_seconds"] / r["pass_seconds"]
    rss_x = c["max_rss_bytes"] / r["max_rss_bytes"]
    warns = [ln for ln in log.splitlines() if "WARN" in ln]
    clauses = [
        (f"C pass time <= {COST_PASS_MAX}x jina int8", pass_x <= COST_PASS_MAX + EPS,
         f"{c['pass_seconds']:.1f} s vs {r['pass_seconds']:.1f} s = {pass_x:.2f}x"),
        (f"C max RSS <= {COST_RSS_MAX}x jina int8", rss_x <= COST_RSS_MAX + EPS,
         f"{c['max_rss_bytes'] / 1e6:.0f} MB vs {r['max_rss_bytes'] / 1e6:.0f} MB = {rss_x:.2f}x"),
        (f"C size <= {COST_SIZE_MAX_BYTES / 1e6:.0f} MB", c["model_bytes"] <= COST_SIZE_MAX_BYTES,
         f"{c['model_bytes']} bytes"),
    ]
    detail = (f"query latency {c['query_latency_ms']:.2f} ms vs {r['query_latency_ms']:.2f} ms "
              f"({c['query_latency_ms'] / r['query_latency_ms']:.2f}x, reported); load gate warnings {len(warns)}")
    return clauses, bool(warns), detail


def decide(ga, gb, arm, costs_dir=None):
    """(exit status, lines)."""
    lines = []
    ok_v, det_v = validity(ga["report"])
    lines.append(f"S8 G-A report validity: {'pass' if ok_v else 'FAIL'} ({det_v})")
    if not ok_v:
        lines.append("verdict: NO-GO (inconclusive: S8, the G-A report is not valid; no verdict)")
        return NO_GO, lines
    first_fail = None
    for name, ok, det in ga_clauses(ga["report"], arm, ga["path"]) + gb_clauses(gb["report"], arm, gb["path"]):
        lines.append(f"{name}: {'pass' if ok else 'FAIL'} ({det})")
        if not ok and first_fail is None:
            first_fail = name
    if costs_dir is None:
        lines.append("C costs: FAIL (no cost pass given)")
        under_load, cost_fail = False, "C costs (no cost pass given)"
    else:
        clauses, under_load, det = cost_clauses(costs_dir, arm)
        cost_fail = None
        for name, ok, d in clauses:
            lines.append(f"{name}: {'pass' if ok else 'FAIL'} ({d})")
            if not ok and cost_fail is None:
                cost_fail = name
        lines.append(f"C {det}; {'UNDER LOAD' if under_load else 'quiet'}")
    if first_fail is not None:
        lines.append(f"verdict: NO-GO (first failing clause: {first_fail})")
        return NO_GO, lines
    if cost_fail is not None:
        lines.append(f"verdict: NO-GO (first failing clause: {cost_fail})")
        return NO_GO, lines
    if under_load:
        lines.append("verdict: GO pending costs (G-A, G-B and C pass, but the cost pass ran under load; "
                     "no adoption claim until a quiet re-run)")
        return PENDING, lines
    lines.append("verdict: GO")
    return GO, lines


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--ga", required=True, type=Path, help="report --reference jina-v2-base-code-int8-structured --json")
    ap.add_argument("--gb", required=True, type=Path, help="report --reference gm730-jina-full-int8-structured --json")
    ap.add_argument("--arm", required=True, help="the candidate arm")
    ap.add_argument("--costs", type=Path, help="measure_costs.sh OUT dir (costs.toml, log.txt)")
    a = ap.parse_args(argv)
    try:
        ga = {"path": a.ga, "report": load_report(a.ga, JINA_INT8, a.arm)}
        gb = {"path": a.gb, "report": load_report(a.gb, J_ARM, a.arm)}
        rc, lines = decide(ga, gb, a.arm, a.costs)
    except BadInput as e:
        print(f"bad input: {e}")
        return BAD
    print("\n".join(lines))
    return rc


if __name__ == "__main__":
    sys.exit(main())
