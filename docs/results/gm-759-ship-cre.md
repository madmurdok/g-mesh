# GM-759 results: CRE ship gates (D6 stack, D7 latency, M3, M10), jina l6 beta 20 vs 40

Slice S45, branch `feat/GM-759-ship-cre`, code HEAD `36d70c3d`. Scratch: `<scratchpad>/gm759s45/` (logs, JSON, per-query JSONL). Machine: 8 CPUs, shared with other sessions; load average was 7-200 through the run (listed per step).

`PY=.data/g-mesh/g-mesh-data/gm730/venv-probe/bin/python`, `W=.data/g-mesh/g-mesh-eval-data/v2/work`, CRE run `runs/gm737-cre-full-int8sq-structured`, all from the repo root.

## Verdicts

| gate | verdict |
|---|---|
| D6 stack gate (CRE l6 beta 40 + CRE floors vs jina l6, shipped floors) | **FAIL** on R2 (go) and R5 (rust, typescript, pooled); R1, R3 and the quality lower bounds pass. Owner decision needed |
| D7 latency (+10% rerank-on, +25 ms rerank-off) | **NOT MEASURED** (index never became ready under load; see below) |
| M3 cross-platform vectors | **NOT MEASURABLE here** (only macOS x86_64 available; no reference-vector test exists) |
| M10 re-embed time | **NOT MEASURED** (same cause as D7) |

## 1. Jina l6 beta 20 vs 40 (shipped jina stack, Rust CE cache `rerank_cache_gm700_rust`)

FIT: `gm462_ce_enriched.py --ce l6-quint8 --fit-only --arms ship --cache-dir $W/rerank_cache_gm700_rust` (FIT NL, 639 queries, K=30). `gm462_ce_enriched.py` has no fixed-beta/TEST option (`--fit-only` stops at the FIT grid), so TEST comes from `gm461_learned_verdict.py --ce l6 --beta B --cache-dir $W/rerank_cache_gm700_rust` (table T1 "held-out", arm F4 = blend order, shipped floors).

| beta | FIT NL r@10 | FIT NL MRR | TEST (held-out) NL r@10 | TEST NL MRR | TEST name r@10 | TEST name MRR |
|---|---|---|---|---|---|---|
| 20 | 0.672 | 0.451 | 68.13 [65.29, 71.03] | 45.81 [43.18, 48.51] | 96.47 | 88.80 |
| 40 | 0.668 | 0.455 | 67.50 [64.62, 70.43] | 46.33 [43.70, 49.04] | 96.47 | 87.55 |

FIT-tuned beta on the Rust cache is 20 (FIT r@10 0.671865109, MRR 0.450651640; log `gm759s28/fit_jina_l6.log`). Paired bootstrap, seed 759, 10,000 resamples, beta 20 minus beta 40 (`boot_jina20_vs_jina40.log`): NL pooled CW pos +0.4 [-1.0, +1.9], NL pooled misled -0.9 [-3.0, +1.0]; name pooled CW pos -1.7 [-3.1, -0.5], name pooled misled -0.1 [-0.1, -0.0]; CW absent exactly 0. Beta 20 vs 40 is a wash on TEST (+0.63 r@10, -0.52 MRR, inside the CIs).

## 2. Rerank betas and floors

| stack | beta | FIT NL r@10 | FIT NL MRR | grid | source |
|---|---|---|---|---|---|
| jina l6 | 20 | 0.672 | 0.451 | interior of 0-320 | `gm759s28/fit_jina_l6.log` |
| CRE l6 | 40 | 0.809 | 0.573 | interior (80: 0.804/0.583) | `gm759s28/fit_cre_l6.log` |
| CRE qat | 10 | 0.827 | 0.624 | interior (20: 0.822/0.613) | `gm759s28/fit_cre_qat.log`, `betas.json` |

CRE held-out (TEST) at those betas, CRE floors:

| stack | NL r@10 | NL MRR | name r@10 | name MRR |
|---|---|---|---|---|
| CRE l6 beta 40 | 81.53 [79.03, 83.99] | 58.26 [55.64, 60.92] | 97.92 [96.74, 98.97] | 90.52 [88.67, 92.36] |
| CRE qat beta 10 | 83.00 [80.60, 85.32] | 62.69 [60.05, 65.26] | 97.59 [96.39, 98.64] | 91.12 [89.24, 92.92] |

Floors (`gm759s8/constants.json`, M2): CRE name-fit go 0.38, python 0.50, rust 0.44, typescript 0.48 (default 0.38); jina keeps its shipped 0.57 / 0.59 / 0.57 / 0.53 (go / python / rust / typescript). Known from M2: CRE rust held-out misled 4/90 = 4.4% at 0.44, above the 3% budget (largest floor with misled <= 3% is 0.39).

## 3. D6 stack gate, paired bootstrap seed 759, 10,000 resamples

Commands (scratch `run.sh`): `gm461_learned_verdict.py --work $W --cache-dir <cache> --ce <l6|qat> [--st-runs runs/gm737-cre-full-int8sq-structured --floors-json cre_floors.json] --beta B --per-query-out pq_*.jsonl`, then `gm452_paired_bootstrap.py --base-stack pq_jina_bX.jsonl --stack pq_cre_*.jsonl --base-arm F4 --stack-arm F4 --seed 759 --resamples 10000`. Delta = candidate minus base, points; positive CW / misled is worse. Base is today's stack as D6 defines it (jina, l6 beta 40, shipped floors); beta 20 (the jina beta this task ships) is shown beside it. Machine state per step is in `summary.txt` (`time -p` real/user/sys: 54-66 s real, user 48-54 s, i.e. CPU-bound, not waiting; load 18-206 at start).

Candidate CRE l6 beta 40, CRE floors:

| rule (GM-741 shape) | vs jina beta 40 | vs jina beta 20 | bound | pass |
|---|---|---|---|---|
| R1 NL pooled CW pos | -12.6 [-16.6, -8.7] | -13.1 [-16.9, -9.1] | upper <= +2.0 | yes |
| R2 NL CW pos go / python / rust / typescript | +4.9 / -21.9 / -17.4 / -18.2 | +3.8 / -20.6 / -16.1 / -21.0 | point <= +3.0 | **no (go)** |
| R3 name pooled CW pos | -4.0 [-7.1, -1.2] | -2.4 [-5.4, +0.7] | upper <= +2.0 | yes |
| R5 name misled go / python / rust / typescript | -3.2 / -0.3 / +2.7 / +4.2 | -3.0 / -0.2 / +2.8 / +4.1 | point <= +1.0 | **no (rust, typescript)** |
| R5 name pooled misled | +1.6 [-0.8, +3.9] | +1.6 [-0.7, +4.0] | upper <= +2.0 | **no** |
| R4 (CW absent = 0) | not a control: floors change (D6) | | | n/a |

CRE qat beta 10 vs jina beta 40 (`boot_cre_qat_vs_jina40.log`): R1 -15.7 [-19.7, -11.7] pass; R2 +0.0 / -24.5 / -20.5 / -19.9 pass; R3 -5.2 [-8.5, -2.1] pass; R5 per language -3.2 / -1.9 / +2.6 / +4.3 fails rust and typescript; pooled +1.2 [-1.1, +3.6] fails (upper > +2.0).

Reranked r@10 / MRR lower bound >= -1 pt: the stack bootstrap tool has no per-query r@10 or MRR, so no paired interval was computed. Unpaired approximation (CRE lower CI minus jina upper CI, vs jina beta 40): NL r@10 +8.60, NL MRR +6.60, name r@10 -0.96, name MRR -0.97. Against jina beta 20 the name MRR approximation is -2.10 (point estimate +1.72). Unpaired bounds are conservative; a paired run needs a tool change, which this slice did not make.

Per-query controls: the base arm reproduces GM-461 F4 numbers (gm461 control 1 skipped for non-base arms by design; control 2b printed as skipped). Candidate and base differ on top-1 for many queries (CW pos deltas up to 24 points), so the A/B measures something.

## 4. D7 latency and M10 re-embed: not measured

Driver: `eval/embedding/gm464_latency.py`, extended in this slice with arms `jina`, `cre`, `jina-off`, `cre-off` (one binary, `G_MESH_EMBED_MODEL`, weights by `EMBED_DIR_<EMBEDDER>` as `G_MESH_MODEL_DIR`, one `G_MESH_HOME` per embedder, rerank `l6` at the variant's pinned beta) and `READY_TIMEOUT`. Binary: `cargo build --workspace --release` of this branch (release `g-mesh` built in 398 s real, plugins in 512 s).

What happened, all with the arm order of design section 4:
1. Run 1: plugin binaries absent (only `g-mesh` was built), daemon reported "plugin binary has not been built"; every arm waited its 3600 s timeout (10 arms, ~10 h). My mistake: the driver exits 0 when an arm errors, so `set -e` did not stop it.
2. Run 2 (plugins built): prep arm hit `READY_TIMEOUT=900` at phase `structural` (rust semantic pass: 2000.6 s in the daemon log under load 36-108); 10 more arms failed the same way (~2.5 h).
3. Run 3 (`READY_TIMEOUT=10800`): jina prep reached phase `embedding` with 11,213 of 18,060 texts embedded after 10,803 s real (`time -p` real 10803.41, user 3.23, sys 7.22: the driver waited; the daemon was doing the work, `embeddings [semanticPass]: 7095 texts ... 5261.6 s`, public tier 5752 candidates 2048.1 s, private tier 3975 candidates 1028.1 s). Load average 43-66 throughout, against the design's gate of 1-min load < 4. The index holds 17,374 jina vectors (`jina-embeddings-v2-base-code+int8+structured`), so the jina home is nearly done but not usable as a ready baseline.

Consequence: no p50/p95/RSS/first-call figure exists for any arm, and the M10 re-embed (jina home re-embedded to CRE) was not started. Verdict for D7 and M10: not measured, no number reported. Further: the daemon's python plugin has no pyright on PATH (a semantic pass failure, not related to latency, but it means the corpus is not fully semantic). To finish, rerun `run3.sh` on a quiet machine (about 1 h index and embed per embedder at low load), the driver change is committed.

## 5. M3 cross-platform vectors: not measurable

Needs macOS aarch64, Linux x86_64/aarch64, Windows x86_64. This host is macOS x86_64 only; no reference-vector fixture or heavy test for M3 exists in the repo (`grep` for the 0.9999 bound and platform tests: none). Nothing was substituted. The design (section 1) already states the int8 graph was verified on macOS x86_64 only.

## 6. F7 note

The Rust-vs-Python CE agreement control (Python logits vs Rust logits) did not run on CRE windows: no Python logits are cached for them. The CE is the same model as for jina windows, where agreement held.
