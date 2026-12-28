# GM-795: how the QAT reranker does on GDScript (measurement)

Design: `docs/design/GM-795-gdscript-rerank-read.md` (sections 4, 5, 6.1, 9.1). Set: `docs/results/gm-795-gdscript-eval.md`
(frozen; every query, target, corpora and variants file and both snapshot hashes were re-checked against it before the run).
Branch tip at run time: 3d235917. Driver: `eval/embedding/gm795_gdscript_read.py --decide-on python`, seed 795,
10,000 resamples, paired bootstrap stratified by corpus. Delta = candidate minus base, in points, 95% CI.

Arms: OFF = embedding order (jina int8 structured); L6 (beta 20.0) and QAT (beta 5.0), K = 30, shipped betas, no GDScript fit.
Header rule: `python` (the product's rule from 4.45; arms "-fixed") is the decision text (owner decision 5); `shipped` (pre-4.45 brace
rule) is context. 300 positives and 75 absent queries (lovecraft-td 200 + 50, Pixelorama 100 + 25). No mechanical queries.

## Verdict (section 5, as the driver computes it): NO EXCEPTION

| rule | value (QAT-fixed minus L6-fixed, pooled) | bound | pass |
|---|---|---|---|
| R1 MRR delta, lower 95% bound | +1.4 (point +3.2, CI [+1.4, +5.0]) | >= -5.0 | yes |
| R2 r@10 delta, point | +2.3 (CI [+0.7, +4.2]) | >= -3.0 | yes |
| R3 CW positives delta, point | -3.3 (CI [-6.1, -0.7]) | <= +3.0 | yes |
| C1 warning identical in all arms, CW absent delta | 0 queries differ; CW absent +0.0 [+0.0, +0.0]; 76.00 in every arm | exactly 0 | yes |
| C2 top row differs, L6-fixed vs QAT-fixed | 159 queries (116 positives) | > 0 | yes |

QAT's MRR is above L6's with the whole CI above 0, so the "QAT significantly worse" branch is far away too.

## Pooled, decision text (header rule `python`), NL

| arm | r@10 | MRR | misled | CW pos |
|---|---|---|---|---|
| OFF | 32.67 | 19.59 | 0.00 | 83.67 |
| L6-fixed | 42.33 | 32.01 | 1.28 | 70.67 |
| QAT-fixed | 44.67 | 35.19 | 2.25 | 67.33 |

| comparison | d r@10 | d MRR | d misled | d CW pos |
|---|---|---|---|---|
| QAT - L6 | +2.3 [+0.7, +4.2] | +3.2 [+1.4, +5.0] | +1.0 [-0.4, +3.6] | -3.3 [-6.1, -0.7] |
| L6 - OFF | +9.7 [+5.7, +13.8] | +12.4 [+9.0, +15.9] | +1.3 [+0.0, +4.2] | -13.0 [-17.4, -8.7] |
| QAT - OFF | +12.0 [+8.1, +16.1] | +15.6 [+12.2, +19.2] | +2.2 [+0.0, +5.8] | -16.3 [-20.8, -12.1] |

Misled is not gated (section 5): the warning is the same in every arm, so it can only rise when a warned page's top row turns right.

## Per corpus, decision text

| corpus | arm | r@10 | MRR | misled |
|---|---|---|---|---|
| lovecraft-td (200 + 50) | OFF | 30.50 | 18.30 | 0.00 |
| | L6-fixed | 40.00 | 31.88 | 1.85 |
| | QAT-fixed | 43.00 | 34.44 | 3.39 |
| Pixelorama (100 + 25) | OFF | 37.00 | 22.17 | 0.00 |
| | L6-fixed | 47.00 | 32.27 | 0.00 |
| | QAT-fixed | 48.00 | 36.67 | 0.00 |

| corpus | comparison | d r@10 | d MRR | d misled |
|---|---|---|---|---|
| lovecraft-td | QAT - L6 | +3.0 [+1.0, +5.6] | +2.6 [+0.5, +4.8] | +1.5 [-0.4, +5.4] |
| | L6 - OFF | +9.5 [+4.7, +14.4] | +13.6 [+9.4, +18.0] | +1.9 [+0.0, +6.1] |
| | QAT - OFF | +12.5 [+7.7, +17.6] | +16.1 [+11.9, +20.5] | +3.4 [+0.0, +8.8] |
| Pixelorama | QAT - L6 | +1.0 [+0.0, +3.1] | +4.4 [+1.2, +7.9] | +0.0 [+0.0, +0.0] |
| | L6 - OFF | +10.0 [+3.1, +17.3] | +10.1 [+4.4, +15.9] | +0.0 [+0.0, +0.0] |
| | QAT - OFF | +11.0 [+4.6, +18.2] | +14.5 [+8.6, +20.8] | +0.0 [+0.0, +0.0] |

CW positives, QAT - L6 per corpus: lovecraft-td -2.0 [-5.2, +1.0], Pixelorama -6.0 [-11.7, -1.0].

## Context: the pre-fix (`shipped`) header rule

| arm | r@10 | MRR | misled | CW pos |
|---|---|---|---|---|
| L6 (shipped rule) | 41.33 | 30.95 | 1.33 | 71.67 |
| QAT (shipped rule) | 44.33 | 34.67 | 1.14 | 67.33 |

| comparison | d r@10 | d MRR | d misled | d CW pos |
|---|---|---|---|---|
| QAT - L6 (shipped rule) | +3.0 [+1.0, +5.2] | +3.7 [+2.0, +5.6] | -0.2 [-0.7, +0.0] | -4.3 [-7.2, -1.7] |
| L6-fixed - L6 (the 4.45 header fix) | +1.0 [+0.0, +2.3] | +1.1 [+0.1, +2.2] | -0.1 [-0.3, +0.0] | -1.0 [-2.5, +0.3] |
| QAT-fixed - QAT (the 4.45 header fix) | +0.3 [+0.0, +1.0] | +0.5 [-0.6, +1.7] | +1.1 [-0.1, +3.7] | +0.0 [-1.7, +1.7] |

The QAT-over-L6 gain is the same on either text. The header fix helps L6 a little and QAT not measurably.
Header-cut subset (100 of 300 positives whose expected symbol's body differs between the rules), QAT-fixed - L6-fixed:
r@10 +2.0 [+0.0, +5.0], MRR +4.1 [+1.6, +7.1], CW pos -3.0 [-7.0, +0.0].

## Reported, not gated: best beta on this set (in-sample, decision text)

L6: best r@10 at beta 40 (42.67; MRR 30.99, against 32.01 at the shipped 20; its MRR peak is at 10, 32.34).
QAT: best at 5.0, the shipped value (r@10 44.67, MRR 35.19). QAT's scores are on the same scale for GDScript as elsewhere.

## Controls

- C1: passed (see the verdict table). C2: passed, 159 top rows differ.
- The driver did not STOP; no check was worked around. Its only warning is an all-NaN slice in the body-cut subset's CW-absent column (that subset has no absent queries).
- Model files: the reranker onnx sha256 values the driver read equal the pins in `core-embed/src/rerank.rs` (L6 `c80a8b34...`, QAT `9eb66866...`).

## Machine and timings (Intel Mac, load from other jobs on the machine throughout; load average 5 to 130)

`uptime` at start: 02:55, load 37.7 26.3 14.3. Each step: `/usr/bin/time -p`, seconds. The reranker steps ran `cargo test -p g-mesh-embed --lib`
(debug build) with RUSTUP_TOOLCHAIN 1.100.1. `rust-l6-python` ran in the first launch (its import then failed on a missing cache
directory; the import was rerun from the same logits, other steps were skipped as already done).

| step | real | user | sys |
|---|---|---|---|
| embed int8-structured, Pixelorama / lovecraft-td | 244.12 / 572.58 | 792.35 / 2062.43 | 3.56 / 7.04 |
| embed fp32, Pixelorama / lovecraft-td | 140.89 / 578.12 | 535.01 / 2126.40 | 2.02 / 7.14 |
| embed int8, Pixelorama / lovecraft-td | 182.89 / 638.09 | 641.76 / 2223.05 | 2.64 / 7.75 |
| embed gte-small, Pixelorama / lovecraft-td | 61.62 / 434.16 | 232.74 / 1217.89 | 1.12 / 5.25 |
| Rust dump L6, `python` | 466.25 | 1099.00 | 28.65 |
| Rust dump L6, `shipped` | 346.75 | 1002.66 | 4.14 |
| Rust dump QAT, `python` | 343.77 | 1030.01 | 4.18 |
| Rust dump QAT, `shipped` | 284.41 | 923.12 | 4.33 |
| pair dump + import, each of the four | 4 to 7 | 3 to 5 | 0.5 to 0.8 |
| driver | 34.76 | 33.52 | 1.54 |

user above real means the process was running on several cores; no step shows real far above user. Raw log: `.data/g-mesh/GM-795/s23/summary.txt` (not committed).
The embedding runs (four arms per corpus) were not made by the earlier slices; this slice made them with `g-mesh-eval debug-embed-eval run`.

## Caveats (open findings from the freeze; each is paired-neutral: both rerankers read the same queries and expected sets)

1. lovecraft-td has 0 positives in the "other" stratum: all 22 variable/constant/enum targets were skipped by the authors. Its read covers functions and types only (Pixelorama keeps 5 of 10).
2. About 9 of author B's 25 absent queries repeat an author-A topic, so the lovecraft-td absent side has fewer independent topics than 50.
3. B's expected sets are estimated to still miss about 5 equal answers (3 of 36 sampled B positives missed one; A 0 of 8, C 0 of 7). A missed answer lowers both arms alike.
4. Three query pairs share one expected set (`ltd-g118`/`ltd-g145`, `ltd-g164`/`ltd-g166`, `ltd-g019`/`ltd-g087`), so the bootstrap's independence is slightly optimistic.
5. Two queries (`ltd-g047`, `ltd-g120`) have one more one-line forwarder than the 3-symbol cap holds.
6. Beta is not fitted for GDScript; the shipped betas apply. Absolute values are low (OFF r@10 32.7) because the corpora are large and the queries do not name the symbols; read the deltas, not the levels.

## Recommendation for GM-743 (the owner decides)

By section 5's rule the verdict is NO EXCEPTION: R1, R2 and R3 all pass with a wide margin (the MRR lower bound is +1.4 against a floor of -5.0, r@10 is +2.3 against -3.0, and CW positives fall by 3.3 against a ceiling of +3.0 in the wrong direction), and C1 and C2 hold. QAT is not merely not worse than L6 on GDScript, it is better on MRR in both corpora (CIs above 0) and on r@10 in lovecraft-td. So make QAT the default reranker for all languages, as GM-743 plans, with no GDScript exception. The caveats above do not change this: none can favour one reranker over the other, and the only wide interval is Pixelorama's r@10 (+1.0, lower bound 0.0). One thing to note for GM-743: the "misled" rate (a warning on a page whose top row is right) rises slightly with QAT, +1.0 [-0.4, +3.6] pooled; it is a by-product of a better top row under an unchanged warning, not a regression.
