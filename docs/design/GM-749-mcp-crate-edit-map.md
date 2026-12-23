# GM-749: `g-mesh-mcp` crate extraction, edit map

Step 5 of [GM-718](GM-718-core-crate-decomposition.md) (sections 2.4, 3.3). Template: GM-748
(`g-mesh-embed`, merge `ba271339`). Recon on `release-4.41.0` at `eba9c08e`.

**Blocking findings: none.** **New owner decision: none.** The two risks section 2.4 names are
already resolved or resolve mechanically (sections 2 and 3 below). One note for the orchestrator,
not a decision: `docs/results/GM-744-core-build-baseline.md` "Gate for step 5" found that step 4
cut core-only edits by only ~0.3 s and that build time alone does not justify step 5. The owner's
GM-718 decision 1 ("Все четыре сразу") keeps step 5 in scope; the acceptance rerun reports the gain
whatever it is.

## 1. Files that move

All of `core/src/mcp/**` moves to a new crate `core-mcp/` (package `g-mesh-mcp`, lib
`g_mesh_mcp`), with `git mv`, keeping the tree shape:

| from | to |
|---|---|
| `core/src/mcp/mod.rs` | `core-mcp/src/lib.rs` |
| `core/src/mcp/<file>.rs` (49 files: `anchor.rs` ... `wire_golden_tests.rs`) | `core-mcp/src/<file>.rs` |
| `core/src/mcp/{find_definition,find_implementations,get_dependencies,query_shapes,instructions,wire_golden_tests}/*.rs` | `core-mcp/src/<same dir>/*.rs` |
| `core/src/mcp/testdata/**` (`search_code_golden.json`, `wire_golden/*.txt`, 35 files) | `core-mcp/src/testdata/**` |

**Will arrive from GM-735, move with mcp** (branch `feat/GM-735-nl-no-match-verdict-port`; the
implement slice starts after it merges and rebases first):
`core/src/mcp/nl_verdict.rs`, `nl_verdict_model.rs` (generated), `nl_verdict_tests.rs` (planned in
its design note, not on the branch yet), `testdata/nl_verdict_parity.json`, and its edits to
`mod.rs`, `search_code.rs`, `similarity.rs`. GM-735's `core-embed/src/rerank.rs`/`ce_text.rs` edits
stay where they are. Its generator `eval/embedding/gm735_nl_verdict_export.py` writes
`RS_PATH = ROOT / "core/src/mcp/nl_verdict_model.rs"` and `FIXTURE_PATH = ... "core/src/mcp/testdata/nl_verdict_parity.json"`
(lines 38-39 on the branch): both become `core-mcp/src/...`, and its module docstring (lines 8-9).
Any `include_str!` the new test adds is rewritten like the ones in section 4.3.

**Stays in `core`:** `daemon` (incl. `daemon/mcp_host.rs`, the only production `McpHost` impl,
and the daemon tests that already moved up in GM-745), `cli` (incl. `cli/plugin_check` and
`cli/embed_eval`, which call into mcp), `shim`, `ingest`, `watcher`, `language_servers`,
`main.rs`, `build.rs`, `core/tests/**`. They are mcp's callers, not its dependencies (section 2).

`core/src/lib.rs`: `pub mod mcp;` becomes `pub use g_mesh_mcp as mcp;` (GM-718 decision 4, the
facade), exactly like `pub use g_mesh_embed as embedding;`. Every `crate::mcp::...` in daemon/cli
and every `g_mesh::mcp::...` in `core/tests/it` keeps compiling unchanged.

## 2. Dependency direction

### mcp -> lower crates only

`python3 scripts/module-cycles.py --layers --include-tests` (test code included) prints
`ok: no upward crate edges`; its `CRATE_MAP` already maps `mcp -> g-mesh-mcp`. `--edges
--include-tests` gives mcp's out-edges (non-test/test counts):

`mcp -> config 0/2, embedding 32/44, gc 1/0, graph 42/7, index_health 0/2, indexing_status 15/0,
ipc 3/1, knobs 0/14, languages 4/6, model 29/0, paths 1/0, plugin_manifest 23/23, project_detect
3/0, protocol 12/4, storage 84/6`

That is base (`config`, `indexing_status`, `ipc`, `knobs`, `paths`, `protocol`, the `log_role!`
macro), index (`gc`, `graph`, `index_health`, `languages`, `model`, `plugin_manifest`,
`project_detect`, `storage`) and embed (`embedding`). No edge to `daemon`, `cli`, `ingest`,
`watcher`, `shim` or `language_servers`; `grep -rnE "crate::(daemon|cli|ingest|watcher|shim|language_servers)\b" core/src/mcp`
is empty (the only `crate::semantic` hits are SQL string literals in `search_code.rs` tests).

External crates mcp uses: `anyhow`, `base64` (1 file), `g-mesh-wire` (`json-schema`), `rmcp`
(`server`, `macros`), `rusqlite`, `schemars`, `serde`, `serde_json`, `tokio`; dev: `tempfile`,
`tokio` `#[tokio::test]` (39), `g-mesh-embed` `testkit` (`pipeline::test_support` in
`search_code_wait_tests`, `wire_golden_tests`, `search_code_rerank_tests`).

### core -> mcp (the only direction)

`daemon::serve_forever` -> `mcp::serve_connection`; `daemon::front::serve_forever` ->
`mcp::front::serve_connection`; `daemon::mcp_host::DaemonHost` implements `mcp::McpHost` and
builds `mcp::MissingServers`; `daemon::registry` names `mcp::PathCoverage`;
`cli::plugin_check::{mod,expectations}` use `context::QueryCtx`, `query::{self, ToolAnswer}`,
`query_shapes::QueryShapes`, `session_hints::SessionHints`, `FindDefinitionParams`,
`FindImplementationsParams`, `GetDependenciesParams`, `SymbolQueryParams`, and the handler modules
`find_callers_callees`, `find_definition`, `find_implementations`, `find_references`,
`get_dependencies`; `cli::embed_eval` (`embed-eval` feature) uses `top_k_for_eval`,
`shipped_similarity_floor`. Tests: `daemon/{member_name_collision,unlinked_usages}_tests.rs` use
`query::test_support::Rendered`; `daemon/failed_language_tests.rs` uses
`instructions_test_support`. `core/tests/it/*` use `TRACE_CALLS_ENV`, `PROGRESS_INTERVAL_ENV`,
`INDEX_WAIT_CAP_ENV` (already `pub`).

**No cycle.** `McpHost` (GM-709) is the inversion point: mcp declares the trait, `core`'s
`DaemonHost` implements it and hands it to `serve_connection` as `Arc<dyn McpHost>`. GM-718 section
2.4 relied on exactly this, and it holds.

### Visibility changes this forces

Inside the new crate `pub(crate)` means g-mesh-mcp only, so every item core reaches becomes `pub`
(the compiler lists them; mark non-API ones `#[doc(hidden)]`): modules `context`,
`find_callers_callees`, `find_definition`, `find_implementations`, `find_references`,
`get_dependencies`, `query`, `query_shapes`, `session_hints`, plus anything they expose to
`cli::plugin_check`; the two `#[cfg(feature = "embed-eval")] pub(crate) use` re-exports in
`lib.rs`.

**Test helpers across the boundary (GM-718 decision 3, testkit).** `query::test_support` and
`instructions::test_support` (re-exported as `instructions_test_support`) are `#[cfg(test)]`
today; core's daemon tests use them, and `cfg(test)` of g-mesh-mcp is off when core's tests
build. Gate both `#[cfg(any(test, feature = "testkit"))]` + `#[doc(hidden)] pub`, add `testkit = []`
to g-mesh-mcp, and add `"g-mesh-mcp/testkit"` to core's `testkit` feature (core's self
dev-dependency already turns that on for its tests). `host_fake` is used only inside mcp: stays
`#[cfg(test)]`.

**`embed-eval` feature.** `lib.rs:99-102` and `search_code.rs:281` are
`#[cfg(feature = "embed-eval")]`. g-mesh-mcp gets `embed-eval = ["g-mesh-embed/embed-eval"]`;
core's `embed-eval` adds `"g-mesh-mcp/embed-eval"`.

### g-mesh answers

| question | call | answer |
|---|---|---|
| who imports `g_mesh::mcp` | `get_dependencies(core/src/mcp/mod.rs, Incoming, depth 1)` (resolved to module `g_mesh::mcp`) | mcp's own files; `daemon/{mod,front,mcp_host,registry}.rs`, `daemon/{member_name_collision,unlinked_usages}_tests.rs`; `cli/plugin_check/expectations.rs` (+`/tests.rs`), `cli/embed_eval.rs`; `core/tests/it/{multi_project_front,daemon_log_lines,replay_progress,index_wait_progress,first_query_after_walk}.rs`. Not truncated. |
| what an mcp test file imports | `get_dependencies(core/src/mcp/instructions/tests.rs, Outgoing)` | `g_mesh::{storage,languages,indexing_status,model,embedding,plugin_manifest,project_detect}`, `mcp::{host_fake,instructions::test_support}`, `rusqlite`, `anyhow`: no daemon. |
| implementors of `McpHost` | `find_implementations(McpHost)` | `mcp::host_fake::FakeHost`, `mcp::host_tests::Recording`, `daemon::mcp_host::DaemonHost`. |
| callers of `mcp::serve_connection` | `find_callers(id 64c6...)` | `daemon::serve_forever` only. |
| callers of `mcp::front::serve_connection` | `find_callers(id 92a2...)` | `daemon::front::serve_forever` only. |
| refs to `QueryCtx` | `find_references(QueryCtx, files)` | 109 refs; outside mcp: `cli/plugin_check/{mod,expectations}.rs`, `daemon/{member_name_collision,unlinked_usages}_tests.rs`. |
| refs to `SessionHints` / `QueryShapes` | `find_references(..., files)` | outside mcp only `cli/plugin_check/{mod,expectations}.rs` / `cli/plugin_check/mod.rs`. |
| refs to `GMeshMcpServer` | `find_references(GMeshMcpServer, files)` | 20 refs, all in `core/src/mcp/**` (daemon/ingest hits are doc comments). |
| refs to `MissingServers` | `find_references(MissingServers, files)` | mcp + `daemon/mcp_host.rs`. |

`get_dependencies(g_mesh::mcp, Outgoing)` returned an empty list (a module anchor gives no
outgoing walk); the out-edges above come from `module-cycles.py --edges` and grep instead. The
`find_references` answers carried `semanticTier: absent` (method calls through variable receivers
not covered); the type-level questions asked here do not depend on them.

## 3. The three daemon-reaching tests

GM-718 section 2.4 predates GM-745 (`f22fd365`, "drop upward test edges ... (B3, B4)"), which
already did this work:

| test file (2.4) | state now | goes |
|---|---|---|
| `mcp/member_name_collision_tests.rs` | moved whole to `core/src/daemon/member_name_collision_tests.rs` | stays in core (daemon lib tests); needs `query::test_support` via `testkit` (section 2) |
| `mcp/unlinked_tests.rs` | its daemon-reaching half moved to `core/src/daemon/unlinked_usages_tests.rs`; what is left uses only `graph`, `model`, `protocol`, `storage` | moves with mcp (`core-mcp/src/unlinked_tests.rs`, `#[path]` from `unlinked.rs`) |
| `mcp/instructions/tests.rs` | daemon-reaching cases moved to `core/src/daemon/failed_language_tests.rs`; the rest runs on `host_fake::FakeHost` and reads `plugins/*/plugin.toml` only | moves with mcp; `instructions/test_support.rs` moves too and is shared with core through `testkit` |

No test needs a new McpHost fake. None of the moving tests spawns a plugin: the one spawn-map
row, `lib:mcp::instructions::tests none`, says it only reads `plugin.toml`.

## 4. Non-source sites

### 4.1 `CARGO_PKG_VERSION` and serverInfo

Sites: `core/src/mcp/front.rs:282` (`FrontServer::get_info`) and `core/src/mcp/mod.rs:864`
(`GMeshMcpServer::get_info`): `Implementation::new("g-mesh", env!("CARGO_PKG_VERSION"))` (the task
text's `:279`/`:824` are stale). After the move they expand to g-mesh-mcp's version.

Keep them as they are and rely on the workspace lockstep, the way base/index/embed already do:
`core-mcp/Cargo.toml` says `version = "4.41.0"`, and `scripts/cut-release.sh`'s
`check_workspace_versions` refuses a release whose member manifest differs from `core/Cargo.toml`
once `core-mcp/Cargo.toml` is in `OTHER_WORKSPACE_MANIFESTS`. Pin it with a test in the binary's
crate: `core/tests/it/mcp_e2e.rs:121` and `multi_project_front.rs:166` already read
`info.server_info`; add `assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"))` to both
(`env!` there is g-mesh's). Control: set core-mcp's version to `9.9.9`, both fail. Passing the
version in (constructor argument or an `McpHost` method) was considered; it changes two
signatures for what the lockstep check already guarantees, so not proposed.

Version bump procedure: the batch's "bump version" commit edits every workspace manifest by hand;
`core-mcp/Cargo.toml` joins that list (the cut-release check catches a miss).

### 4.2 Heavy-list rows (`.config/nextest.toml:126-131`)

Six rows `binary_id(g-mesh) & test(=mcp::response_bound_tests::<name>)` become
`binary_id(g-mesh-mcp) & test(=response_bound_tests::<name>)` (precedent row 132:
`binary_id(g-mesh-index) & test(=link::...)`). Names: `every_single_hop_implementation_page_fits_the_ceiling`,
`every_caller_page_fits_the_ceiling`, `every_reference_page_fits_the_ceiling`,
`every_callee_page_fits_the_ceiling`, `paging_through_byte_cut_pages_returns_every_row_once`,
`every_files_answer_fits_the_ceiling`. Rows 135/180/191 name `g-mesh::it` tests: unchanged.
After CI, `scripts/test-heavy-report.py` must list all six as matched.

### 4.3 Path macros inside the moved files

Files go one directory up (`core/src/mcp/x.rs` -> `core-mcp/src/x.rs`); `CARGO_MANIFEST_DIR` goes
from `core/` to `core-mcp/` (same depth under the repo root).

| site | now | after |
|---|---|---|
| `query_shapes.rs:82-85` `include_str!` | `"../../../plugins/<p>/plugin.toml"` | `"../../plugins/<p>/plugin.toml"` |
| `search_code_rerank_tests.rs:705` `include_str!` | `"../../../core-embed/src/testdata/rerank_parity.json"` | `"../../core-embed/src/testdata/rerank_parity.json"` |
| `search_code_rerank_tests.rs:25` `GOLDEN` (joined to `CARGO_MANIFEST_DIR`) | `"src/mcp/testdata/search_code_golden.json"` | `"src/testdata/search_code_golden.json"` |
| `wire_golden_tests.rs:62-63` | `.join("src/mcp/testdata/wire_golden")` | `.join("src/testdata/wire_golden")` |
| `instructions/tests.rs:56,76,86`, `instructions/test_support.rs:29` | `CARGO_MANIFEST_DIR/../plugins/...` | unchanged (same depth) |

### 4.4 Paths inside the moved code

`crate::mcp::X` -> `crate::X`; base modules (`config`, `indexing_status`, `ipc`, `knobs`, `paths`,
`protocol`) -> `g_mesh_base::`; `crate::log_role!` -> `g_mesh_base::log_role!` (10 sites); index
modules (`gc`, `graph`, `index_health`, `languages`, `model`, `plugin_manifest`, `project_detect`,
`storage`) -> `g_mesh_index::`; `crate::embedding::X` -> `g_mesh_embed::X`. Careful: `crate::model`
is the index's graph model (`g_mesh_index::model`), not `g_mesh_embed::model`.
`crate::config::EmbeddingConfig` is in `core-base/src/config/mod.rs` -> `g_mesh_base::config`.
Same style as core-embed (explicit crate paths, no glob aliases).

### 4.5 Spawn map

- `scripts/test-plugin-spawns.txt:122` `lib:mcp::instructions::tests none` ->
  `lib:instructions::tests none` (lib rows of a split crate carry the crate-relative module path,
  as nextest names them); header comment adds g-mesh-mcp.
- `scripts/test-plugin-spawns.sh:173` `PREFIX` adds `"g-mesh-mcp": "lib"`; the generated header
  (line ~241) names g-mesh-mcp.
- `core/tests/it/plugin_spawn_map.rs` rule (c): add `"core-mcp/src"` to the lib-test roots
  (line ~352) and to the doc comment (line ~16).

### 4.6 `scripts/module-cycles.py`

`CRATES` and `CRATE_MAP` already contain `g-mesh-mcp` / `"mcp": "g-mesh-mcp"`: no edit there. Add
`"g_mesh_mcp": core-mcp/src` to `FACADE_CRATES` (line ~200) so `pub use g_mesh_mcp as mcp;` is
read as the mounted module `mcp` (the `MOUNT`/`REF` regexes are built from that dict), and the
docstring's crate list. Check after: `--layers --include-tests` still `ok`, and `--edges` shows
the same mcp out-edges as section 2.

### 4.7 `scripts/test-select.sh`

- Line 187 `core/src/mcp/*) narrow: core-mcp core-it; else CORE` -> `core-mcp/src/*)` same
  actions; add `core-mcp/*) add "${CORE[@]}"` (Cargo.toml etc.; otherwise it falls to `full`).
  Both before the generic `core/src/* | core-index/src/* | core-embed/src/*` line.
- Header comment lines 31 and 41: `core/src/mcp/` -> `core-mcp/src/`, add a `core-mcp/` bullet
  like `core-embed/`'s.
- `core/tests/scripts/test_select_scripts.rs:151,156-157`: the sample paths
  `core/src/mcp/{mod,x,b}.rs` -> `core-mcp/src/{lib,x,b}.rs`; add a `core-mcp/Cargo.toml` -> every
  core section case.
- `core/tests/scripts/test_local_script.rs:281,293,337,363,382`: `paths_file(&["core/src/mcp/mod.rs"])`
  -> `core-mcp/src/lib.rs` (they assert the narrowed `core-it core-mcp` selection).

### 4.8 `scripts/test-sections.sh`

- Line 129 `core-mcp) 'package(g-mesh) & kind(lib) & test(/^mcp::/)'` -> `'package(g-mesh-mcp)'`.
- Line 133 `core-rest`: drop `mcp|` from `!test(/^(mcp|daemon|cli|graph|link)::/)` (g-mesh's lib
  has no `mcp::` tests any more; harmless if kept, but dead).
- Header comment (~line 25): `core-mcp` holds every test of g-mesh-mcp.
- `test-sections.sh check` fails on a package no section selects: the safety net for this edit.

### 4.9 CI and other scripts

- `.github/workflows/ci.yml`: the `tests: core-mcp` step (line 832) is unchanged (it runs the
  section). Nothing names crates by path. Note: the "shipped scope: `cargo test -p g-mesh`" step
  (line 908) stops running mcp's lib tests (they are g-mesh-mcp's now), as it already stopped for
  embed in GM-748; the section still runs them. Leave as is, same as GM-748.
- `scripts/check.sh:38` lints `-p g-mesh --all-targets --features embed-eval`; mcp's
  `embed-eval` code would no longer be linted with its tests. Add `-p g-mesh-mcp` with
  `--features g-mesh/embed-eval,g-mesh-mcp/embed-eval` (or a second line). Same gap exists for
  g-mesh-embed since GM-748; fixing both in one line is in scope.
- `scripts/cut-release.sh:256` `OTHER_WORKSPACE_MANIFESTS` += `"core-mcp/Cargo.toml"`.
- `core/tests/scripts/cut_release_plugin_versions.rs`: add `core-mcp` to the fixture repo
  manifests (~line 188) and crate dirs (~line 192), to the bumped-files list (~line 370), and a test
  `an_mcp_crate_version_that_differs_from_cores_is_refused` (copy of the embed one, ~line 482).
- `.github/workflows/release.yml:53` comment: add `core-mcp/Cargo.toml` to the lockstep list.
- `scripts/sql-sites.py`: add `core-mcp` to the default roots (line ~191) and docstring; mcp has
  0 SQL sites today, no `sql-sites.allow` line. `core/tests/scripts/sql_sites_script.rs:3,31,46`
  `CRATE_SRCS` gains `core-mcp/src` (its fixtures `mcp/*.rs` are synthetic, unchanged).
- `core/tests/it/module_boundaries.rs` `srcs()`: add `(core.join("../core-mcp/src"), "mcp/")`
  (array size 4), so lines 104/145 (`rel.starts_with("mcp/")`) still find `MAX_RESPONSE_BYTES`/
  `fit_budget` in mcp; its "must find something" assertion at 104 fails if this is forgotten.
- `Cargo.toml` (workspace): `members` += `"core-mcp"`. `Cargo.lock` regenerates.
- `core/Cargo.toml`: dependency `g-mesh-mcp = { path = "../core-mcp" }` with a one-line comment
  like embed's; features `embed-eval` and `testkit` forward to g-mesh-mcp; `schemars` is used
  only by mcp (0 files outside it) -> remove from core; `rmcp` stays (still used by
  `cli/plugin_check/expectations.rs` and two daemon tests); `base64`/`tokio` stay (used outside
  mcp). The `g-mesh-wire` `json-schema` feature and its comment ("its MCP tool schemas") move to
  core-mcp's manifest; core keeps a plain `g-mesh-wire` dependency.
- `core-mcp/Cargo.toml` (new, modelled on `core-embed/Cargo.toml`): `version = "4.41.0"`,
  `license`, `description`; `[features] embed-eval = ["g-mesh-embed/embed-eval"]`, `testkit = []`;
  deps `anyhow`, `base64 = "0.22"`, `g-mesh-base`, `g-mesh-index`, `g-mesh-embed`,
  `g-mesh-wire {features=["json-schema"]}`, `rmcp {2.2.0, server, macros}`, `rusqlite` (same
  features as core), `schemars = "1"`, `serde`, `serde_json`, `tokio` (the features mcp uses);
  dev-deps `tempfile`, `tokio` (`macros`, `rt-multi-thread`), `g-mesh-embed {features=["testkit"]}`.
  Let `cargo build`/`cargo test -p g-mesh-mcp` confirm the exact feature lists.

### 4.10 Eval scripts reading the current checkout

`eval/embedding/rerank_eval.py:468`, `shipped_floor_rates.py:50` (+docstring line 49),
`fusion_eval.py:417` read `core/src/mcp/similarity.rs` -> `core-mcp/src/similarity.rs`;
`gm735_nl_verdict_export.py` (from GM-735, section 1). Leave
`test_gm452_arms.py:1037` `OLD_SOURCES` alone: it reads a fixed old commit (`BEFORE = "efbdf7ff~"`).
Run the touched scripts' own python tests (`python3 -m pytest eval/embedding/test_*.py -k
<name>` or how GM-748 ran them).

### 4.11 Docs

Live docs only (GM-748 left historical design notes and `docs/architecture/*` paths alone):
- `docs/adr/0030-test-sections.md:19-49`: `core-mcp` is now `package(g-mesh-mcp)`, every test of
  g-mesh-mcp (`core-mcp/`, the MCP layer split out of core).
- `docs/adr/0031-local-test-runs.md:74`: `core/src/mcp/` -> `core-mcp/src/`.
- Comments in code/manifests that name the path as a live pointer (`plugins/*/plugin.toml:72`,
  `plugins/*/conformance/expect.toml`, `core/tests/it/plugin_check.rs:966`,
  `plugin_memory_limit.rs:232,565`): update the path, no behaviour change. Exception:
  `plugins/go/plugin.toml:72` stays as is. A `plugin.toml` edit counts as a plugin change in
  `cut-release.sh`'s plugin-version rule (lines 55-70) and would force a plugin bump for a comment.
  `conformance/expect.toml` files are fixtures and do not count, so those can be updated.
- `docs/results/GM-744-core-build-baseline.md`: new section "After step 5 (GM-749, g-mesh-mcp)"
  (section 5, step 9).

## 5. Implement steps (build green after each)

1. Wait for GM-735's merge into `release-4.41.0`; rebase/merge it into this branch. Re-run
   `git diff --stat` on `core/src/mcp` to catch any further file it added.
2. Create `core-mcp/Cargo.toml` and add `"core-mcp"` to workspace `members`; `git mv
   core/src/mcp core-mcp/src` then `git mv core-mcp/src/mod.rs core-mcp/src/lib.rs`.
3. Rewrite paths in the moved files (section 4.4) and the path macros (4.3); visibility and
   `testkit`/`embed-eval` gating (section 2). `cargo build -p g-mesh-mcp`, then
   `cargo test -p g-mesh-mcp --no-run`.
4. Core: `lib.rs` facade, `core/Cargo.toml` (dep, features, drop `schemars`). `cargo build -p
   g-mesh --features embed-eval`, `cargo test -p g-mesh --no-run --features embed-eval`
   (daemon tests need the testkit helpers).
5. Scripts and tests: 4.2, 4.5-4.9 (test-sections, test-select + its tests, spawn map, heavy rows,
   module-cycles, sql-sites, cut-release + its test, check.sh, module_boundaries).
6. serverInfo version pin (4.1) in `mcp_e2e.rs` and `multi_project_front.rs`.
7. Eval paths (4.10), docs (4.11).
8. Checks before verify: `scripts/check.sh` (fmt + clippy), `python3 scripts/module-cycles.py
   --layers --include-tests`, `python3 scripts/sql-sites.py --check scripts/sql-sites.allow`,
   `scripts/test-sections.sh check`, then `scripts/test-local.sh --base release-4.41.0`
   (selects `full`: Cargo.toml/scripts changed). Batch end: full CI on the release branch, then
   `scripts/test-heavy-report.py` on its JUnit (six rows matched).
9. Build-time rerun (acceptance): `docs/results/GM-744/measure-core-build.sh`, same method as
   step 4r (`COOLDOWN=60`, `LOAD_MAX`, target dirs `*.noindex`, 4 rounds per arm, toolchain
   1.100.1 as pinned now, record `uptime`/`time -p`). Arm A = the GM-749 merge, arm B = the
   release commit right before it. `TOUCHES` names `core/src/mcp/mod.rs`: use
   `core-mcp/src/lib.rs` in arm A (as step 4 swapped the embedding row). Write "After step 5"
   in `GM-744-core-build-baseline.md`.

Controls for the tests slice (candidates, pick 6-8): revert the heavy-row rename (heavy report
shows six unmatched), drop `core-mcp/src/*` from test-select (its script test fails), drop
`core-mcp/src` from `module_boundaries::srcs` (line 104 assertion fails), drop the version
assertion's lockstep (set core-mcp version 9.9.9: `mcp_e2e` fails), drop `core-mcp` from
`OTHER_WORKSPACE_MANIFESTS` (new cut-release test fails), drop `g-mesh-mcp/testkit` from core's
`testkit` (core daemon tests fail to build), revert the `core-mcp` section filter
(`test-sections.sh check` fails).
