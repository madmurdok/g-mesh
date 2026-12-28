# GM-797 results: rows and sections a plugin-only change selects

Task tip `b74b609c` (branch `refactor/GM-797-core-tests-on-fake-plugin`), base `release-4.45.0` (`75301f34`).

## Method

- Rows: `scripts/test-plugin-spawns.txt` of the base (`git worktree add --detach .worktrees/g-mesh/GM-797-m release-4.45.0`, removed after) against the task tip. Counted with awk over non-comment lines; a row is "spawning" when its plugin column is not `none`.
- Selection: in each of the two trees, for each plugin a one-path diff `plugins/<p>/src/lib.rs` written to a file, then `scripts/test-select.sh [--narrow] --paths-from <file>` (each tree runs its own script and map), and `scripts/test-sections.sh filter core-spawns-<p>` for the modules in the narrowed selector (`it` alternation entries plus `lib` entries).
- Test counts: GM-797/S29 verify (`nextest list -p g-mesh -E <filter>`), before at `75301f34`, after at `31389764`. These count tests the filter selects, not only those that spawn (the design's 186 / 153 / 114 / 99 / 107 are the latter).
- No test was run for this slice.

## 1. Rows of `scripts/test-plugin-spawns.txt`

| | Before | After |
|---|---|---|
| Total rows | 115 | 92 |
| Spawning rows | 95 | 17 |
| `none` rows | 20 | 75 |

Rows listing each plugin (a row can list several):

| Plugin | Before | After |
|---|---|---|
| typescript | 68 | 6 |
| rust | 68 | 12 |
| python | 52 | 5 |
| gdscript | 44 | 1 |
| go | 48 | 7 |

## 2. Plugin-only diff, `--narrow` (what `scripts/test-local.sh` runs)

The selector words are identical before and after (`plugin-<p> core-spawns-<p>`; for go only `core-spawns-go`). What changed is what `core-spawns-<p>` holds.

| Plugin | Modules before | Modules after | Tests selected before | after | Core sections reached before | after |
|---|---|---|---|---|---|---|
| typescript | 68 | 6 | 423 | 28 | core-it, core-daemon | core-it |
| rust | 68 | 12 | 378 | 96 | core-it, core-daemon | core-it, core-daemon |
| python | 52 | 5 | 290 | 65 | core-it, core-daemon | core-it |
| gdscript | 44 | 1 | 268 | 1 | core-it, core-daemon | core-it |
| go | 48 | 7 | 291 | 74 | core-it, core-daemon | core-it |

Modules = `it` entries + `lib` entries in the filter. Before, every plugin's filter carried the lib modules `daemon::member_name_collision_tests` and `daemon::plugin_host::registry::tests` (typescript also `plugin_host::process::tests`, rust also `unlinked_usages_tests`), which is what reached core-daemon. After, only rust keeps a lib module (`daemon::unlinked_usages_tests`).

Without `--narrow` (CI-style) a plugin-only diff selects `plugin-<p>` plus every core section (core-it, core-scripts, core-mcp, core-daemon, core-cli, core-graph, core-rest), before and after, identical. This task does not change it (design section 3, question 2).

## 3. Against the acceptance criteria

- Spawning rows: 17, not the target of 16 (down from 95). The owner accepted 17 ("Принять 17 (Recommended)"): two modules stay in core on purpose because their checks are visible only to core. Met as accepted.
- Rows measurably below 115: 92 (-23, -20%); the design target was at most 90, so 2 above it: the extra spawning row and one extra `none` row (design section 2.1.1 lists the three extra rows).
- A plugin-only change selects fewer core sections: met for 4 of 5 plugins (typescript, python, gdscript, go go from core-it + core-daemon to core-it alone). Not met for rust, which still reaches core-it and core-daemon through `daemon::unlinked_usages_tests`, which stays on purpose (rust walk plus scripted fake-lsp).
- Selected tests per plugin drop 15x (typescript), 3.9x (rust), 4.5x (python), 268x (gdscript), 3.9x (go).
