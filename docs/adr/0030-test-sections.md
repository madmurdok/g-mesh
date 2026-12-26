# 0030. The test suite runs as named sections, defined in one script

## Status
Accepted 2026-10-09 (GM-540, owner review). Facts, measurements, options and
the edit map:
[`GM-540-GM-539-test-sections.md`](../design/GM-540-GM-539-test-sections.md).

## Context
CI ran the whole workspace suite in one `cargo nextest run` step that also
built it. On x86_64-darwin that step took 24m42s against a 25-minute bound,
about half of it the build, and the step's duration said nothing about which
part of the suite was slow. A failing or hung area could not be told apart
from the rest without downloading the log. GM-539 also needs units it can
select by changed paths.

## Decision
We split the suite into 14 named sections, each a nextest filterset over the
whole workspace, held in `scripts/test-sections.sh`: `core-it`,
`core-scripts`, `core-mcp`, `core-daemon`, `core-cli`, `core-graph`,
`core-rest`, `sdk`, `sdk-lsp`, `plugin-typescript`, `plugin-rust`, `plugin-python`,
`plugin-gdscript`, `wire` (which also holds `g-mesh-walk` and `g-mesh-manifest`, the other leaf
crates the rest build on). Core's integration tests are two binaries: `core-scripts` is
`binary_id(g-mesh::scripts)` (tests whose subject is a file under
`scripts/`), and `core-it` is the rest of core's `kind(test)`, so a new test
binary lands in `core-it` rather than in no section (GM-671: split out so a
core change that cannot reach the scripts tests skips them locally). Every
section has one CI step.

- **Filtersets in a script, not nextest profiles.** CI needs the `ci`
  profile's JUnit output per section, and a nextest profile cannot inherit
  from two parents: profiles would mean 22 of them with every filterset
  written twice. With the script, sections run under the existing `default`
  and `ci` profiles unchanged. The cost: `cargo nextest run --profile
  core-mcp` does not exist; `-E "$(scripts/test-sections.sh filter core-mcp)"`
  does.
- **`--workspace` plus `package()`, never `-p`.** Every section uses the one
  build and the one feature unification, and the plugin and SDK binaries core
  tests spawn always exist. A `-p` per section would rebuild with different
  features. CI's Linux row runs `cargo test -p g-mesh` on full runs (GM-675; before,
  the release gate ran it locally), because it exists to test that other
  configuration.
- **`core-rest` is a complement.** It holds every core lib test outside
  `daemon`, `cli` and `graph`, so a new top-level module needs no edit.
  Small modules share it rather than each adding a near-empty step. It also
  holds every test of `g-mesh-base` (`core-base/`), the foundation modules
  split out of core. The lib tests of `g-mesh-index` (`core-index/`, the
  data-layer modules split out of core) are selected as core's own: its
  `graph` and `link` tests in `core-graph`, the rest in `core-rest`. Every
  test of `g-mesh-embed` (`core-embed/`, the embedding layer split out of
  core) is in `core-rest`.
- **`core-mcp` is a whole crate.** It is `package(g-mesh-mcp)`: every test
  of `core-mcp/`, the MCP layer split out of core. g-mesh's own lib has no
  `mcp::` tests left.
- **A partition check.** `test-sections.sh check` lists the suite once and
  each section once (ignored tests included) and
  `scripts/test-sections-check.py` fails on a test in no section, in two
  sections, or matched by a section but absent from the suite. CI's linux row
  runs it ("Test sections cover the whole suite"); `cut-release.sh` requires
  that step to have succeeded in the release tip's full run (GM-729).
- **A CI step check.** `check` first runs `check-ci`: each section in
  `SECTIONS` has exactly one `tests: <section>` step in `ci.yml` that runs it
  and selects it by name, and no step runs an unlisted section. Adding a
  section is a `SECTIONS` entry plus its step; a missing step fails `check`.
- **CI: steps in one job, not a matrix.** One build step, then one step per
  section with its own timeout and JUnit file. A matrix over sections would
  be 44 jobs, each with its own cold build.
- **`!cancelled()` between sections in CI.** A failing section does not skip
  the ones after it, the same rule as `fail-fast = false` inside a section.
  Locally, `run` stops at the first failing section
  unless given `--keep-going`.
- **The release gate runs `check` and waits for CI** (GM-675). It used to run
  `run all` locally instead of `cargo test --workspace`; now the suite runs
  only in CI, with the same runner and per-test timeout as any CI run.

## Consequences
- Each section's duration is a step duration on the CI run page, and each
  step's timeout bounds one section rather than the build plus the suite.
- Sequential sections lose the overlap between `core-it`'s two-thread group
  and the unit tests; the estimate is that the sum stays about one run.
- Every section and every check listing starts nextest, which executes the
  workspace's test binaries to list them; that per-start cost is paid once
  per section.
- One red section produces the output of every later section too.
- The release machine needs cargo-nextest; the script stops with an install
  hint without it.

## Amendment: sections selected by changed paths (GM-539)
Accepted 2026-10-09 (owner decisions Q1 and Q2 in the design note, section 10).

- **One rule, in `scripts/test-select.sh`.** It maps changed paths to
  sections and prints `full`, `none`, or section names; `test-sections.sh run`
  accepts all three. CI's `select` job and a local verify run call the same
  script. `wire/`, the SDK, cargo and nextest config, CI workflows and the
  selection scripts select `full`, and so does any path no rule names.
  `plugins/sdk-lsp/` selects `sdk-lsp`, the plugin sections and every core
  section (GM-713); the SDK itself stays `full`.
- **A plugin change runs that plugin's section and all six core sections**
  (Q1), never the other plugins' sections. Core tests spawn and read every
  plugin, so narrowing core further would trade safety for little time.
- **Pushes to `release-*` are selected like any other push** (Q2). `main`
  (unless it reuses a same-tree green run, see the GM-729 amendment), a
  `workflow_call` (the tag's release gate) and a `workflow_dispatch` always
  run full. A push whose earlier tip is unknown (new branch, force-push) runs
  full.
- **The release gate requires a full run, read from a job, not a summary.**
  ci.yml's `full-suite` job ("Full test suite ran") succeeds only when the
  `select` job said `full`, the platform matrix was not narrowed, and every
  test row passed. `cut-release.sh` waits for that job on a ci.yml run
  of the release-branch tip and otherwise refuses, naming
  `gh workflow run ci.yml --ref release-<version>`. Job outputs and step
  summaries are not in the REST API; a job's name and conclusion are.

Consequences: a docs-only change skips the `test` job entirely; the
release-branch tip needs a full ci.yml run, which a push that touched only
selected paths does not give, so a release may need one `workflow_dispatch`.
The selection never changes the build (`--workspace` every time), so CI saves
section time, not build time.

## Amendment: the release flow reuses the release tip's full run (GM-729, 2026-11-22)

- **`cut-release.sh` no longer runs `test-sections.sh check` locally.** The
  check built every test binary (12+ minutes on 4.33.0) and repeated the
  Linux row's "Test sections cover the whole suite" step of the full run the
  gate already requires. The gate now also requires that step to have
  *succeeded* in that run (a run where it was skipped, failed or absent is
  refused, naming the step), so the check is still a release precondition.
  Rejected: running it locally only when no green run exists (the gate
  refuses then anyway) or behind a flag (a step to forget).
- **A push to `main` reuses a green full run of the same tree.** After the
  release merge, `main`'s tree equals the release tip's, which already passed
  a full run, so the push started a second one. The `select` job now asks
  `scripts/ci-green-for-commit.sh` (release.yml's `ci-gate` question, same
  tree rule) and, when it answers `green=true`, sets `mode=none` and
  `reused=true`: the `test`, `installer`, `go-plugin-without-toolchain`,
  `shellcheck` and `lint` jobs are skipped and the run summary names the run
  relied on. Lints are skipped too: their tools are pinned and the workflow is
  part of the tree, so a same-tree green run already passed them. Any lookup
  error, or a push to `main` with no such run, stays `full`;
  `workflow_dispatch` and `workflow_call` stay `full`.
- **`select` holds `actions: read`,** so release.yml's `tests` job, which
  calls ci.yml, grants `actions: read` too (a called job cannot request more
  than its caller job grants). Every other ci.yml job stays at the workflow
  floor `contents: read`.
