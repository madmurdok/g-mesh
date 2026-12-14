# GM-737 results: fine-tuned CodeRankEmbed (CRE-ft) vs the GM-730 J model

Verdict: **GO** under the pre-registered rule (G-A, G-B and the cost gates pass, load
gate never warned). Caveat on M12 below: the cost pass was not strictly under load 7.

Spec: `docs/design/GM-737-cre-finetune.md`. Pipeline: `eval/training/gm737/run_measure.sh`
(`pre`, `freeze`, `quant`, `eval`). Branch `feat/GM-737-cre-finetune` (3121c58e).
Owner decisions: no teacher, lr {1e-5, 2e-5}, GM-737 ledger cap $8.00 / hard stop $9.50,
month rule $45, QAT conditional by rule.

## M1-M13

| id | outcome |
|---|---|
| M1 | Cost Explorer December month-to-date (queried 2026-12-03, Dec 1-3): Budgets/Glue/DynamoDB/CloudWatch $0, KMS $0.046, Secrets Manager $0.019, S3 $0.030, Tax $0.02; no EC2 line yet (billing lag), so GM-738's $2.39 is not visible there. Pulled ledger $2.39 (every pulled run has cost.json). Room under $45 month rule and $50 kill switch: yes. Agreement with the ledger is therefore not confirmed, only not contradicted. |
| M2, M3, M5, M6, M9 | Code-slice items; covered by the passed verify slice. M6 also held on the GPU probe (finite losses, both grid configs and both final steps trained to completion). |
| M4 | C-0 laptop CPU dev MRR of unmodified CRE (CLS, prefix, 3,198 dev queries): **0.45697**; base int8 (GM-736 s7): 0.45068. |
| M7 | Not run: informational, no script exists in the pipeline and it is not a gate. |
| M8 | Not applicable: QAT not triggered. |
| M10 | J's v2 runs, CRE base int8 runs, jina int8, random, shuffled present. Both J and CRE-base runs carried a stale variant fingerprint (see Incidents) and were re-run on the six corpora; the originals are kept in `v2/work/runs-backup-gm737/`. |
| M11 | us-east-1: no spot capacity (10 fleets refused). us-west-2 g5.2xlarge (us-west-2c): obtained after 5 refused fleets per job, for both jobs. `verify-clean` clean before and after each job (one transient "spot request active" right after the grid job; the request was already `cancelled`, the re-run was clean). |
| M12 | Cost pass at load 5.4-13 (see Costs); the tool's load gate raised no WARN (one attempt, r2 of CRE-ft at load-after 13.0, was redone automatically). Strict "load < 7 throughout" was not met: load-before 5.4-7.0, load-after up to 10.9 on r3. |
| M13 | Probe: grid 1.283 s/step (1,288 steps, ETA 27.4 min per config; job ETA 55 min vs limit 125); final 1.284 s/step, shuffled 0.955 s/step; final job ETA 127.8 min incl. 72.8 min outside training vs limit 150. Section 4 estimates held (grid ~70 min est, 58.6 min actual; final ~90 min est, 80.9 min actual). |

## Stop rules

- S0 (pre): C-R1 max cosine distance 6.3e-12 (<= 1e-4) pass; C-R2 gate median 0.99574 vs GM-736 0.9957 +- 0.001 pass; grid TOMLs equal the generated ones; budget admits all three families.
- S1 base replica: epoch-0 dev MRR of both configs equals C-0 (diff 0.0 vs tolerance 0.003) pass.
- S4: selected config dev MRR 0.5636 >= 0.5448 pass.
- S5: shuffled control dev gain +0.0000 over epoch 0 (lower <= 0) pass; on v2 vs CRE base int8: dMRR -0.0001 (lower -0.0033), dr@10 -0.0008 (lower -0.0053), both lower <= 0, pass.
- S7: Q1 passed, no further quant steps.
- S8: G-A validity pass (controls pass; floor parity vs jina pass for go/python/rust; typescript is ungated).
- S2, S3, S6: no firing.

## Grid (dev MRR, 3,198 dev queries, same batches as J)

| config | epoch 0 | epoch 1 (best) |
|---|---|---|
| full-lr1e-5-a0 | 0.45697 | **0.56357** |
| full-lr2e-5-a0 | 0.45697 | 0.56305 |

Frozen: `full-lr1e-5-a0` (epoch 1), gain over base +0.1066 [0.0917, 0.1217], r@10 dev 0.7017 -> 0.8233. J's dev MRR 0.5448.

## GPU spend (GM-737 ledger)

| run | instance | hours | USD | outcome |
|---|---|---|---|---|
| gm737-cre-grid-f6945e740d03-20261202T2139 | g5.2xlarge us-west-2c | 0.977 | $0.899 | done (an earlier us-east-1 launch of the same job got no capacity, $0) |
| gm737-cre-final-9abed6e5ca11-20261202T2255 | g5.2xlarge us-west-2c | 1.349 | $1.242 | done |
| gm737-cre-qat | not launched | - | $0 | quant passed at Q1 |
| **total** | | **2.326** | **$2.141** | cap $8.00, hard stop $9.50 |

December month total after the jobs: $2.39 + $2.14 = $4.53 of $50. `budget.py` ran with the venv python
on the exact grid and final TOMLs before launch (worst case $2.56 and $3.18; all four checks pass).

## Quant path

Q0 (instance, signal only): C-P2 pass (int8 dev 0.5571 vs floor 0.5480).
Q1: R1 sweep alpha 0.3-0.7 s7 on the pulled fp32; best alpha **0.7**; gate on the frozen parity sample
passes (median 0.99563, p1 0.98698, size 139,242,905 B, Q-F ok: 60 MatMulInteger, 48 DynamicQuantizeLinear, 2 quantised Gather, 0 fp32 matmuls);
laptop C-P2 pass (int8 dev 0.56298 >= floor 0.54738; fp32 0.56367).
Q1b, Q2, Q3 (QAT): not run, because Q1 passed (the script runs Q1b only when Q1 misses; the spec table
also lists Q1b for a best alpha at the 0.7 edge, and Q1 passing makes it moot for the verdict, but it was not run).
Shuffled control quantised with the same recipe, alpha 0.7 (no selection).

## G-A: CRE-ft int8 vs jina int8 (D9), v2 pooled

| arm | r@10 [lo, hi] | MRR [lo, hi] | go / python / rust / ts r@10 | own false alarm % go/py/rust/ts |
|---|---|---|---|---|
| jina-v2-base-code-int8 | 0.608 [0.587, 0.630] | 0.380 [0.362, 0.397] | 0.68 / 0.66 / 0.42 / 0.68 | 4.1 / 0.0 / 8.7 / 6.1 |
| CRE-ft int8 | 0.776 [0.758, 0.794] | 0.549 [0.531, 0.568] | 0.85 / 0.83 / 0.63 / 0.79 | 1.1 / 13.0 / 3.6 / 7.2 |

| gate | result |
|---|---|
| Q1 r@10 lower > 0 | pass (+14.7 pts) |
| Q2 MRR lower > 0 | pass (+0.152) |
| Q3 worst language >= -10 | pass (typescript +10.6 pts) |
| Q4 confident-wrong | pass (-14.9 pts, upper -11.6) |
| Q5 false alarm | pass (delta -2.3 pts, upper +0.7 <= +5; go -2.8, python +2.7, rust -9.1, ts 0.0) |
| report verdict | Undecided only for "costs not measured"; costs below |

## G-B: CRE-ft int8 vs J (gm730-jina-full-int8-structured)

The report's own validity line fails on floor parity for a fine-tuned reference (expected, GM-730 M1);
the bounds are read from `report-gb.json` (`arms.<arm>.gates`).

| arm | r@10 [lo, hi] | MRR [lo, hi] | go / python / rust / ts r@10 |
|---|---|---|---|
| J | 0.733 [0.714, 0.753] | 0.501 [0.483, 0.520] | 0.84 / 0.80 / 0.54 / 0.76 |
| CRE-ft int8 | 0.776 [0.758, 0.794] | 0.549 [0.531, 0.568] | 0.85 / 0.83 / 0.63 / 0.79 |

| clause | threshold | measured | result |
|---|---|---|---|
| dMRR lower | > 0 | +0.033 (point +0.048) | pass |
| dr@10 lower | >= -1.0 pt | +2.5 pts (taken +2.45) | pass |
| Q5 upper vs J | <= +5 pts | point -1.1, upper +2.3 (go -1.6, python +4.3, rust -5.6, ts -1.4) | pass |
| Q3 / Q4 vs J | informational for D5a | worst language go +1.5 pts; confident-wrong -2.2 pts (upper +0.7) | pass |

## Informational arms (vs CRE base int8; validity line fails on floor parity, as above)

| arm | r@10 | MRR |
|---|---|---|
| CRE base int8 (rerun) | 0.670 | 0.453 |
| CRE-ft fp32 | 0.783 | 0.552 |
| CRE-ft int8 | 0.776 | 0.549 |
| CRE-ft int8 words-shuffled | 0.688 | 0.445 |

int8 cost of the recipe: -0.7 pt r@10, -0.003 MRR.

## Costs (measure_costs.sh, 3 interleaved rounds, g-mesh corpus)

| variant | pass s median | max RSS MB | size | query ms (n) |
|---|---|---|---|---|
| jina int8 | 432.2 | 525 | 164.5 MB | 8.31 (507) |
| CRE-ft int8 | 461.1 | 439 | 140.0 MB (139,954,554 B) | 18.68 (507) |
| ratio | 1.07x (<= 1.5) | 0.84x (<= 1.2) | 0.85x (<= 162 MB) | 2.25x (reported, not gated) |

Per-round timing, `uptime` load averages (1/5/15 min) at each measurement, from `costs/log.txt`:

| round | variant | real s | user s | sys s | load before | load after |
|---|---|---|---|---|---|---|
| r1 | jina | 443.4 | 1724.3 | 10.4 | 6.04 | 7.08 |
| r1 | CRE-ft | 463.0 | 1771.8 | 10.3 | 5.38 | 6.97 |
| r2 | jina | 434.7 | 1687.2 | 10.1 | 6.97 | 8.04 |
| r2 | CRE-ft | 456.8 (attempt 2; attempt 1 521.9 s redone at load 13.0) | 1741.4 | 9.7 | 6.44 | 7.31 |
| r3 | jina | 427.3 | 1622.1 | 9.9 | 5.68 | 6.77 |
| r3 | CRE-ft | 549.6 | 2113.7 | 13.3 | 6.77 | 10.92 |

user/real is 3.8-3.9 everywhere (the process was computing, not waiting). Start uptime of the pass (09:12):
`load averages: 6.07 7.39 11.76`; end (10:11): `10.69 10.52 11.17`. Whole-pass `real 3512.7 user 12724.8 sys 79.3`.
Timing round r3 for CRE-ft is a load outlier; the median (461.1 s) is unaffected, and the ratio stays below 1.5x
even if the worst round were used (549.6 / 432.2 = 1.27x). Machine load at other stages: pre 3.26 / 25.88 / 31.45;
freeze 5.91 / 4.04 / 3.91; quant start 234.32 / 120.65 / 56.05 (laptop heavily loaded by other jobs, no timing taken);
eval (final run) start 6.67 / 9.05 / 13.42; eval end 10.13 / 10.40 / 11.12.

## Go / no-go

| clause | result |
|---|---|
| G-A pass (D9 vs jina int8, Q1-Q5, lower dr@10 and dMRR > 0) | pass |
| G-B dMRR lower > 0 vs J | pass (+0.033) |
| G-B dr@10 lower >= -1 pt vs J | pass (+2.5 pts) |
| G-B Q5 upper <= +5 pts vs J | pass (+2.3 pts) |
| Cost: pass time <= 1.5x jina int8 | pass (1.07x) |
| Cost: max RSS <= 1.2x | pass (0.84x) |
| Cost: size <= 162 MB | pass (140.0 MB) |
| Load gate never warned | yes (0 WARN) |
| S5 / S8 validity | pass |

**GO** (`go_rule.py` exit 0). Owner decision for the M12 caveat: the load gate reported no warning, but the
strict "load < 7 throughout" of M12 was not met (load-after up to 10.9). The cost margin is large (1.07x vs 1.5x
on the median; 1.27x on the worst round), so a quiet re-run is very unlikely to flip the verdict; if the owner
wants the pre-registered quiet condition honoured literally, read this as "GO pending a quiet cost re-run".
Query latency is 2.25x jina's (18.68 vs 8.31 ms), reported, not a gate.

## Pre-registered expectations

1. Dev: CRE epoch 0 (0.4570) above jina's 0.4310: yes; best epoch 1: yes (both configs).
2. v2 MRR within +-0.03 of J: no, CRE-ft is above J by +0.048 (0.549 vs 0.501).
3. Q5: expected a fail vs jina int8; it passed (-2.3 pts, upper +0.7). Python rose (+2.7 vs jina, +4.3 vs J, own rate 13.0%), go and rust fell.
4. int8 vs fp32 within -1.0 pt r@10 and -0.010 MRR: yes (-0.7 pt, -0.003).
5. Size ~139 MB: 140.0 MB (0.85x); pass time 1.07x; query ms 2.25x.

## Incidents

- No spot capacity in us-east-1 for the grid job (10 fleets refused, no instance, $0); relaunched with `--region us-west-2`, both jobs obtained a g5 there after a few refused fleets.
- No release binary existed in the worktree; built `cargo build --release -p g-mesh --features embed-eval` (no code change).
- The first `eval` run failed at "v2 runs": `eval/embedding/v2/work` symlinks into `.data/g-mesh/g-mesh-eval-data/v2/work` pointed at the pre-move path `ClaudeProjects/g-mesh-eval-data/...`. Repaired the 14 dangling symlinks to `.data/g-mesh/g-mesh-eval-data/v2/stored/` (data side, outside git).
- Reports then refused J's and CRE-base-int8's stored runs ("run with a different definition"): `variants.toml` model paths moved with the data root, which changed the variant fingerprint. The model bytes are unchanged (J's `model.onnx` sha256 6c9f475d..., `tokenizer.json` b01c78a9... match the pins in `variants.toml`). Re-ran both arms on all six corpora under the current definition (originals backed up) and re-ran `eval` in full. Numbers in this doc are from the re-run.
- The three final TOMLs (`eval/gpu/jobs/gm737-cre-final*.toml`) and the registered arm rows in `eval/embedding/variants.toml` written by `freeze` and `eval` are committed with this doc.

## Artifacts

Run dirs under `$GMESH_DATA/gpu-runs/gm737-cre-{grid-f6945e740d03-20261202T2139,final-9abed6e5ca11-20261202T2255}`;
pipeline output `$GMESH_DATA/gm737/measure/` (`summary.txt`, `s0.json`, `quant/`, `report-{ga,gb,cs,info,costs}.json`, `costs/`, `go_rule.txt`);
frozen config `$GMESH_DATA/gm737/final_configs.json`.
