#!/usr/bin/env python3
"""Pre-launch money check of a GM-730 GPU job (docs/design/GM-730-gpu-training-routes.md,
section 5 caps and section 6 S3).

    budget.py check --job eval/gpu/jobs/gm730-<job>.toml [--runs DIR] [--usd-per-hour USD]

Spent = the sum of `totalUsd` of every pulled GM-730 run (<runs>/gm730-*/cost.json; gpu_train.py
run writes it there after the run); a pulled GM-730 run dir without cost.json makes the spend
unknown and is refused. Worst case of the job = (max_minutes + BOOT_MINUTES per attempt) at
the hourly price plus the root volume's EBS, since a job's attempts share max_minutes
(`max_minutes_scope = "job"`, required here). The hourly price is the planning price of the
GPU family the job runs on (USD_PER_HOUR_BY_FAMILY): the family of the job's `instance_types`,
else of config.toml's, the same list gpu_train.py run launches when not given
--instance-types; --usd-per-hour overrides it. Refused (exit 3) when:
  - the job's route spend + its worst case > the route cap (rr $5.25, jina $8.95, gte $3);
  - the cumulative spend + its worst case > $20 (S3: no new job at $20);
  - for route gte (R3): the cumulative spend + its worst case > $15 (S3: R3 is skipped at $15).
A run of the job itself must be pulled before the next launch: this check reads the laptop only.

GM-738 jobs (gm738-jabs-*, docs/design/GM-738-absent-negatives.md section 3, D3) are
checked against their own ledger, the pulled gm738-* runs only: refused when its spend +
the job's worst case > $7.50 (the GM-738 cap), or its spend >= $9.00 (S3 hard stop:
everything stops). GM-737 jobs (gm737-cre-*, docs/design/GM-737-cre-finetune.md section 4,
D3) have their own ledger the same way: cap $8.00, hard stop $9.50. GM-761 jobs (gm761-cre2-*,
docs/design/GM-761-round2.md section 5) too: cap $8.00, hard stop $9.50; ledger gm761go (cap
$3.00, hard stop $4.00) is reserved for the Go specialist and has no route yet. Each ledger
excludes the others' runs.

Month rule (every ledger): refused when the month total + the job's worst case > $45 (the
$50 kill switch lags by hours; $5 margin), or when a pulled run of the month (or one whose
month is unknown) has no cost.json. The month total is totalUsd of every pulled run (any
prefix) of the current UTC month, by the first attempt's start; a run without cost.json is
dated by the YYYYMMDDTHHMM stamp of its directory name.
"""

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
GPU_CONFIG = REPO / "eval" / "gpu" / "config.toml"
sys.path.append(str(REPO / "eval"))
import gmesh_data  # noqa: E402  (eval/gmesh_data.py)

ROUTE_CAP = {"rr": 5.25, "jina": 8.95, "gte": 3.0}
NO_NEW_JOB = 20.0
R3_SKIP = 15.0
BOOT_MINUTES = 5  # boot, venv and data sync before the in-OS lifetime matters, per attempt
# Planning $/h of a spot hour per GPU family: the upper end of the us-east-1 spot prices the
# owner observed on 2026-11-19 (g6e 1.1-2.0, g6 0.42-0.68), rounded up; g5 is the $0.92/h the
# RR final run paid on g5.2xlarge (its cost.json, $0.9206/h).
USD_PER_HOUR_BY_FAMILY = {"g5": 0.92, "g6e": 2.0, "g6": 0.70}
REFUSED = 3


GM738_ROUTES = ("jabs",)
GM738_CAP = 7.50
GM738_HARD_STOP = 9.00
GM737_ROUTES = ("cre",)
GM737_CAP = 8.00
GM737_HARD_STOP = 9.50
GM761_ROUTES = ("cre2", "cre3")
GM761_CAP = 8.00
GM761_HARD_STOP = 9.50
GM761GO_ROUTES = ()
GM761GO_CAP = 3.00
GM761GO_HARD_STOP = 4.00
KILL_SWITCH = 50.0
MONTH_LIMIT = 45.0  # the kill switch less a $5 margin for its lag
LEDGER_ROUTES = {"gm730": tuple(ROUTE_CAP), "gm738": GM738_ROUTES, "gm737": GM737_ROUTES, "gm761": GM761_ROUTES,
                 "gm761go": GM761GO_ROUTES}
# (task, cap, hard stop) of the single-cap ledgers; gm730 has route caps instead
LEDGER_CAPS = {"gm738": ("GM-738", GM738_CAP, GM738_HARD_STOP), "gm737": ("GM-737", GM737_CAP, GM737_HARD_STOP),
               "gm761": ("GM-761", GM761_CAP, GM761_HARD_STOP), "gm761go": ("GM-761 Go", GM761GO_CAP, GM761GO_HARD_STOP)}
RUN_STAMP = re.compile(r"-(\d{4})(\d{2})\d{2}T\d{4}(?:-|$)")


def ledger_of(job_name):
    """(ledger prefix, route) of a job or run name."""
    parts = job_name.split("-")
    if len(parts) < 3 or parts[0] not in LEDGER_ROUTES or parts[1] not in LEDGER_ROUTES[parts[0]]:
        raise SystemExit(f"{job_name}: not a GM-730, GM-738, GM-737 or GM-761 job name "
                         "(gm730-<rr|jina|gte>-..., gm738-jabs-..., gm737-cre-..., gm761-cre2-..., gm761-cre3-...)")
    return parts[0], parts[1]


def route_of(job_name):
    return ledger_of(job_name)[1]


def spent(runs_dir, ledger="gm730"):
    """({route: $}, total $, problems) over the pulled runs of one ledger (`<ledger>-*`)."""
    by, problems = {r: 0.0 for r in LEDGER_ROUTES[ledger]}, []
    for d in sorted(Path(runs_dir).glob(f"{ledger}-*")):
        if not d.is_dir():
            continue
        cost = d / "cost.json"
        if not cost.exists():
            problems.append(f"{d}: no cost.json (pull the run again after gpu_train.py wrote it)")
            continue
        by[ledger_of(d.name)[1]] += float(json.loads(cost.read_text())["totalUsd"])
    return by, sum(by.values()), problems


def stamp_month(run_name):
    """'YYYY-MM' of a run dir name's YYYYMMDDTHHMM stamp, or None."""
    m = RUN_STAMP.search(run_name)
    return f"{m.group(1)}-{m.group(2)}" if m else None


def month_total(runs_dir, now=None):
    """($, month 'YYYY-MM', runs without cost.json) over every pulled run of the current UTC
    month, by its first attempt's start. The runs without cost.json are those of the month by
    their name's stamp, plus those with no stamp."""
    import datetime
    month = (now or datetime.datetime.now(datetime.timezone.utc)).strftime("%Y-%m")
    total, unknown = 0.0, []
    for d in sorted(Path(runs_dir).iterdir()) if Path(runs_dir).is_dir() else []:
        if not d.is_dir():
            continue
        cost = d / "cost.json"
        if not cost.exists():
            if stamp_month(d.name) in (None, month):
                unknown.append(d.name)
            continue
        c = json.loads(cost.read_text())
        start = (c.get("attempts") or [{}])[0].get("start") or ""
        if start.startswith(month):
            total += float(c["totalUsd"])
    return total, month, unknown


def family_of(job, cfg):
    """The one GPU family of the types the job launches on."""
    families = sorted({t.split(".")[0] for t in job.get("instance_types", cfg["instance_types"])})
    if len(families) != 1:
        raise SystemExit(f"{job['name']}: instance types of {families or 'no'} families; one GPU family per run")
    return families[0]


def worst_usd(job, cfg, usd_per_hour):
    attempts = int(job.get("max_attempts", cfg["max_attempts"]))
    hours = (float(job["max_minutes"]) + BOOT_MINUTES * attempts) / 60
    ebs = cfg["root_volume_gb"] * cfg["ebs_gp3_usd_gb_month"] / 730
    return hours * (usd_per_hour + ebs)


def check(job_path, runs_dir, usd_per_hour, cfg, now=None):
    """`usd_per_hour` None: the planning price of the job's family."""
    job = tomllib.loads(Path(job_path).read_text())
    if job.get("max_minutes_scope") != "job":
        return [f"{job_path}: max_minutes_scope is not \"job\", so max_minutes does not bound the job"], None
    ledger, route = ledger_of(job["name"])
    family = None
    if usd_per_hour is None:
        family = family_of(job, cfg)
        if family not in USD_PER_HOUR_BY_FAMILY:
            return [f"{job_path}: no planning price for GPU family {family}; give --usd-per-hour"], None
        usd_per_hour = USD_PER_HOUR_BY_FAMILY[family]
    if not Path(runs_dir).is_dir():
        # A missing runs dir would count as $0 spent and pass every rule.
        return [f"{runs_dir}: no pulled-runs directory; pull the runs or give --runs"], None
    by, total, problems = spent(runs_dir, ledger)
    w = worst_usd(job, cfg, usd_per_hour)
    month, month_name, unknown = month_total(runs_dir, now)
    if ledger in LEDGER_CAPS:
        task, cap, stop = LEDGER_CAPS[ledger]
        rules = [(f"{task} ledger: spent ${total:.2f} + worst ${w:.2f} <= cap ${cap:.2f}", total + w <= cap),
                 (f"{task} ledger: spent ${total:.2f} < ${stop:.2f} (S3 hard stop)", total < stop)]
    else:
        rules = [(f"route {route}: spent ${by[route]:.2f} + worst ${w:.2f} <= cap ${ROUTE_CAP[route]:.2f}",
                  by[route] + w <= ROUTE_CAP[route]),
                 (f"GM-730 total: spent ${total:.2f} + worst ${w:.2f} <= ${NO_NEW_JOB:.2f} (S3 no new job)",
                  total + w <= NO_NEW_JOB)]
        if route == "gte":
            rules.append((f"R3: spent ${total:.2f} + worst ${w:.2f} <= ${R3_SKIP:.2f} (S3 R3 skipped)",
                          total + w <= R3_SKIP))
    rules.append((f"month {month_name}: pulled ${month:.2f} + worst ${w:.2f} <= ${MONTH_LIMIT:.2f} "
                  f"(${KILL_SWITCH:.0f} kill switch less its lag margin)", month + w <= MONTH_LIMIT))
    rules.append((f"month {month_name}: every pulled run of the month has cost.json (missing: {unknown or 'none'})",
                  not unknown))
    problems += [f"refused: {text}" for text, ok in rules if not ok]
    return problems, {"job": job["name"], "ledger": ledger, "route": route, "spentByRoute": by, "spentTotal": total,
                      "worstUsd": w, "family": family, "usdPerHour": usd_per_hour,
                      "monthTotal": month, "month": month_name, "monthUnknown": unknown,
                      "rules": [{"rule": t, "pass": ok} for t, ok in rules]}


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check")
    c.add_argument("--job", required=True, type=Path)
    c.add_argument("--runs", type=Path, help="pulled runs (default: config.toml local_runs)")
    c.add_argument("--usd-per-hour", type=float, help="default: the planning price of the job's GPU family")
    a = ap.parse_args(argv)
    cfg = tomllib.loads(GPU_CONFIG.read_text())
    runs = a.runs or gmesh_data.expand(cfg["local_runs"])
    problems, info = check(a.job, runs, a.usd_per_hour, cfg)
    if info:
        priced = f"family {info['family']}" if info["family"] else "--usd-per-hour"
        print(f"{info['job']}: ${info['usdPerHour']:.2f}/h ({priced}), worst ${info['worstUsd']:.2f}")
        for r in info["rules"]:
            print(f"{'pass' if r['pass'] else 'REFUSED'}: {r['rule']}; month {info['month']} total "
                  f"${info['monthTotal']:.2f} of the ${KILL_SWITCH:.0f} kill switch")
        if info["monthUnknown"]:
            print(f"month total excludes {len(info['monthUnknown'])} pulled runs without cost.json: {info['monthUnknown']}")
    for p in problems:
        print(p)
    print(f"budget {a.job.name}: {'REFUSED' if problems else 'ok'}")
    return REFUSED if problems else 0


if __name__ == "__main__":
    sys.exit(main())
