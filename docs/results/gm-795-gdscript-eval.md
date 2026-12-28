# GM-795: GDScript NL eval set, freeze record

Design: `docs/design/GM-795-gdscript-rerank-read.md` (section 3, steps 6-7;
section 9.1 decision 3). Frozen by the verify slice GM-795/S22 before any arm
runs. Every hash and count below was computed from the files by script
(`sha256` of the bytes). The lovecraft-td files are private
(`~/Projects/ClaudeProjects/.data/g-mesh/GM-795/gd/`) and are listed by hash
and count only; nothing of their content is in this repository.

Authors: three blind agents, each given only the section 3.1 brief.
A = lovecraft-td targets #1-#130 (ids `ltd-g001..g100`, absent `g201..g225`),
B = lovecraft-td targets #131-#260 (ids `ltd-g101..g200`, absent
`g226..g250`), C = Pixelorama (ids `pxo-g001..g100`, absent `pxo-g101..g125`).
A used targets #1-#114, B #131-#242, C #1-#107; the rest are unused spares.

## Authored query files

| corpus | file | positives | absent | overlap = false (per author) | phrases / sentences | sha256 |
|---|---|---|---|---|---|---|
| lovecraft-td | private: `.data/g-mesh/GM-795/gd/queries/lovecraft-td.jsonl` | 200 | 50 | A 73/100, B 68/100 | 125 / 125 | `d424a050c10fb8cb1681e40526f8cb96c37c677432f0c043188759da9d3e3539` |
| pixelorama | `eval/embedding/gd/queries/pixelorama.jsonl` | 100 | 25 | C 60/100 | 63 / 62 | `59170343ca888320a90361bf07710ec36cfbbf939ef79f2456fad331a57ec724` |

## Target and skip files

| file | rows | sha256 |
|---|---|---|
| private: `gd/targets/lovecraft-td.jsonl` | 260 | `41372c3bd2c4e59cb5d6fa071248bf684b9b5fbfe5008f567e26db6fd444749b` |
| private: `gd/targets/lovecraft-td.skips.jsonl` | 26 | `76113ccc7368217fb25886f7197129e25c0c4bdccd06eb1dfd6acb069d5df4a7` |
| `eval/embedding/gd/targets/pixelorama.jsonl` | 130 | `3b73a3611869878df9e43e7caabe5198cba3075979db84a99ae989e9210ced1f` |
| `eval/embedding/gd/targets/pixelorama.skips.jsonl` | 7 | `f6bcb9e49e9ec6cd791c98a15984e7b085dc5fed6086075852601fbcf466e7af` |

## Private eval dir, other files

| file | sha256 |
|---|---|
| `gd/corpora.toml` | `a5b3f20e8280f73979349bad2e1d235fa9212cdc21526dc6ac941ae918c8fe03` |
| `gd/variants.toml` | `9007ad5eb358ed0d23fe99c37411137fcccae6328fcffb617f70cf6230e9aaf4` |
| `gd/queries/pixelorama.jsonl` | `59170343ca888320a90361bf07710ec36cfbbf939ef79f2456fad331a57ec724` |
| `gd/targets/pixelorama.jsonl` | `3b73a3611869878df9e43e7caabe5198cba3075979db84a99ae989e9210ced1f` |
| `gd/targets/pixelorama.skips.jsonl` | `f6bcb9e49e9ec6cd791c98a15984e7b085dc5fed6086075852601fbcf466e7af` |

## Snapshots

| corpus | revision | snapshot sha256 | nodes | embeddable |
|---|---|---|---|---|
| lovecraft-td | `5d3c6cd17947372bc40c50083c5cde7fa92cb953` | `5615dbc83e1f5fee9e4ef594e138f8dd64ee331740fb4ab56aaf01318a5af005` | 42952 | 16027 |
| pixelorama | `f335ce33ea7c1cf322b796b5f6282408cff25399` | `ccf9d30f95431e5fdfa9df33890b17b73729c13a7a44e218fad8c020e5ccb003` | 14190 | 6835 |

`eval/embedding/gd/variants.toml` is the symlink to `../variants.toml`; the
private `gd/variants.toml` is a copy with the same bytes.

## Checks run before freeze (GM-795/S22)

| check | result |
|---|---|
| `check_queries.py <corpus> --seed 795 --positives/--absent` (both corpora) | 0 errors |
| ids complete and unique, odd id = phrase (3-7 words), even = sentence (10-25) | pass, 375 ids |
| overlap = false at least half, per author | A 73, B 68, C 60 of 100 |
| targets used in order, no skipped target used, each target in its expected set | pass |
| `g-mesh-eval debug-embed-eval check --eval-dir <private gd>` | every gold of 250 + 125 queries resolves (control: a planted bad name is reported) |
| near-duplicates within the set (token Jaccard >= 0.5, positives and absent apart) | 0 pairs |
| absent proofs: every Pixelorama grep and every lovecraft-td grep re-run at the pin | all reproduce; hits read by hand |
| expected-set completeness, sample of 51 positives (36 B, 8 A, 7 C) | 3 missing equal answers, all in B, added |
| A/B collisions: same-name one-line forwarders across the corpus | 3 gaps (A) filled; 2 left at the 3-symbol cap |

## Changes made by the verifier

Each changed derivation ends with "Verifier (S22) added: ...".

- Expected symbols added (equally good answers): `ltd-g009` (+2 one-line
  forwarders), `ltd-g050` (+1 forwarder), `ltd-g047` (+1 command issuer),
  `ltd-g019` (+ the class, as `ltd-g087` lists for the same class),
  `ltd-g153`, `ltd-g197`, `ltd-g199` (+1 each, found by the completeness
  sample).
- Pixelorama absent derivations: prefixed with "Absent." (the checker needs
  the word); `pxo-g109`'s note corrects the "incidental hits" claim (the hits
  include real crash-detection code, which sends nothing).

## Open findings (not blocking; for the measure and the report)

1. **No "other"-stratum positives in lovecraft-td.** Authors A and B skipped
   all 22 variable/constant/enum targets they reached (Pixelorama keeps 5 of
   10). Several had a doc comment and an honest query. The lovecraft-td read
   covers functions and types only.
2. **Absent topics repeat across A and B.** About 9 of the 25 B absent
   queries share a topic with an A one (different wording, Jaccard < 0.5),
   so the lovecraft-td absent side carries fewer independent topics than 50.
3. **B's derivations are templated** ("implements the behaviour the query
   describes") and do not say what the code does; in the completeness
   sample 3 of 36 B queries missed an equal answer (A 0 of 8, C 0 of 7). The 64 unsampled B
   positives may carry a few more.
4. **Same expected set, two queries:** `ltd-g118`/`ltd-g145`,
   `ltd-g164`/`ltd-g166`, `ltd-g019`/`ltd-g087` (separately sampled
   targets that are twins of each other).
5. **3-symbol cap:** `ltd-g047` and `ltd-g120` each have one further one-line
   forwarder that does not fit in the expected set.
