# ts-fresh-gm788: fresh blind TypeScript NL query set (GM-788)

Frozen by GM-788/S18: every file of this directory except `work/` (git-ignored) is listed with its sha256 in `SHA256SUMS` (`shasum -a 256 -c SHA256SUMS` from this directory). A later change is a logged deviation applied to every arm (D3 step 7).

- Process: GM-460 section 5 (docs/design/GM-460-enlarged-nl-eval.md), target-first sampling then blind authoring. Sizing from GM-735 section 4 (~420 TS positives, ~20% absent).
- Seed: **788** (`sample_targets.py --seed 788`), `--exclude eval/embedding --exclude eval/embedding/confirm --exclude eval/embedding/v2/new` (v1, confirm, GM-460 stage 2).
- Corpora and pins: excalidraw @ 1acf66edabc2ac5bbd4aed0714aed7dca7cc2aab (snapshot sha256 3c7bcb46...dca4d), task-tracker-mcp @ 35237c8bab17c6b9bf1939d0a06e9e5d1c36bf4f (snapshot sha256 6e2381ba...74041ff). Both snapshots match the protocol shas (`--expect-sha256`).
- nest (NestJS, MIT) @ ae947f4d266fce1cc198a70fb145b73a69748d55, snapshot sha256 3665d68c198030e47e907343cb19c09b10e0f52d6999c073257193d2f9124041 (22452 nodes, 6229 embeddable, indexer 5+91bb4be42943a1b5). Indexed by `make_snapshot.sh`'s steps with `PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin` so no TypeScript language server is found: with vtsls on PATH the whole-project semantic pass gets no answer to any question (each times out at 10 s) and runs to its deadline (hours; GM-788/S7 and S15). The snapshot then has no semantic pass (`semanticPassAt` empty). The sampler reads only `nodes`, which the semantic pass does not change; it only adds linked edges.
- nest targets: `sample_targets.py --corpus nest --seed 788 --count 195 --skip-path '^(sample|integration)/' --expect-sha256 3665d68c...9124041`, no `--exclude` (no earlier study has a nest corpus, so the set is disjoint from v1/confirm/v2 by construction). `--skip-path` drops NestJS's demo apps (`sample/`) and e2e apps (`integration/`), which `TEST_PATH` does not cover. 195 = ~150 positives x 1.3, the v2 oversampling rule, so authors can skip. Frame: fn 3228 / type 403 / other 106; list: 118 fn / 58 type / 19 other (6/3/1 exact; first 150 rows 90/45/15).
- Frame left after exclusion: excalidraw fn 2275 / type 1 / other 23; task-tracker-mcp fn 3 only. The 6/3/1 strata therefore run out and the sampler gives the slots to functions (GM-460 deviation 3): the excalidraw target list (527 rows) is 503 fn / 1 type / 23 other.
- Counts (computed from the files at the freeze):

  | corpus | positives | absent | overlap = false | targets used | skips | positives by target kind (fn / type / other) |
  |---|---|---|---|---|---|---|
  | excalidraw | 417 | 102 | 394 / 417 | #1-#527 | 96 | 409 / 0 / 8 |
  | task-tracker-mcp | 3 | 2 | 3 / 3 | #1-#3 | 0 | 3 / 0 / 0 |
  | nest | 150 | 38 | 147 / 150 | #1-#151 | 1 | 91 / 45 / 14 |
  | total | **570** | **142** | 544 / 570 | | 97 | 503 / 45 / 22 (88% / 8% / 4%) |

  S16 rewrote 52 excalidraw absent queries and dropped exc-f694. Skipped targets: `targets/<corpus>.skips.jsonl`. Kind mix: the v2 TypeScript queries are 72% / 22% / 6%; nest alone is 61% / 30% / 9%, the pooled set is function-heavy because the excalidraw frame has one type left after exclusion. Report TypeScript metrics per corpus or per kind stratum, not only pooled.
- Ids: positives `<exc|ttm|nest>-f<NNN>`, NNN = target number (shape fixed by parity: odd phrase, even sentence); absent `-f601..`. Fixed before authoring.
- Authoring: 8 excalidraw blind agents (target ranges 1-66, 67-132, ... 463-527, quota 52/53 each, 12-13 absent each) and 1 task-tracker-mcp agent; authors saw only D3 rules, the checkout and their target rows. No search_code / embedding.
- Checks (S1/S2, excalidraw and task-tracker-mcp): `check_queries.py --seed 788 --disjoint-from eval/embedding --disjoint-from eval/embedding/confirm --disjoint-from eval/embedding/v2/new`: errors 0 for both corpora. Disjointness (own script): 0 of 525 query texts repeat an old text; 0 first-expected (target) or extra expected symbols appear in any old expected set; 420 unique targets. `confirm/check_targets.py` was not run (it is hard-wired to the old target dirs).
- Caveat recorded before the freeze (S2; resolved by S18 below): no near-duplicate review (`v2/neardup.py`) and no harness resolve step were run; 5 positives list extra acceptable symbols; a few absent derivations rest on weak grep evidence (exc-f629, exc-f694, exc-f703). Every query in this set is fresh, so none belongs to the FIT side of any id-hash split.
- Freeze checks (GM-788/S18, fresh verifier), on all three corpora:
  - `check_queries.py <corpus> --eval-dir eval/embedding/ts-fresh-gm788 --seed 788 --disjoint-from eval/embedding --disjoint-from eval/embedding/confirm --disjoint-from eval/embedding/v2/new`: errors 0 each (`nest` was added to its PREFIX/LANGUAGE maps).
  - Harness resolve step `g-mesh debug-embed-eval check --eval-dir eval/embedding/ts-fresh-gm788` (no daemon, reads the snapshots only): every gold of 5 / 519 / 188 queries resolves and is embeddable.
  - Near-duplicates (token Jaccard, positives against positives and absent against absent, over this set plus v1, confirm and v2, all corpora; absent also against all positives): 0 pairs at 0.5 or more after the fixes below.
  - Disjointness: 0 query texts repeat an earlier one; 0 of 596 expected entries is in an earlier expected set or consumed target prefix (39 rows sit in the unconsumed tails of earlier target lists, which `sample_targets.py --exclude` allows by design).
- Pre-freeze fixes by S18 (all before any arm ran on this set):
  - nest-f002, nest-f027, nest-f082, nest-f130: the extra identical copies were recorded as `Type`; set to the snapshot kind (`Function`, `Variable`), which made them resolve.
  - nest-f003: the second expected entry repeated the platform-express path; it is the identical platform-node copy.
  - nest-f137: 'register handler for RFC 5323 verb' matched four symbols (core, node, fastify and the interface); narrowed to 'fastify route for RFC 5323 verb'.
  - ttm-f601 (absent): 'notify external URL when task completes' was a near-duplicate of ttm-a01 (0.50); new topic, time-zone display, proven absent by grep.
  - nest-f603 (absent): 'expose Prometheus metrics endpoint' was a near-duplicate of gin-a15 (0.50); new topic, Excel import, proven absent by grep.
  - nest-f047: 'decode raw transport message into packet' was a near-duplicate of exc-f385 (0.50); reworded to 'decode inbound wire value into packet object', same target.
