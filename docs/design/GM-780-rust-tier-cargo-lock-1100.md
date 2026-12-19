# GM-780: the Rust semantic tier writes or loses `Cargo.lock` under Rust 1.100

Status: diagnosis (slice S1), 2026-12-19. Docs and probes only.
Follows GM-776 (CI on Rust 1.100.1). Context: [ADR 0032](../adr/0032-semantic-tiers-execute-no-project-code.md),
[ADR 0033](../adr/0033-semantic-tiers-reach-no-network-and-write-nothing.md),
[GM-640](GM-640-sandbox-network-write-deny.md) (fact 1: the private temp dir),
[GM-512](GM-512-plugins-no-writes-no-network.md), [GM-513](GM-513-semantic-servers-no-project-code.md).

## Symptom (CI run 50518200298)

- Linux and both macOS runners:
  `semantic_runs_no_project_code::sandbox_writes_and_network::a_lockless_workspace_keeps_its_path_dependency_through_the_private_temp_dir`
  fails at `:442` (in-env variant `:2164`, "the confined server did not
  resolve `thing.assist()`"). rust-analyzer logs
  `cargo metadata failed ... failed to write <private temp>/root/Cargo.lock
  ... Read-only file system (os error 30)` and falls back to `--no-deps`, so
  the `exclude`d path dependency `helper` is lost.
- Windows: `indexing_writes_nothing_and_stays_offline::indexing_reaches_no_network_and_writes_nothing_under_the_root`
  fails at `:472`: `left: ["added Cargo.lock"]`. Windows has no write
  sandbox, so the same write lands in the project root, against ADR 0033.

One cause, two faces: with the sandbox the write is refused and the
dependency edges are lost; without it the write succeeds.

## Cause

**rust-analyzer 1.100.1 no longer redirects the lockfile of a workspace that
has no `Cargo.lock`.** rust-analyzer 1.97.1 runs every resolving
`cargo metadata` with `-Zlockfile-path -Zunstable-options` and
`CARGO_RESOLVER_LOCKFILE_PATH=$TMPDIR/rust-analyzer<hex>-<n>/Cargo.lock`, a
copy in the temp dir, whether or not the project has a lockfile. 1.100.1
does that only when `<root>/Cargo.lock` exists; for a lockless workspace it
runs plain `cargo metadata`, and cargo creates `<root>/Cargo.lock`.

Cargo did not change: `resolver.lockfile-path` (`CARGO_RESOLVER_LOCKFILE_PATH`)
is stable since 1.97 in both cargos (P2). Both rust-analyzer binaries still
contain the `CARGO_RESOLVER_LOCKFILE_PATH` / `-Zlockfile-path` strings, so
the code is gated, not removed. The upstream change itself was not read
(no rust-analyzer source offline); the behaviour below is observed.

### Evidence

Host: macOS 26, x86_64, `uptime` load 4.6-5.4 at the probes. Fixture
`fx`: lockless workspace, `members = ["app"]`, `exclude = ["helper"]`,
`app` depends on `helper = { path = "../helper" }` (the shape of the CI
test's fixture). Probes ran in a session scratch dir, outside the repo.

**P1 - what rust-analyzer passes to cargo.** `CARGO=<wrapper>` (logs argv
one per line and the `LOCK*`, `__CARGO*`, `RUSTC_BOOTSTRAP` env, then execs
the toolchain's cargo), `CARGO_NET_OFFLINE=true`, `TMPDIR=<scratch>`,
`rust-analyzer analysis-stats --no-sysroot --skip-lowering --skip-inference
--disable-build-scripts --disable-proc-macros <fx>`:

| rust-analyzer | project lock | resolving `cargo metadata` args (besides `--format-version 1 --manifest-path <fx>/Cargo.toml --filter-platform <host>`) | env | `<root>/Cargo.lock` after |
|---|---|---|---|---|
| 1.97.1 | none | `-Zlockfile-path -Zunstable-options` | `CARGO_RESOLVER_LOCKFILE_PATH=$TMPDIR/rust-analyzer678d-0/Cargo.lock`, `__CARGO_TEST_CHANNEL_OVERRIDE_DO_NOT_USE_THIS=nightly`, `RUSTC_BOOTSTRAP=1` | **none** |
| 1.100.1 | none | none | `__CARGO_TEST_CHANNEL_OVERRIDE...=nightly`, `RUSTC_BOOTSTRAP=1`, **no `CARGO_RESOLVER_LOCKFILE_PATH`** | **created** |
| 1.100.1 | present | (same as 1.97.1) | `CARGO_RESOLVER_LOCKFILE_PATH=$TMPDIR/rust-analyzer6a8d-0/Cargo.lock` | unchanged (md5 equal) |

The same 1.100.1 run with the sysroot enabled also left `<root>/Cargo.lock`.

**P2 - cargo alone**, `cargo metadata --format-version 1 --manifest-path
<fx>/Cargo.toml`, `CARGO_NET_OFFLINE=true`, lockless copy each time:

| variant | 1.97.1 | 1.100.1 |
|---|---|---|
| plain | rc 0, root lock **written** | rc 0, root lock **written** |
| `CARGO_RESOLVER_LOCKFILE_PATH=<tmp>/Cargo.lock` only (no `-Z`, no nightly override) | rc 0, root none, `<tmp>/Cargo.lock` written | same |
| `--config 'resolver.lockfile-path="<tmp>/Cargo.lock"'` | same as env | same |
| env + `-Zlockfile-path` + nightly override | same, warning "`-Z lockfile-path` has been stabilized in the 1.97 release" | same |
| `-Zunstable-options --lockfile-path` | rc 1, unknown argument (the CLI flag is gone) | same |

**P3 - precedence of a server-wide value.** P1 again with
`CARGO_RESOLVER_LOCKFILE_PATH=<ours>/Cargo.lock` in rust-analyzer's own
environment:

| rust-analyzer | project lock | resolving `cargo metadata` got | `<ours>` | root |
|---|---|---|---|---|
| 1.97.1 | none | rust-analyzer's own temp copy | empty | none |
| 1.97.1 | present | rust-analyzer's own temp copy | empty | unchanged |
| 1.100.1 | present | rust-analyzer's own temp copy | empty | unchanged |
| 1.100.1 | none | **ours** | `Cargo.lock` | **none** |

rust-analyzer sets the variable per command, which outranks an inherited
value. So an inherited value matters only where rust-analyzer sets none:
today, exactly the lockless workspace under 1.100.1. Other cargo commands
the server runs (`locate-project`, `config get`) also inherit it and do not
resolve, so they write nothing.

**P4 - the tests, macOS, worktree at c683d3d2.** Note: both test binaries
pick rust-analyzer by `rustup default` (`real_toolchain()`,
`semantic_runs_no_project_code.rs:123`; `indexing_writes_nothing_and_stays_offline.rs:174`)
and strip `RUSTUP_TOOLCHAIN`, so `RUSTUP_TOOLCHAIN=1.97.1` changes only the
cargo that builds the tests. This host's default `stable` is 1.100.1, so the
1.97.1 arm ran with `RUSTUP_HOME` pointing at a copy of the rustup settings
whose default is `1.97.1` (toolchains symlinked).
`rustup component list --installed` lists `rust-analyzer` for both
toolchains (1.97.1 8bab26f4, 1.100.1 20ddd0171).

| arm | lockless test (`-E 'test(/lockless_workspace/)'`) | indexing test |
|---|---|---|
| RA 1.100.1, unchanged code | **FAIL** at `:442`/`:2164`, same log as CI | pass (macOS sandbox refuses the write; the Windows face cannot show here) |
| RA 1.97.1, unchanged code | pass | pass |
| RA 1.100.1, probe patch (below) | pass | pass |
| RA 1.97.1, probe patch | pass | pass |
| RA 1.100.1, probe patch, whole `semantic_runs_no_project_code` binary | 19 passed, 15 skipped (host-gated), 0 failed | - |

The 1.97.1 indexing runs log `rust-analyzer 1.97.1`; the lockless test
logs nothing on a pass, but its child picks the toolchain the same way
(`rustup default` under the same `RUSTUP_HOME`). A first attempt with only
`RUSTUP_TOOLCHAIN=1.97.1` ran rust-analyzer 1.100.1 and failed: that is how
the selection above was found. `uptime` load: 5.4 at the start, 18-181 at
the ends (other agents' builds); timings are not compared here.

The Windows face (write into the root) is reproduced without a sandbox by
P1's second row: macOS has no knob to start the server unconfined, and the
direct rust-analyzer run is that case.

Probe patch (applied in the script, reverted after; never committed): in
`server_config_with`, next to `TMPDIR`,
`config.env.insert("CARGO_RESOLVER_LOCKFILE_PATH", temp.join("Cargo.lock"))`.

## Options

Every option must keep: no write under the project root, no network, path
dependencies kept, and still work with rust-analyzer 1.97.1.

**A. Set `CARGO_RESOLVER_LOCKFILE_PATH` in the server's env, pointing into
the private temp dir, on every OS (recommended).**
Benefit: one env entry beside `TMPDIR`; P3 shows rust-analyzer's own copy
still wins wherever it makes one (1.97.1 always, 1.100.1 with a lockfile, the
sysroot's `library/Cargo.lock`), so behaviour changes only for the lockless
case that is broken today; works with cargo >= 1.97 without `-Z` (P2); an
older cargo ignores the unknown config key. Path stays inside the sandbox's
writable set on macOS/Linux.
Risks: (1) Windows has no private temp dir today (`private_temp_dir` returns
`None` off macOS/Linux): A needs one there too, or the Windows face stays.
(2) Several lockless workspaces in one root share one lockfile path; cargo
re-resolves each from the other's file (unrelated entries are dropped, and
resolution runs under the package-cache lock), so the result is correct but
the file is churned. (3) The resolved `Cargo.lock` stays in the temp dir
after the server exits (rust-analyzer's own copies are removed; ours is
not): a few KB per engine until the OS cleans the temp dir, unless the
engine removes the dir on drop. (4) A cargo older than 1.97 does not know
the key and writes `<root>/Cargo.lock` as before (macOS/Linux: refused by
the sandbox, edges lost; Windows: written). Same as today for those users.

**B. The same value through rust-analyzer's `cargo.extraEnv` init option.**
Benefit: reaches only the workspace's cargo commands. Risk: whether
rust-analyzer applies `extraEnv` before or after its own lockfile variable
is undocumented and could flip between versions; if it is applied after,
it overrides rust-analyzer's copy and a project with a `Cargo.lock` is
resolved from an empty file (versions drift from the project's lock, and
offline resolution can fail for registry deps). Not probed; A has the
precedence measured.

**C. Pre-create `Cargo.lock` in the private temp copy / pass `--locked`.**
Cannot work: the real root is not ours to write, `--locked` fails every
lockless project (ADR 0033 already rejected it).

**D. Pin rust-analyzer to 1.97.1 or wait for an upstream fix.** Users run
whatever toolchain they have; CI would stay red on 1.100.1. Reporting the
regression upstream is worth doing beside A, not instead of it.

**E. `cargo.noDeps` / accept `--no-deps`.** Writes nothing but drops every
dependency edge of every project. Rejected.

## Recommendation

A, with a private temp dir on Windows as well. No owner decision is needed:
the option changes no user-visible behaviour except that lockless Rust
projects keep their dependency links again under Rust 1.100 and nothing is
written into a project on Windows.

## Edit map

Main checkout index (same tree as the worktree), g-mesh calls:
`find_callers private_temp_dir` -> only `semantic::server_config_with`;
`find_callers server_config_with` -> `semantic::engine_with`,
`semantic::server_config`; `find_callers pinned_env` -> only
`server_config_with`.

- `plugins/rust/src/semantic.rs:257` `private_temp_dir`: create the
  directory on every OS (Windows: no mode bits), return `Result<PathBuf>`
  or keep `Option` with `Some` everywhere; update its doc (it no longer is
  "`None` elsewhere").
- `plugins/rust/src/semantic.rs:212-221` `server_config_with`: beside
  `TMPDIR`, insert `CARGO_RESOLVER_LOCKFILE_PATH = <temp>/Cargo.lock`.
  Keep `TMPDIR` macOS/Linux-only if preferred (on Windows rust-analyzer's
  copies use `TEMP`/`TMP`; harmless either way). Update the comment at
  `:207-211` (it states that a missing temp dir costs dependencies: still
  true, now for both rust-analyzer's copy and the lockless path).
  The doc of `pinned_env` (`:640-660`) is the natural place for the
  invariant: "every resolving cargo the server runs writes its lockfile in
  the private temp dir: rust-analyzer's own copy where it makes one, this
  variable where it does not".
- Optional (risk 3): remove the temp dir when the engine is dropped
  (`RustEngine`/bridge drop, `semantic.rs:344` `new`); rust-analyzer's
  subdirs are gone by then.
- Docs: ADR 0033 "Consequences" (`docs/adr/0033-...md:115`): replace
  "`Cargo.lock` is not written because rust-analyzer 1.97.1 passes
  `-Zlockfile-path`; an older rust-analyzer may write one. No configuration
  of ours prevents that" with the new mechanism and its limit (cargo < 1.97).
  GM-640 fact 1 ("whatever rust-analyzer version") is now conditional on
  this variable. `plugins/rust/plugin.toml` comment above
  `[plugin.semantic.initialization_options]` if it mentions the lockfile
  (it does not today).

## Behaviours the tests must pin

1. Lockless workspace under the sandbox keeps its path dependency (existing:
   `a_lockless_workspace_keeps_its_path_dependency_through_the_private_temp_dir`
   and its `_in_its_env` twin); goes green on RA 1.100.1.
2. Nothing is written under the root on any OS, including Windows (existing:
   `indexing_reaches_no_network_and_writes_nothing_under_the_root`, lockless
   fixture). Goes green on Windows CI.
3. Unit: the server env sets `CARGO_RESOLVER_LOCKFILE_PATH` to a path inside
   the same private temp dir as `TMPDIR` (next to
   `the_server_env_pins_the_toolchain_by_name`, `semantic.rs:1224`, and
   `the_engine_starts_the_server_with_the_pinned_env`, `:1382`), on every OS
   (so Windows is covered by a cheap test, not only by the integration test).
4. A project **with** a `Cargo.lock` still resolves from it: its lock is
   unchanged and a dependency pinned in it resolves (guards risk B-style
   override; today indirectly by the conformance fixtures, which have a
   lock - check, else add one assertion).

## Candidate control reverts

- Ctl-1: drop the `CARGO_RESOLVER_LOCKFILE_PATH` insert -> behaviours 1
  (macOS/Linux) and 3 fail; 2 fails on Windows CI only.
- Ctl-2: keep the insert but restore `private_temp_dir`'s `Ok(None)` off
  macOS/Linux -> behaviour 3's Windows case fails (Windows CI), 2 on Windows.
- Ctl-3: point the variable outside the temp dir (e.g. `<root>/Cargo.lock`
  or the inherited `TMPDIR`) -> 1 fails under the sandbox (write refused),
  3 fails on the "inside the temp dir" assertion.

## Open questions

- Why rust-analyzer 1.100 gates the copy on an existing lockfile (upstream
  change not read offline). Worth an upstream issue; A does not depend on
  the answer.
- Users on cargo < 1.97 keep today's behaviour (risk A4); acceptable, as
  ADR 0033 already said for old rust-analyzers.
