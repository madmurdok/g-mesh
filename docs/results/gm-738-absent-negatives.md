# GM-738 results: absent-aware negatives for the fine-tuned embedder J'

Verdict: **no-go, stopped at S4 (dev gate) before the final job.** The absent
term did not move dev CW-absent at any lambda. No final job, no stage A, no D3
(matched false alarm or as-is), no stage B was run.

Design: `docs/design/GM-738-absent-negatives.md`.

## Setup

- Data: `absent-v1`. Owner amendment to M5, 2026-12-02, verbatim: "Идём с тем, что есть (Recommended)".
  Train 830 absent rows (go 186, py 320, rust 173, ts 151) instead of 4000;
  dev 133 pooled (47/44/23/19) instead of 600.
  Accepted risk: each absent row is seen ~6x per epoch; dev is noisy (133 rows,
  CW-absent steps of ~0.0075); a no-go cannot separate method from data volume.
- S0 (M2): false-absent 1/100, Wilson upper 5.45%, pass.
- Grid job `gm738-jabs-grid` (4 configs x 3 dev epochs 0-2, lambda 0 / 0.5 / 2 / 8).

## M1 / M6 / M7

- M1: Cost Explorer, November Spot + EBS = $13.60 vs ledger $13.77 (agrees,
  within 1.3%); December month-to-date GPU spend $0 before the first job; room
  under the $50 switch.
- M6 (C-J0): `abs-l0` epoch-1 dev MRR 0.54483 vs 0.5448 +- 0.003: pass (S1).
- M7: not reached (stage B never started).

## GPU cost

| run | instance | hours | USD | outcome |
|---|---|---|---|---|
| gm738 grid, us-east-1 g5 | none | 0 | 0 | no spot capacity (3 fleet attempts), no instance launched |
| gm738-jabs-grid-d5c635017e24-20261202T1400-w2 | g5.2xlarge, us-west-2c | 2.5778 | 2.3895 | done |

GM-738 total: $2.39 (cap $7.50, hard stop $9.00). Only g5 in us-west-2
(`--region us-west-2`) was used; no g6/g6e variants. `verify-clean` was clean
before the launch.

## Grid (dev MRR / pooled dev CW-absent)

| config | epoch 0 | epoch 1 | epoch 2 |
|---|---|---|---|
| abs-l0 | 0.4310 / 0.4039 | 0.5448 / 0.3296 | 0.5315 / 0.3811 |
| abs-l0.5 | 0.4310 / 0.4039 | 0.5462 / 0.3296 | 0.5330 / 0.4127 |
| abs-l2 | 0.4310 / 0.4039 | 0.5449 / 0.3409 | 0.5329 / 0.3517 |
| abs-l8 | 0.4310 / 0.4039 | 0.5475 / 0.3352 | 0.5323 / 0.3512 |

Selection (section 2.4, MRR band 0.010 below C-J0's best): winner abs-l0.5
epoch 1, dev MRR 0.5462, CW-absent 0.3296.

## Stop rules

- S0 pass; S1 pass (0.5448); S2, S3, S5, S6 not hit or not reached.
- **S4 fired:** winner vs abs-l0@1 pooled dev CW-absent gain 0.0000 (paired
  bootstrap lower = point = upper = 0.0, n 133); the rule needs upper < 0 and
  point <= -5 pts. The selected config's epoch-1 CW-absent equals abs-l0's
  exactly (0.3296), and no lambda lowered it at epoch 1 (l2 +0.0113, l8 +0.0056 vs abs-l0, i.e. 1-2 dev rows of 133). Epoch 2 of l2 and l8 is lower than
  abs-l0@2 (0.352 vs 0.381) but is not the selected epoch and is not the
  comparison S4 pre-registers.
- Per the design, the task reports "the absent term did not move dev"; option
  B of D1 (data source) is the next question. With 830 train rows (M5
  amendment) this no-go does not distinguish the method from data volume.

## Not run

Final job, C-P/S5, v2 runs, matched floors, stage A (J' vs J), D3 at matched
false alarm and as-is, stage B. Final TOMLs were not installed (freeze STOP).

Artifacts: `$GMESH_DATA/gm738/final_configs.json` (sha256
948223de72f190e2bd67bc1e951f448cf9e481ef5d12255afb9990eebd5149ca),
`$GMESH_DATA/gm738/measure/summary.txt`.
