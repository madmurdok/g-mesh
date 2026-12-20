# GM-769: language server provisioning

Status: approved by the owner 2026-12-18 (all four decisions as
recommended); ADR 0046 written from section 6.

## Owner decisions (2026-12-18)
- D1: "Вы, один раз (Recommended)"
- D2: "g-mesh ставит свой Node (Recommended)"
- D3: "Копия g-mesh первой (Recommended)"
- D4: "rustup, если он есть (Recommended)"

## Owner decision (2026-12-20, GM-773 review M1)
- D2 revised: "Always download our own Node (Recommended)". The daemon is
  often started by an MCP client or an IDE whose `PATH` lacks the shell's
  Node (nvm, fnm, Homebrew), so "fetch Node only when none is on `PATH`"
  left pyright and vtsls without a Node in the daemon while
  `g-mesh servers install` reported nothing to do. Now every install of
  pyright or vtsls also installs the pinned Node, and the plugins run the
  managed Node first.

## 1. Problem

GM-754 found that pyright had been missing on the owner's machine for three
weeks and nobody noticed: the Python plugin could not start its semantic
engine, answered structurally, and receiver-method callers were silently
missing. The owner (2026-12-17): if pyright is missing it must be installed;
the idea was that g-mesh installs everything itself and does not make the
user collect a pile of libraries.

Today's decision says the opposite:
[`plugin-distribution.md`](../architecture/plugin-distribution.md)
("Non-goals", "For semantic tiers generally", "Chosen Approach: C + S2"):
no plugin bundles its language server, and the daemon makes no automatic
network fetch, because it is spawned by an agent, not a person.
[ADR 0032](../adr/0032-semantic-tiers-execute-no-project-code.md) D4/D7 make
pyright and vtsls `PATH`-only; [ADR 0033](../adr/0033-semantic-tiers-reach-no-network-and-write-nothing.md)
keeps every semantic tier off the network.

This note separates two things the request mixes: **who puts the server on
disk** (today: the user, by hand) and **who is told when it is missing**
(today: the agent, since GM-754; the person, only through `g-mesh status`).

## 2. Inventory

All numbers measured on 2026-12-18 on the owner's machine (macOS x86_64)
or read from the upstream registries the same day.

| language | server | how it is found today | runtime it needs | on disk | download |
|---|---|---|---|---|---|
| Rust | rust-analyzer | `rustup which --toolchain <default> rust-analyzer`, then `PATH` (not a rustup proxy); each probed with `--version` (`plugins/rust/src/semantic.rs` `resolve`, `candidates`) | none (native binary); std source needs the `rust-src` component | 40.3-42.1 MB (stable and 1.97.1 toolchains here); resident 535-580 MB (plugin-distribution.md) | GitHub release `2026-12-14`: 14.5 MB (aarch64-apple-darwin .gz) to 18.3 MB (x86_64 Windows .zip) |
| Python | pyright 1.1.414 (`pyright-langserver --stdio`) | `PATH` only, probed through the CLI twin `pyright --version` (`plugins/python/src/semantic.rs` `resolve` over `lsp::npm_candidates_on_path`) | Node.js >= 14 (`engines`), on `PATH`: the launcher is a `#!/usr/bin/env node` script | npm `unpackedSize` 19,457,120 B (~20 MB); one tarball, no dependencies (`fsevents` is optional, macOS only) | ~one npm tarball |
| TypeScript/JS | vtsls 0.3.0 (bundles its own TypeScript 5.9.3) | `PATH` only, probed with `vtsls --version` (`plugins/typescript/src/semantic.rs` `resolve`) | Node.js >= 18 | 27 MB installed tree (TypeScript alone 23.6 MB); 18 npm tarballs (`plugins/typescript/package-lock.json` integrity entries) | 18 tarballs |
| Go | none: go/types through `golang.org/x/tools/go/packages`, compiled into the plugin | `exec.LookPath("go")` (`plugins/go/semantic.go`) | the `go` toolchain | n/a (the user's own toolchain) | n/a |
| (runtime) | Node.js v22.23.4 (for the two rows above) | `PATH` | - | official archive 180 MB unpacked, of which `bin/node` 110 MB (darwin-x64) | 25.9 MB (darwin-arm64 .tar.xz) to 35.6 MB (win-x64 .zip) |

The test suite already pins the exact server versions:
`plugins/python/package.json` (pyright 1.1.414) and
`plugins/typescript/package.json` (@vtsls/language-server 0.3.0), installed
by `scripts/test-deps.sh` with `npm ci`, with sha512 `integrity` for every
tarball in the two `package-lock.json` files.

### What happens when a server is missing

Code paths (g-mesh calls in section 9):

1. The plugin's `resolve` calls `sdk-lsp`'s
   `resolve::resolve(candidates, budget, what, remedy)`, which probes each
   candidate and, when none answers, fails with
   `no usable <what>: <each probe (origin): reason>. <remedy>`. The remedies
   are `npm install -g pyright`, `npm install -g @vtsls/language-server`,
   `rustup component add rust-analyzer`.
2. The plugin logs one line ("the semantic engine could not be started ...
   answering structurally only for the rest of this process's life") and
   answers every `semanticPass` with an empty, incomplete diff. Go does the
   same with "no `go` binary on PATH".
3. Core records the reason (`core/src/daemon/semantic.rs` ->
   `record_language_semantic_pass_failure`, column `semanticPassError`).
4. Since GM-754, every degraded MCP answer carries it:
   `provenance: {language, semanticTier: "absent", reason: "<short reason
   with remedy>"}` (`core/src/mcp/provenance.rs` `resolve` ->
   `Resolved::Failed`), plus a hint telling the agent to grep. `g-mesh
   status` prints the failure (`core/src/cli/status.rs`,
   `semantic_pass_failures`).
5. Not covered: the MCP `instructions` cold-start text does not name a
   language whose engine failed (`core/src/mcp/instructions.rs` reads no
   `semanticPassError`); `install.sh` says nothing about servers (its comment
   still calls the Python semantic tier "future"); `g-mesh plugins install
   <lang>` says nothing either; and a server installed while the daemon runs
   is not picked up until the daemon restarts.

So after GM-754 the **agent** is told on every answer; the **person** is
told only if the agent relays it or they run `g-mesh status`. The three
silent weeks were before GM-754; what is still silent is the moment of
installation, where nobody is told that a language they have files in will
run without its semantic tier.

One more cause of "missing" that the inventory shows: the daemon inherits
`PATH` from the agent that spawned it (Claude Code), which is not always the
login shell's. pyright under `/opt/local/bin` or `~/.npm-global/bin` can be
present for the person and absent for the daemon. Any option that resolves
an absolute path g-mesh owns removes this cause.

## 3. Options

Common to all: the daemon still never reaches the network (ADR 0033 stands);
what changes is whether a person-run g-mesh command may fetch a server.

### (a) `g-mesh plugins install <lang>` also installs the server

The plugin install fetches the server for that language after the plugin.

- **Size:** as the inventory row; nothing new for languages not installed.
- **Trust:** whatever the server step uses (see (c)); if it shells out to
  `npm install -g pyright`, the trust is npm's lockfile-less resolution at
  install time, and it needs a working `npm`.
- **Update cost:** per release, as (c).
- **Platform:** as the mechanism under it.
- **Offline:** fails; `--from <path>` would need a server archive too.
- **Who fetches:** the person.
- **Gap:** the default archive already ships all four plugins, so most users
  never run `plugins install`; this alone reaches almost nobody.

### (b) `install.sh` / `install.ps1` offer the servers

The installer, after unpacking, lists the four languages with what is
present, and asks (or takes `--with-servers` / `--no-servers`) whether to
install the missing servers.

- **Size/trust/update:** as the mechanism under it.
- **Platform:** two scripts (POSIX sh, PowerShell) - a third and fourth copy
  of the fetch rule (ADR 0027 already has three); unless the scripts just
  call the installed `g-mesh` binary for it, which is the cheaper way.
- **Offline:** the installer itself needs the network anyway.
- **Who fetches:** the person, at install time. `curl ... | sh` has no stdin
  for a prompt; it must read `/dev/tty` (as rustup's installer does) and,
  with no terminal, take the flag's default.
- **Gap:** reaches only people who run the installer; machines installed
  before this change, and servers removed later, are not covered.

### (c) A managed server cache g-mesh owns

`~/.g-mesh/servers/<server>/<version>/`, filled by an explicit command,
`g-mesh servers install [<lang>...|--all]` (with `status` and `remove`).
Versions and digests are compiled into the g-mesh binary, exactly as
`g-mesh model fetch` pins its weights (`core/src/cli/model.rs`). Plugins
look there before `PATH`.

- **What it fetches, per server:**
  - pyright: one npm tarball, sha512 pinned (the same `integrity` as
    `plugins/python/package-lock.json`). ~20 MB on disk.
  - vtsls: 18 npm tarballs, each sha512 pinned (the same lock as the tests),
    unpacked into a `node_modules` tree; no `npm` needed, no install scripts
    run. ~27 MB.
  - Node.js, with every install of pyright or vtsls, also when a Node is on
    `PATH` (D2 as revised 2026-12-20; the plugins run this one first, so
    the daemon's `PATH` does not matter): one official archive,
    sha256 pinned (nodejs.org publishes a GPG-signed `SHASUMS256.txt`;
    the pin is taken from it when the pin is bumped), keeping only
    `bin/node` (110 MB on darwin-x64). Download 26-36 MB.
  - rust-analyzer: `rustup component add rust-analyzer` for the pinned
    toolchain when `rustup` exists (rustup checks its own manifest hashes,
    and the binary matches the toolchain); otherwise the GitHub release
    asset, sha256 pinned (GitHub publishes an asset digest; the releases are
    not signed). ~40 MB on disk.
  - Go: nothing; the `go` toolchain is the user's, and someone writing Go
    has it. `status` reports it.
- **Trust:** strongest of the options: every byte is checked against a
  digest that is in g-mesh's own source, reviewed when the pin is bumped.
  Never `npm install` (no dependency resolution, no lifecycle scripts).
  The managed directory is outside every project, so ADR 0032's "no project
  code" invariant holds; the resolver must still never look inside the
  project.
- **Update cost:** one pin bump per server, done by a script that reads the
  two `package-lock.json` files, `SHASUMS256.txt` and the GitHub API and
  writes the Rust constants (constants are computed, never typed). Tests and
  users then run the same versions: the lockfiles stay the single source of
  truth, and `scripts/cut-release.sh` checks the constants against them.
  Old versions in the cache are removed by `install` after the new one is
  verified.
- **Platform:** npm tarballs are platform-independent. Node has official
  archives for macOS/Linux/Windows on arm64 and x86_64 (use `.tar.gz` /
  `.zip`, not `.tar.xz`, so the existing `flate2` + `tar` crates suffice;
  Windows `.zip` needs a zip reader). Node has no official musl build:
  on Alpine, Node must come from `PATH`. rust-analyzer publishes all six
  targets.
- **Offline:** the command fails with the URL and expected digest;
  `g-mesh servers install --from <dir>` takes pre-downloaded files and
  checks the same digests (air-gapped machines).
- **Who fetches:** the person, by command; or the installer (b) and
  `plugins install` (a), which call this command. Never the daemon.
- **Side benefit:** the plugin spawns an absolute path g-mesh owns, so the
  daemon's `PATH` no longer matters, and the version is the one the suite
  was tested against.

### (c') The same cache, filled on first use by the daemon

Identical to (c), except the daemon downloads a missing server the first
time a project needs it.

- **This is literally "g-mesh installs everything itself".**
- **Cost:** it crosses the trust boundary plugin-distribution.md and
  `model.rs`'s invariant exist for: a process started by an agent, with no
  person present, downloads and executes ~150 MB of code. The structural
  guard (`ureq` imported only by `cli::model`, enforced by a test) would be
  removed. A first project open on a slow or metered connection costs up to
  ~200 MB with no one asked. Pins and digests make the bytes trustworthy;
  they do not make the decision someone's.

### (d) Full bundling

Every release archive carries all servers and a Node.

- **Size:** +~200 MB unpacked per archive (rust-analyzer 40 + pyright 20 +
  vtsls 27 + node 110), against 60-70 MB today; a user with only Go pays it
  too. Six targets times that in release storage and CI time.
- **Trust:** good (verified at build time) but g-mesh then redistributes
  four upstream projects and their licences.
- **Update:** a g-mesh release per server update; rust-analyzer ships
  weekly.
- **Offline:** works offline after install.
- Rejected again for the same reasons as S1 in plugin-distribution.md;
  nothing in GM-754 changes them.

### (e) Tell loudly, install nothing

Keep S2; add only the loudness items of section 4. Cheapest, and does not
meet the owner's request.

### Comparison

| | person does | network fetch triggered by | on disk (all four languages, no Node present) | trust | new code |
|---|---|---|---|---|---|
| today | `npm i -g`, `rustup component add`, by hand | the person, outside g-mesh | same as (c) | upstream tools, unpinned | - |
| (a) | `g-mesh plugins install python` | the person | per language | as (c) | small, on top of (c) |
| (b) | answers "y" once in the installer | the person | ~200 MB if all | as (c) | small, on top of (c) |
| (c) | `g-mesh servers install` once | the person | ~200 MB (~90 MB with a Node already present) | pinned digests in source | medium |
| (c') | nothing | the daemon, unattended | ~200 MB | pinned, but no one asked | medium, removes a guard |
| (d) | nothing | the installer | +~200 MB per archive, every user | good | large (release pipeline) |
| (e) | as today | - | - | - | small |

## 4. Making a missing server loud

Whichever option is chosen:

1. **At install time.** `install.sh`/`install.ps1`, `g-mesh plugins install`
   and `g-mesh servers install` end with one line per language:
   `python: plugin ok, semantic tier: pyright 1.1.414 (g-mesh managed)` or
   `python: plugin ok, semantic tier MISSING - run g-mesh servers install
   python`.
2. **`g-mesh status`** gains a machine-level "language servers" block that
   does not depend on an index existing: each server, where it resolves
   from (managed / rustup / PATH), version, or the fix.
3. **MCP `instructions` at cold start** name a language that has files in
   the project and no usable server, with the command, once per session
   (GM-754's optional item). The agent then tells the person at the start of
   the session, not after a failed query.
4. **Pick up a server without a restart.** Today an engine-start failure
   holds "for the rest of this process's life". After `servers install`, the
   plugin should re-resolve on the next semantic pass when the managed
   directory changed (a cheap mtime check), so the fix takes effect without
   `g-mesh stop`.

Items 1-3 are what would have ended the three weeks on day one: the
installer would have said "MISSING", and the first session would have said
it again.

## 5. Recommendation

**(c) with (b) and (a) as its entry points, plus section 4.** One command,
`g-mesh servers install`, puts pinned, digest-checked servers into a
g-mesh-owned directory; the installer asks once (default yes on a terminal)
and calls it; `plugins install <lang>` calls it for that language; plugins
resolve managed first, then rustup (Rust), then `PATH`; the daemon still
never downloads. This gives the owner's outcome (one "yes" at install, no
pile of libraries collected by hand, the tested versions) without crossing
the "a process no person started downloads code" line. (c') is the only
option that is literally automatic; it is offered as decision D1, not
recommended.

Risks: ~200 MB on a machine with no Node (Node itself is 110 MB of that);
g-mesh now owns version bumps of three upstream servers (mitigated: the pins
are the test lockfiles, bumped by script); a managed Node is a second Node
on the machine that receives no security updates until the next g-mesh pin
bump (mitigated: it runs only pyright/vtsls, with no network, on files the
person opened g-mesh on).

## 6. Draft ADR change

New ADR, **0046. Language servers are provisioned by g-mesh on a person's
command**, amending plugin-distribution.md and ADR 0032; ADR 0033 unchanged.

> **Context.** plugin-distribution.md (C + S2) made every semantic tier
> resolve an external server from `PATH` and left installation to the user.
> GM-754: pyright was missing for three weeks; the owner asked that g-mesh
> install what it needs.
>
> **Decision.**
> - D1. g-mesh keeps a managed server directory, `~/.g-mesh/servers/`
>   (`G_MESH_SERVERS_DIR` overrides), holding pyright, vtsls, the pinned
>   Node runtime they run under (installed with them even when a Node is on
>   `PATH`; revised 2026-12-20), and rust-analyzer when `rustup` is absent. Each artifact's version and digest are compiled into the
>   g-mesh binary and equal the test suite's pins (`plugins/*/package-lock.json`).
> - D2. Only the person-run CLI fills it: `g-mesh servers install`, and the
>   installer and `g-mesh plugins install`, which call it. The daemon, the
>   shim and every plugin never fetch (ADR 0033 and `model.rs`'s invariant
>   unchanged). No server is bundled in a release archive.
> - D3. Resolution order per plugin: a path the manifest names (as today,
>   used as written); else the managed directory; else (Rust) `rustup
>   which`; else `PATH`. Never the project's own `node_modules` or `npx`
>   (ADR 0032 D4/D7 unchanged in that respect: the managed directory is not
>   under any project root).
> - D4. A missing server is reported at install time, in `g-mesh status`,
>   and in the MCP instructions at cold start, each with the command that
>   fixes it.
>
> **Consequences.** g-mesh bumps three upstream pins per release by script;
> a managed Node receives no security updates between pin bumps; the daemon's
> `PATH` stops deciding whether a semantic tier runs.

plugin-distribution.md edits: Non-goals bullet 1 becomes "bundling servers
in the archive" (still rejected) and gains a pointer to ADR 0046; "S3" gains
a paragraph: g-mesh hosts nothing, it fetches upstream artifacts at pinned
digests; "Chosen Approach" keeps C + S2 for the archive and adds ADR 0046
for provisioning. ADR 0032 D4/D7 gain one sentence: "or the g-mesh managed
directory (ADR 0046)". `scripts/install.sh`'s header comment about the
"future" Python semantic tier is corrected.

## 7. Draft slicing (if (c) is approved)

| slice | kind | files |
|---|---|---|
| S2 | docs | `docs/adr/0046-*.md` (new), `docs/adr/README.md`, `docs/architecture/plugin-distribution.md`, `docs/adr/0032-*.md` (one sentence each in D4/D7) |
| S3 | code: pins + fetch | `core/src/cli/servers.rs` (new: `install`/`status`/`remove`, `--from`), `core/src/cli/servers/pins.rs` (generated), `scripts/server-pins.sh` (new, computes pins from the lockfiles, `SHASUMS256.txt`, GitHub asset digests), `core/src/cli/model.rs` (expose `fetch_to_file` with a sha512 option to `servers`), `core/src/cli/mod.rs` (subcommand), `core/Cargo.toml` (zip reader for Windows Node, if not present), `scripts/cut-release.sh` (pins equal lockfiles) |
| S4 | code: resolution | `plugins/sdk-lsp/src/resolve.rs` (managed-directory candidate; Node + script as `command` + `prefix_args`, which `Candidate` already carries), `plugins/python/src/semantic.rs`, `plugins/typescript/src/semantic.rs`, `plugins/rust/src/semantic.rs` (candidate order, remedy text names `g-mesh servers install <lang>`), plugin READMEs |
| S5 | code: loudness | `core/src/mcp/instructions.rs` (cold-start line), `core/src/cli/status.rs` + `status/json.rs` (servers block), `core/src/cli/plugin_install.rs` (calls servers install, prints the per-language line), `scripts/install.sh`, `scripts/install.ps1` (`/dev/tty` prompt, `--with-servers`/`--no-servers`), engine re-resolve on managed-dir change in `plugins/sdk-lsp` |
| S6 | tests | digest mismatch refuses and deletes the partial; `--from` offline path; resolver order (manifest path > managed > rustup > PATH) with a fake server dir via `G_MESH_SERVERS_DIR`; e2e: Python project, no pyright on `PATH`, managed fake present -> semantic tier runs; instructions name a missing server; `install.sh --no-servers` in `core/tests/scripts/`; the `ureq`-only-in-cli test still passes with `servers.rs` added to its allow list |
| S7 | verify | `scripts/test-local.sh --base release-<v>`; controls: drop the managed candidate (e2e fails), accept a wrong digest (mismatch test fails), drop the instructions line |

S3 and S4 are independent and can run in parallel; S5 needs both.

## 8. Decisions for the owner

**D1. Who starts the download of a language server?**
Today you install pyright yourself (`npm install -g pyright`), and if you
forget, g-mesh quietly works without it for that language.
- **(Recommended) You, once: the installer asks "install language servers
  for Rust, Python, TypeScript? [Y/n]", and `g-mesh servers install` does
  the same later.** One keypress at install; nothing downloads behind your
  back; an agent that wants to fix a missing server has to run the command
  through Claude Code, which asks your permission. Risk: a machine where
  nobody answered "yes" still lacks servers, but every session now says so.
- **g-mesh downloads automatically the first time a project needs it.**
  Truly zero steps. Risk: a background process started by an agent
  downloads and runs ~150-200 MB of code without anyone asking, on whatever
  network you are on; this removes a safety rule g-mesh enforces
  today (only a command you type may download).
- **Ship everything inside the g-mesh download.** Zero steps and works
  offline. Risk: every download grows from roughly 20 MB to roughly 75 MB compressed
  (~65 MB to ~265 MB unpacked), also for someone who only writes Go, and
  g-mesh must re-release whenever rust-analyzer updates (weekly).

**D2. pyright and the TypeScript server need Node.js. What if the machine
has none?**
Revised 2026-12-20 (see "Owner decision" at the top): g-mesh always fetches
its own Node with pyright or vtsls, and the plugins prefer it.

- **(Recommended) g-mesh fetches its own Node (110 MB on disk, ~30 MB
  download) only when none is installed.** Python and TypeScript work on a
  clean machine. Risk: a second Node that gets security fixes only when
  g-mesh bumps it (it reads only your code, with no network).
- **Require Node; print "install Node.js 18+ first".** Saves 110 MB. Risk:
  a Python-only user must install Node by hand, which is the kind of pile
  you wanted gone.

**D3. If you already have your own pyright on PATH, which one runs?**
- **(Recommended) g-mesh's own copy first, yours as fallback.** Everyone
  runs the exact version g-mesh's tests passed with (pyright 1.1.414 today).
  Risk: your newer pyright is ignored unless you point `plugin.toml` at it.
- **Yours first.** Respects your setup. Risk: an older or newer server than
  the tested one, and the daemon's PATH may still miss yours.

**D4. Rust: through rustup, or g-mesh's own rust-analyzer?**
- **(Recommended) rustup when present (`rustup component add
  rust-analyzer`), g-mesh's own copy only without rustup.** Matches your
  toolchain; rustup verifies it. Risk: none new; the no-rustup copy is
  40 MB.
- **Always g-mesh's own.** One code path. Risk: a rust-analyzer that may
  not match your toolchain's version.

## 9. g-mesh calls behind this note

Index: main checkout (same code as the branch, which only bumps the version).

- Where a server is located/spawned: `search_code("resolve language server
  binary candidates probe --version and log when missing")` ->
  `plugins/sdk-lsp/src/resolve.rs`, `plugins/rust/src/semantic.rs`
  `resolve`; `get_file_outline(plugins/sdk-lsp/src/resolve.rs)`;
  `find_definition(resolve::resolve)` (source, the error format).
- Who references the locator: `find_references(resolve::Candidate,
  answer=files)` -> `plugins/{python,rust,typescript}/src/semantic.rs`,
  `plugins/sdk-lsp/src/{resolve,lib}.rs` (2 unlinked usages in
  `core/src/mcp/front.rs`, a different `Candidate`).
  `find_callers(resolve::resolve)` returned no CALLS edges (the plugins call
  it through the `lib.rs` re-export, listed as an excluded reference); the
  three call sites were then read with grep (`lsp::resolve(` in each
  plugin's `semantic.rs`).
- What reports a missing server:
  `find_references(record_language_semantic_pass_failure)` -> only unlinked
  usages (`core/src/daemon/semantic.rs` and tests; `core-index` re-export),
  so grep confirmed the readers: `core/src/mcp/provenance.rs` `resolve`
  (`semantic_pass_error`) and `core/src/cli/status.rs`
  (`semantic_pass_failures`); `search_code("MCP instructions ... semantic
  tier is absent and why")` -> `provenance.rs` types, and no hit in
  `instructions.rs`, which grep confirmed reads no `semanticPassError`.
