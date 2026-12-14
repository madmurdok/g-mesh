# GM-763 teacher screen: results

Design: [GM-763-teacher-screen.md](../design/GM-763-teacher-screen.md). Eval v2 FIT only (TEST untouched, C3 pass), zero-shot,
structured node text, paired bootstrap seed 763 x 10,000 resamples. Reference for the go rule: CRE-ft fp32.

## Decision

**No-go for every gated arm (G1, G2, G3 fail for all three; G4 passes).** No step 2. The pooled NL r@10 of the best
teacher is 3.7 pts below CRE-ft fp32 (upper bound -1.1), far from the +3.0 lower-bound requirement. Borderline does not
apply (G1 point is negative). The scorer's verdict reads `invalid` because C4 failed (below); the no-go does not depend on it.
nomic-embed-code is not the winner, so the owner question Q5 (it cannot be fine-tuned in budget) does not arise.

## Per-arm FIT results (pooled; r@10 / MRR with paired deltas, 95% CI)

| arm | NL r@10 | NL MRR | NL r@10 vs CRE-ft fp32 | NL MRR vs CRE-ft fp32 | NL r@10 vs jina int8 | name r@10 | name r@10 vs CRE-ft fp32 |
|---|---|---|---|---|---|---|---|
| T-q06 (gated) | 0.579 | 0.350 | -20.4 [-23.6, -17.2] | -19.9 [-22.4, -17.3] | -2.7 [-5.7, +0.2] | 0.977 | +1.0 [-0.0, +2.1] |
| T-q06-web (info) | 0.550 | 0.322 | -23.2 [-26.5, -20.0] | -22.7 [-25.4, -20.1] | -5.6 [-8.6, -2.6] | 0.985 | +1.8 [+0.9, +2.9] |
| T-q4 (gated) | 0.745 | 0.498 | -3.7 [-6.4, -1.1] | -5.1 [-7.6, -2.7] | +13.9 [+11.0, +16.8] | 0.985 | +1.9 [+0.9, +2.8] |
| T-nec (gated) | 0.737 | 0.523 | -4.6 [-7.1, -1.9] | -2.6 [-4.9, -0.2] | +13.1 [+10.2, +16.0] | 0.992 | +2.6 [+1.6, +3.7] |
| T-x-ws (C4 control, on T-q06) | 0.583 | 0.342 | -19.9 | -20.7 | | 0.924 | -4.2 [-5.7, -2.8] |
| CRE-ft fp32 (ref) | 0.782 | 0.549 | | | | 0.966 | |
| jina int8 (ref) | 0.606 | 0.377 | | | | 0.930 | |

MRR vs jina int8 (NL): T-q06 -2.6, T-q06-web -5.5, T-q4 +12.1, T-nec +14.7 pts. All teachers lose to CRE-ft on NL; on
name lookup all beat it (G4 passes).

## FIT NL r@10 by language (delta vs CRE-ft fp32, pts)

| arm | go | python | rust | typescript |
|---|---|---|---|---|
| T-q06 | 0.651 (-21.2) | 0.617 (-23.4) | 0.349 (-26.0) | 0.698 (-10.7) |
| T-q06-web | 0.603 (-26.0) | 0.549 (-30.3) | 0.385 (-22.5) | 0.664 (-14.1) |
| T-q4 | 0.822 (-4.1) | 0.811 (-4.0) | 0.515 (-9.5) | 0.832 (+2.7) |
| T-nec | see report.json | | | -0.7 |
| T-nec deltas | -5.5 | -8.0 | -4.1 | -0.7 |
| CRE-ft fp32 | 0.863 | 0.851 | 0.609 | 0.805 |

(T-nec absolute per-language r@10 are in `report.json`; its deltas are above.)

## Go rule

| arm | G1 (NL r@10 lb >= +3.0) | G2 (NL MRR lb > 0) | G3 (every language >= -3.0) | G4 (name lb >= -2.0) | outcome |
|---|---|---|---|---|---|
| T-q06 | fail (lb -23.6) | fail | fail | pass | no-go |
| T-q4 | fail (lb -6.4) | fail | fail (rust -9.5, go -4.1, python -4.0) | pass | no-go |
| T-nec | fail (lb -7.1) | fail (lb -4.9) | fail | pass | no-go |

## Controls

- C0 card reproduction: pass for all Qwen3 arms (n/a for nomic).
- C1 ranker parity vs `gm737-cre-full-fp32-structured`: pass, 0 unexcused of 2 top-10 swaps (equal-score ties, gin-c190), 0 rank diffs; numbers equal the stored run.
- C2 candidate-set sha: pass for all arms and corpora. C3 no held-out ids: pass (prep and every scored arm).
- **C4 broken arm: FAIL.** The words-shuffled control ran on the default base T-q06, not on the best gated arm. T-x-ws NL r@10 is 0.583 against T-q06 0.579 (needs a drop of more than 10 pts), so for Qwen3-0.6B the shuffled node text costs nothing on NL (name r@10 does fall 5.3 pts, 0.977 to 0.924). Random is 0.012 (as expected). Reading: the 0.6B model's NL ranking here appears insensitive to word order in node text; it does not contradict the no-go, since the teachers are far below CRE-ft. C4 was not rerun on T-q4 (`--c4-base T-q4`): every gate fails by more than 10 pts, so another encode could not change the decision.

## Floors (in-sample, informational)

FIT-fitted floors (3% budget), per language go/python/rust/typescript: T-q06 0.51/0.55/0.58/0.55; T-q06-web 0.44/0.47/0.49/0.47; T-nec 0.32/0.33/0.38/0.32. CW positives/absent/misled per arm are in `report.json` (`gm434`). Never shipped, not used in the decision.

## GPU run and spend

Job `gm763-teacher-screen`, run `gm763-teacher-screen-5ca1c9fa7afe-20261214T1538`, one attempt, instance i-048c32d27f243f22f
(g5.2xlarge spot, us-east-1f), all 5 steps exit 0, wall 16.5 min (0.275 instance-hours), **$0.242** per `cost.json`
(spot $0.2388 + EBS $0.0029), against a ~$1.4 cap. Laptop scoring 120 s (machine load average ~510 at start, so the
laptop timing is not a throughput figure). The launcher has no estimate mode beyond `--dry-run` (manifest only); the
job's 90-minute cap at $0.8676/h bounds the spend at ~$1.4.

Data: run `$GMESH_DATA/gpu-runs/gm763-teacher-screen-5ca1c9fa7afe-20261214T1538`, prep `$GMESH_DATA/gm763/prep`,
scores `$GMESH_DATA/gm763/score/{report.json,summary.txt,runs/}`.

## Step 2

Not applicable (no-go).
