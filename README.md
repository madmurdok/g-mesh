# g-mesh

Local structural code-graph indexer for AI agents, exposed as an MCP server.
Ships four bundled language plugins — Go, Python, Rust, TypeScript/JavaScript
(`g-mesh plugins list`). Resolution is structural (tree-sitter) first, with a
semantic pass over it that drives each project's own language server —
`go/types` for Go, `pyright` for Python, `rust-analyzer` for Rust, `tsserver`
for TypeScript/JavaScript — for the questions a name-matching layer cannot
answer (for TypeScript/JavaScript, e.g. the members of an `import * as ns`
namespace import). See `REQUIREMENTS.md` and `docs/architecture/g-mesh-v1.md`
for the full design.

GDScript (Godot) is an optional plugin, published with every release but not
in the main archive. Add it with `g-mesh plugins install gdscript` and restart
the daemon (`g-mesh stop`). Re-installing or upgrading g-mesh replaces the
install directory, so run that command again after each upgrade.

## Layout

The repository is one cargo workspace (`Cargo.toml` at the root), so
`cargo build` and `cargo test` from here cover every Rust crate and the build
output lands in `target/`.

- `core/` — the `g-mesh` binary (`mcp-shim` + the per-project `daemon`),
  SQLite storage, graph queries, file watcher, and the MCP tool surface.
- `wire/` — the core ⇆ plugin wire protocol types, and nothing else. Its own
  crate so core and a Rust plugin share one declaration without a plugin
  linking core; core re-exports it as `protocol::types`.
- `plugins/typescript/` — TypeScript/JavaScript language plugin, built on
  `plugins/sdk`: tree-sitter parsing, bulk indexing, incremental reparse. A
  cargo workspace member, spawned by the daemon as a child process, one
  instance per project.
- `plugins/go/` — Go language plugin: tree-sitter parsing plus a `go/types`
  semantic tier. Its own Go module (`go.mod`), not a cargo workspace member,
  built by `core/build.rs` into a prebuilt binary.
- `plugins/sdk/` — everything a Rust language plugin needs that is not its
  language: protocol loop, walk, incremental diff, ids. See "Writing a
  language plugin".
- `plugins/rust/` — Rust language plugin, built on `plugins/sdk` with a
  `rust-analyzer` semantic tier. A cargo workspace member, so `cargo
  build`/`cargo test` from the repository root cover it.
- `plugins/python/` — Python language plugin, built on `plugins/sdk` with a
  `pyright` semantic tier. A cargo workspace member, so `cargo build`/`cargo
  test` from the repository root cover it.

The daemon and shim are one binary (`target/{debug,release}/g-mesh`);
each plugin is a separate executable the daemon launches.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/madmurdok/g-mesh/main/scripts/install.sh | sh
```

**What it runs on.** Intel and Apple Silicon macOS; x86_64 Linux with
**glibc 2.34 or newer** — Ubuntu 22.04+, Debian 12+, RHEL 9+, Fedora 35+;
Windows x86_64 through `install.ps1`. There is no aarch64 Linux build and no
musl build. The glibc floor is not a guess: GM-332 measured it by starting
the published artifact in containers, and below 2.34 it does not start at all
(`libc.so.6: version 'GLIBC_2.34' not found`), which rules out **Ubuntu
20.04, Debian 11, RHEL 8, Amazon Linux 2 and CentOS 7**. Two things put it
there — glibc 2.34 itself, which moved `pthread_create` and `dlopen` into
libc so that *every* Rust binary built against it requires 2.34, and ONNX
Runtime's C++, which needs GLIBCXX_3.4.29 (GCC 11). They land on the same
distros, so dropping the embedding runtime would not widen this by one
release. `install.sh` checks the version before downloading and refuses with
that explanation rather than letting you install 50MB that cannot exec.

`scripts/install.sh` detects the platform, downloads the matching release
archive, **verifies its SHA-256 before unpacking anything** (a mismatch aborts
with both hashes printed and installs nothing), runs the downloaded binary once
to prove it executes and discovers its plugin, and only then installs. It needs
neither Rust nor Node.js: the archive carries the core binary and every bundled
plugin as a native binary.

What lands on disk is a *directory*, not one file — by default `~/.g-mesh/bin`:

```
~/.g-mesh/bin/
  g-mesh                 the core binary
  plugins/typescript/    the JS/TS plugin core discovers beside it
  plugins/go/            the Go plugin, discovered the same way
  plugins/rust/          the Rust plugin, discovered the same way
  plugins/python/        the Python plugin, discovered the same way
  LICENSE*, README.md
```

Those two halves have to stay together: core looks for `plugins/` next to the
running executable, so a lone `g-mesh` copied onto your `PATH` is a binary that
cannot index anything. That is also why the script creates no
`/usr/local/bin/g-mesh` symlink — `std::env::current_exe()` does not resolve
symlinks on macOS, so a symlinked g-mesh would hunt for its plugin beside the
symlink and find nothing. The install directory itself goes on `PATH`
instead, and by default the script puts it there, the way rustup does: it
appends one block, between `# >>> g-mesh installer >>>` and
`# <<< g-mesh installer <<<`, to the rc file of the shell in `$SHELL`:

| Shell | File |
|---|---|
| zsh | `~/.zshrc` |
| bash | `~/.bashrc` on Linux, `~/.bash_profile` on macOS (or an existing `~/.bash_login`/`~/.profile` when there is no `~/.bash_profile`) |
| fish | `~/.config/fish/conf.d/g-mesh.fish` (`fish_add_path`) |
| anything else | `~/.profile` |

Nothing is written when the directory is already on `PATH` or the block is
already there, so re-running the installer changes nothing. The summary names
the file it edited; restart your shell to pick it up. To keep your rc files
untouched, pass `--no-modify-path` or set `G_MESH_NO_MODIFY_PATH=1`: the
script then prints the line to add yourself:

```bash
export PATH="$HOME/.g-mesh/bin:$PATH"
```

Flags go through the pipe with `sh -s --`, or as environment variables:

```bash
curl -fsSL .../install.sh | sh -s -- --version 2.7.0          # pin a release
curl -fsSL .../install.sh | sh -s -- --install-dir ~/opt/g-mesh
curl -fsSL .../install.sh | sh -s -- --no-modify-path         # leave rc files alone
G_MESH_VERSION=2.7.0 G_MESH_INSTALL_DIR=~/opt/g-mesh sh install.sh
```

Uninstalling is `rm -rf ~/.g-mesh/bin`, plus deleting the
`# >>> g-mesh installer >>>` block from your rc file (or
`~/.config/fish/conf.d/g-mesh.fish`) — settings, project indexes and the
embedding model live elsewhere under `~/.g-mesh` and survive it.

**Pointing an MCP client at a fixed install directory.** g-mesh finds its
language plugins as `plugins/<language>/plugin.toml` beside the `g-mesh`
binary, so never copy bare binaries into that directory: a flat copy discovers
no plugins at all. Install or refresh it with:

```bash
scripts/refresh-mcp-install.sh --install-dir ~/.local/share/g-mesh/bin                  # latest release
scripts/refresh-mcp-install.sh --install-dir ~/.local/share/g-mesh/bin --version 2.7.0  # a pinned release
scripts/refresh-mcp-install.sh --install-dir ~/.local/share/g-mesh/bin --local          # build this checkout
```

It installs through install.sh (never touching rc files or `~/.g-mesh`),
checks that `g-mesh plugins list` finds every bundled plugin in that
directory (`plugins list` prints each plugin's `dir=`), and stops the
daemons still running the replaced binary.

**Windows is not supported by this script.** That target ships a `.zip`, which
a POSIX shell has no portable way to unpack, so the script refuses instead of
pretending — and points at `scripts/install.ps1`, its PowerShell counterpart:

```powershell
irm https://raw.githubusercontent.com/madmurdok/g-mesh/main/scripts/install.ps1 | iex
```

It is the same design, not a different one: download, **verify the SHA-256
before unpacking anything**, run the downloaded binary once to prove it
executes and discovers its plugin, then install — same default location
(`$env:USERPROFILE\.g-mesh\bin`), same reason the binary and `plugins\` are
never separated (`current_exe()`-relative plugin discovery breaks the same
way behind a Windows shortcut or `doskey` alias that it does behind a macOS
symlink), and the same refusal to skip the checksum. Flags and environment
variables mirror install.sh's:

```powershell
irm .../install.ps1 | iex; Install-GMesh -Version 2.7.0     # pin a release
irm .../install.ps1 | iex; Install-GMesh -InstallDir C:\opt\g-mesh
$env:G_MESH_NO_MODIFY_PATH = '1'; irm .../install.ps1 | iex  # leave PATH alone
$env:G_MESH_VERSION = '2.7.0'; pwsh scripts/install.ps1
```

By default it also appends the install directory to your *user* `PATH`
(once; a re-install leaves it as is), and new terminals pick it up.
`-NoModifyPath` or `$env:G_MESH_NO_MODIFY_PATH = '1'` skips that and prints
the command instead.

Uninstalling is `Remove-Item -Recurse -Force $env:USERPROFILE\.g-mesh\bin`,
plus removing that directory from your user `PATH` (Settings → *Edit
environment variables for your account*).

This installs the artifact; it does not by itself prove that artifact works
end to end on Windows — that is GM-333 (a release-workflow step that runs
each published artifact on its own runner), a separate, narrower claim than
"the installer downloads, verifies and unpacks it correctly."

**Until a release is published, this installs nothing.** A release is created
as a draft, invisible with 404 download URLs, and published by the release
workflow once every asset is uploaded (see "Cutting a release" below). A build
that is still running or failed leaves nothing to install. The script says exactly that, with
what to do about it, instead of showing a bare 404 — until then the
build-from-source path below is the only one that works.

## Prerequisites

- Rust toolchain (`cargo`, stable) — build the core and the TypeScript, Rust
  and Python plugins (all cargo workspace members).
- Go toolchain (`go` on `PATH`) — `core/build.rs` builds the bundled Go
  plugin automatically whenever core is built. It is best-effort: a missing
  toolchain only prints a `cargo:warning`, it does not fail `cargo build`. Without it, the checkout
  simply has no working Go plugin — `g-mesh plugins list` won't show `go`,
  and a dev-checkout daemon (which discovers every bundled plugin
  unconditionally) won't start until it is built some other way.

## Build

```bash
# 1. Core (Rust binary: g-mesh, with the mcp-shim/daemon subcommands)
cargo build --release -p g-mesh
# -> target/release/g-mesh
# core/build.rs also builds the Go plugin here, best-effort, as long as a
# Go toolchain is on PATH (see Prerequisites) -> plugins/go/g-mesh-plugin-go

# 2. JS/TS plugin
cargo build -p g-mesh-plugin-typescript
# -> target/debug/g-mesh-plugin-typescript

# 3. Rust plugin
cargo build -p g-mesh-plugin-rust
# -> target/debug/g-mesh-plugin-rust

# 4. Python plugin
cargo build -p g-mesh-plugin-python
# -> target/debug/g-mesh-plugin-python
```

Build order doesn't matter, but all four are required — a dev checkout's
daemon discovers every bundled plugin unconditionally and refuses to start
(hard failure) if it can't spawn one of them. The TypeScript, Rust and Python
plugins are looked up next to the running `g-mesh` binary, so a
`target/release/g-mesh` needs them built with `--release` too (`cargo build --workspace --release`).

### 5. Embedding model (optional — only `search_code` needs it)

The seven structural tools work with nothing else installed. `search_code`,
the semantic one, needs a model directory that **you fetch explicitly** —
nothing in g-mesh ever downloads anything on its own, by design (that is
enforced by a test: the HTTP client is reachable from this one command and
from nowhere else in the codebase). Using the binary built in step 1
(`target/release/g-mesh`, until it is on your `PATH`):

```bash
g-mesh model fetch
# -> ~/.g-mesh/models/jina-embeddings-v2-base-code/{model.onnx,tokenizer.json}
# -> ~/.g-mesh/models/g-mesh-reranker-l6-qat/{model.onnx,tokenizer.json}   (the rerank model)

g-mesh model status   # where the weights are expected, and whether they're there
```

`model fetch` also downloads the cross-encoder `search_code` reranks with
(see "Tools exposed"), the selected *variant* ([ADR 0044](docs/adr/0044-qat-reranker-variant.md)):
`qat` (the default, for every language), `cross-encoder/ms-marco-MiniLM-L6-v2`
trained further on code search pairs, published as
`madmurdok/g-mesh-reranker-l6-qat` at revision
`571bcbacd27c2999bb7b06bb765c6cd8a17bd8bc`, its int8 export
(`onnx/model_quint8.onnx`, 23 MB, saved as `model.onnx`), into
`~/.g-mesh/models/g-mesh-reranker-l6-qat`, checked against a pinned SHA-256
like the embedding model, and again by the daemon when it loads it. The
other variant, `l6`, is `cross-encoder/ms-marco-MiniLM-L6-v2` itself at
revision `233902d25c440f23af6f7d6e94d2946bac0bee0a`
(`onnx/model_quint8_avx2.onnx`), in `~/.g-mesh/models/ms-marco-MiniLM-L6-v2`;
each variant ranks at its own blend weight. **To go back to `l6`**, set
`[rerank] model = "l6"` in `~/.g-mesh/config.toml` or
`G_MESH_RERANK_MODEL=l6`, run `g-mesh model fetch` if `l6` is not fetched
yet, and restart the daemon (`g-mesh stop`). Until `qat` is fetched, a daemon
that finds `l6` already fetched ranks with `l6` as the fallback, and the
daemon log and `g-mesh status` say so; an explicit choice never falls back.
`G_MESH_RERANK_BETA` replaces the blend weight of the variant actually
loaded, never of a fallback.
`--no-rerank` skips the rerank model; `G_MESH_RERANK_MODEL_DIR` puts the
selected variant elsewhere (with no variant set, that is `qat`, so a
directory holding `l6`'s files needs `l6` selected)
(`G_MESH_MODEL_DIR` names the embedding model's own directory, so it cannot
also hold this one). Without it
`search_code` keeps the embedding order, says so once in the daemon log, and
adds a `hint` to one first page per daemon; `g-mesh status` shows it as
`rerank model: missing`. A model whose files are there but fail to load (a
sha256 mismatch) shows as `failed to load`: `model fetch` keeps a file of the
pinned size, so delete the rerank directory first, then fetch. `model fetch`
fetches the rerank model even when it refuses to fetch a non-default
embedding model. **If you fetched models before 3.18.0, run `g-mesh
model fetch` again after upgrading** (then restart the daemon with `g-mesh
stop`): releases before it did not download the rerank model, and an upgrade
does not fetch it for you.

`G_MESH_EMBED_MODEL` (or `[embedding] model`) selects the embedding model:
`jina` (the default) or `cre`, a code-search fine-tune of CodeRankEmbed
([ADR 0045](docs/adr/0045-embedding-model-variant.md)). `cre` is not published
yet, so selecting it keeps `jina`; each model has its own floors and rerank
blend weight, and an index is re-embedded when the model changes. Model names
are matched ignoring case, and an alias names its model: a config that says
`model = "jina"`, `"cre"` or `"Jina-Embeddings-V2-Base-Code"` now selects that
pinned model in its own directory, where it used to name a custom model under
`~/.g-mesh/models/<that name>`. An unknown `G_MESH_EMBED_MODEL` is ignored with
one log line, and the project's `[embedding] model` applies. `g-mesh init`
writes no `[embedding] model` into `config.toml`, and `g-mesh config` writes one
only when you answer its prompt; the `model = "jina-embeddings-v2-base-code"`
line older releases' `init` wrote there is removed once per project, so a
project that never chose a model follows the default. A model line written
after that, the default's name included, is your choice and is kept.

**If you are comparing two indexes, point `G_MESH_MODEL_DIR` at an empty
directory in both arms.** Embedding generation, not indexing, dominates a
re-index: measured on go-gin (GM-372), 142.9s with the weights present against
10.4s without, for node and edge dumps that are byte-identical. So an A/B about
*index shape* spends its time generating vectors the comparison never reads —
and spends long enough that the machine's own load becomes a variable in it.
That is not hypothetical: the first attempt at that measurement had to be
abandoned mid-ripgrep after the vector count moved 3,514 → 3,539 over several
minutes at load average ~200, which is a moving index, not a stable arm.


That is `jina-embeddings-v2-base-code` (Apache-2.0), pinned to revision
`516f4baf13dec4ddddda8631e019b5737c8bc250`, in its int8 quantization
(`onnx/model_quantized.onnx`, saved as `model.onnx`, ~154 MiB; embedding peaks
at about 0.8 GB of RSS) — which is why it is neither vendored nor downloaded
behind your back. Releases before 3.17.0 shipped the fp32 export (~612 MiB, about
1.6 GB of RSS while embedding); int8 matched it on retrieval and in an
agent-level check ([ADR 0011](docs/adr/0011-embedding-model-int8.md)). If you
fetched the fp32 weights before, run `g-mesh model fetch` again: it replaces a
`model.onnx` of the wrong size, the daemon will not load the old one, and
every stored vector is re-embedded once in the background. Each
file is checked against a pinned SHA-256 and only then moved into place, so an
interrupted download never leaves a truncated `model.onnx` that loads as
garbage. Each fetch downloads to a `.partial` of its own, so concurrent
fetches into one directory do not disturb each other; a fetch that was killed
leaves its partial behind, and the next `g-mesh model fetch` deletes any
partial of the same file untouched for an hour. Pass `--dir`, or set `G_MESH_MODEL_DIR`, to
put it elsewhere; the command and the loader share one resolution function, and
now pass it the same model name too — they used to share the function and hand
it different arguments, which is a way of disagreeing that sharing a function
does not prevent.

`G_MESH_MODEL_BASE_URL` points the download somewhere else — a mirror inside
your network, or a GitHub release's assets, anything serving `model.onnx` and
`tokenizer.json` side by side under one prefix (and the rerank model's two
under `<prefix>/<its directory>/`: `g-mesh-reranker-l6-qat` for the default
`qat`, `ms-marco-MiniLM-L6-v2` for `l6`). It is *prepended* to the
sources rather than replacing them, so an unreachable mirror costs a slower
download instead of a failed one, and the output names every attempt: if you
set this to keep traffic off the public internet, you will be told when it
went there anyway rather than finding out later. `core/scripts/fetch-embedding-model.sh`
reads the same variable, and a test asserts the two never drift apart on it.

Safe by construction, which is why it is offered at all: the SHA-256 of both
files is pinned into the binary and checked before anything is moved into
place, so a mirror cannot serve different bytes than upstream. A substituted
asset fails the same check a corrupted download already fails. Adding a second
source therefore buys availability without spending any trust — and upstream
stays first among the built-ins, so the project never quietly becomes the
origin of weights it only redistributes.

That matters if you set `[embedding] model` to something other than the
default. The model directory is named after the model, so the daemon reads
`~/.g-mesh/models/<your-model>/` — and `model fetch` can only download the
default, whose URLs and digests are the only ones pinned here. Rather than
fetch the wrong weights into a directory nothing reads, it refuses inside such
a project and names the directory you need to fill yourself; `model status`
reports that same directory, says which model name it resolved and where the
name came from, and notes that fetching cannot fill it. Outside a project, and
with an explicit `--dir`, both behave exactly as before.

The download is HTTPS from the binary itself — no `curl`, no Python, no
Hugging Face CLI. `core/scripts/fetch-embedding-model.sh` does the same
download as a shell one-liner and is kept for a checkout with nothing built
yet; it skips the checksum.

Skipping this step entirely is a perfectly good choice. Everything else works;
`search_code` just reports that semantic search is unavailable.

A binary built this way finds every bundled plugin, TypeScript included, the
same way: by discovering `plugins/<language>/plugin.toml` (next to the `g-mesh`
binary in a release archive, or in this checkout for a dev build). A
cargo-built plugin's manifest names its binary as
`${G_MESH_BIN_DIR}/g-mesh-plugin-<language>`, the directory the running
`g-mesh` lives in, so `cargo build --workspace` (with `--release` for a
release `g-mesh`) is all a checkout needs. To run a plugin build of your own,
put its `<language>/plugin.toml` under `~/.g-mesh/plugins/`, which takes
precedence over the bundled one.

### Release artifacts

`scripts/build-targets.sh` builds and packages one archive per Rust target
triple — `g-mesh-v<version>-<triple>.tar.gz` (`.zip` on Windows) plus a
`.sha256`, written to `dist/`:

```bash
scripts/build-targets.sh                      # host target
scripts/build-targets.sh x86_64-apple-darwin  # a specific one
scripts/build-targets.sh --list               # the four supported triples
```

`.github/workflows/release.yml` runs that same script across four native
runners (Intel macOS, Apple Silicon, Linux, Windows) from one trigger, so CI
artifact names are reproducible locally. Native runners rather than true
cross-compilation because `rusqlite`(bundled)/`tokenizers`(onig)/`sqlite-vec`
compile C for the target and `ort` links ONNX Runtime statically against a
per-platform C++ stdlib.

Each archive holds a complete install, not just the binary:

```
g-mesh-v<version>-<triple>/
  g-mesh                                  the core binary
  plugins/typescript/
    g-mesh-plugin-typescript[.exe]        the JS/TS plugin - a plain cargo
                                           binary, no runtime to embed
    plugin.toml                           how core discovers and spawns it
  plugins/go/
    g-mesh-plugin-go[.exe]                the Go plugin - one static,
                                           CGO-free binary cross-compiled for
                                           this target, no runtime to embed
    plugin.toml                           how core discovers and spawns it
  plugins/rust/
    g-mesh-plugin-rust                    the Rust plugin - a plain cargo
                                           binary, no runtime to embed
    plugin.toml                           how core discovers and spawns it
  plugins/python/
    g-mesh-plugin-python                  the Python plugin - a plain cargo
                                           binary, no runtime to embed
    plugin.toml                           how core discovers and spawns it
  LICENSE, LICENSE-MIT, LICENSE-APACHE, README.md
```

The Go plugin (GM-283) needs no native runner at all, unlike the other
three — `scripts/bundle-go-plugin.sh` cross-compiles it
(`CGO_ENABLED=0 GOOS=... GOARCH=...`) into one static binary for any target
from any host, and writes an installed `plugin.toml` naming that binary.

The JS/TS, Rust and Python plugins are cargo binaries in core's own
workspace. `scripts/bundle-plugin.sh` (JS/TS, GM-326),
`scripts/bundle-cargo-plugin.sh <rust|python>` (GM-288, GM-298)
each build their crate for the target with
`cargo build --target <triple>`, the same way `build-targets.sh` already
builds core, and write an installed `plugin.toml` naming the binary they
staged. The Python plugin ships via
`scripts/bundle-cargo-plugin.sh python` — it is a tree-sitter-based structural
extractor written in Rust, not a program run by a Python interpreter, so
**no Python interpreter is required on the machine being indexed** for the
structural tier it ships today. A future semantic tier over `pyright` would
need `pyright` installed separately, the same way the TypeScript plugin's
semantic tier needs `vtsls`.

**No Node.js required for indexing.** The JS/TS plugin is a native binary
(tree-sitter grammars linked in), so the whole structural graph is built on a
machine with no Node installed. The archive does *not* carry a TypeScript
language server. The semantic pass that upgrades unresolved edges drives
TypeScript 7's native server (`tsc --lsp`) first and `vtsls` otherwise, the
first that answers of: the managed native server, `tsc` (TypeScript 7 or
later; an older `tsc` is passed over) or `tsgo` on `PATH`, the managed vtsls,
`vtsls` on `PATH`. `g-mesh servers install typescript` downloads the managed
ones (the native server is one ~12 MB package for this machine's OS and CPU); `npm install -g typescript@7` is the recommended `PATH` install (the
native server needs no Node.js to run; vtsls,
`npm install -g @vtsls/language-server`, does). Never the indexed project's
own `node_modules/.bin`, never `npx`, and never the project's own TypeScript
or tsconfig plugins, so indexing runs no project code; the native server's
automatic type acquisition is switched off, so it runs no `npm` either.
Without a server the semantic pass is skipped and every structural edge is
still indexed. Why native first:
[ADR 0049](docs/adr/0049-typescript-native-server-first.md).

Building an archive needs Rust and Go, not Node, and each archive is built on
the platform it targets, because core and the cargo plugins compile C (SQLite,
Oniguruma, tree-sitter grammars) for that target.

### Cutting a release

1. Push the release branch (`git push origin release-<version>`) and wait for
   `ci.yml` to go green on its tip. Only then merge it. `ci.yml` runs on
   `release-*` pushes, but a branch that is never pushed is never tested:
   3.8.0 through 3.10.1 were merged locally and reached `main` without a
   single CI run, which is how v3.10.0 was tagged with nothing to publish
   (GM-391).
2. Merge the release branch (with `core/Cargo.toml`, `wire/Cargo.toml`,
   `walk/Cargo.toml`, `manifest/Cargo.toml`, `plugins/sdk/Cargo.toml` and
   `plugins/sdk-lsp/Cargo.toml`,
   which must all agree,
   already bumped to the new version) into `main` with `--no-ff` and the
   subject `merge: release-<version> into main`. `plugins/rust`,
   `plugins/python` and `plugins/typescript` carry their own version: bump a
   plugin's `Cargo.toml` and `plugin.toml` only if it changed since the
   previous release tag (see `docs/architecture/plugin-modularity.md`,
   "`plugin_version`: two rules, not one").
3. Run `scripts/cut-release.sh <version>` on `main`. It refuses unless the
   merged release commit is the tip of `origin/release-<version>`, its tree equals
   that tip's tree, and ci.yml passed a full run on it — so step 1 cannot be skipped
   silently. It verifies the crate
   version (core's and every release-versioned member's, plus each
   workspace plugin's own version rule), working tree and
   branch state, waits for (or
   requires) a green full `ci.yml` run on the release tip whose "Test sections
   cover the whole suite" step succeeded (dispatch it with
   `gh workflow run ci.yml --ref release-<version>`; `--ci-timeout <min>`,
   default 90), runs no test suite itself, and creates an annotated
   `v<version>` tag locally — it does not push by default, since pushing the
   tag is what starts the public four-platform build and a Release.
   Pass `--push` to push it in the same step, or run the printed
   `git push origin v<version>` yourself when ready.
4. The tag run publishes the Release after all four legs pass. If the
   `publish` job fails, fix the cause and re-run the job: it publishes a
   Release that is still a draft.

## How it finds a project

`g-mesh mcp-shim` takes no arguments. It resolves the project root — the
only project identity it needs, hashed to derive the daemon's socket, lock
and SQLite paths under `~/.g-mesh/projects/<hash>/` — like this:

1. **`CLAUDE_PROJECT_DIR`**, if set. Claude Code sets this in every stdio
   MCP server it spawns, in every registration scope (local/project/user) —
   unlike the process's own `cwd`, which Claude Code's docs call unreliable
   for this. This is what lets `g-mesh` be registered *once, globally* and
   still get the right project per session.
2. Otherwise, the shim's own **current working directory** — the only
   option for an MCP client that isn't Claude Code, and how earlier versions
   of this doc had you register it (once per project, cwd pinned at
   registration time).

`CLAUDE_PROJECT_DIR` is an ordinary environment variable, so it is **inherited
by everything a Claude Code session starts**, however deep — and the shim
cannot tell "my own MCP client set this" from "an MCP server four processes up
did". Anything that runs `g-mesh mcp-shim` from inside such a process (a
wrapper script, a task runner, a test suite) is therefore served the
*session's* project, whatever `cwd` it set. Clear the variable for the child
if you meant `cwd` to decide. On a cold start the shim now says which root it
picked and where the root came from, on stderr, so a redirected shim shows up
in the client's server log rather than as an empty answer.

The shim is a stateless proxy: on first connect for a project it bootstraps
a detached daemon (`g-mesh daemon --project-root <root>`), which opens the
project's SQLite index and serves the MCP tool surface over a per-project
endpoint (an `AF_UNIX` socket on Linux and macOS, a named pipe on Windows)
right away — connecting and listing tools cost nothing on their own. Building
the initial index, if the project has never been indexed (see below), and
starting the file watcher both wait for the first tool call that actually
needs them; each bundled language's plugin is likewise spawned lazily, on the
first call that touches that language. See
`docs/architecture/lazy-indexing.md` for the full design and why connecting
alone is free. The daemon outlives the shim and is reused by later
connections for the same project.

## Is this worth registering?

Honest answer, from actual measurement (full numbers in
`../g-mesh-bench/docs/results/v0.2.0-session-economy-findings.md`): on simple
lookup-shaped questions (find a definition, list a file's exports, an
unambiguous `find_implementations`) g-mesh costs *more* tokens than an agent
just using Read/Grep/Glob — about +46% in isolated measurement, and worse
(+67%) inside a long continuing session at the time of that measurement,
because the fixed tool-schema cost is paid on every turn rather than once.
That specific +46%/+67% figure is from v0.2.0 and predates several
schema/response-size trims since (0.8.0's redundant-field cut, 0.13.0's
server-instructions truncation fix) that shrank the same fixed cost this
number is measuring — the gap is very likely narrower now, but hasn't been
remeasured on this exact "simple lookup" task shape; don't treat +46%/+67%
as current without rerunning that experiment. What *is* current (see the
`gmesh-configured` default and its own measurements in `g-mesh-bench`,
including a same-day comparison on a real code-edit task where the
`gmesh-configured` arm came in at roughly half baseline's turns and cost) is
that this fixed-cost problem does not show up the same way on harder task
shapes — see below.

Where it wins, consistently and by a wide margin, is multi-hop questions
(chained relationships — "which files call both X and Y", "what implements
this interface, and which of those also call Z") and ambiguous-name
resolution (two same-named symbols declared in different scopes or files).
On these, a grep-based agent has real, unbounded tail risk — 20-40+ tool-call
round-trips, 300-580k tokens, occasionally exhausting a real budget outright
— while g-mesh keeps the same class of question in a bounded 11-15 turns and
gets an answer grep cannot reach even in principle (re-export chains,
same-qualified-name-but-different-declaration symbols).

**Registration guidance**: worth registering for codebases where cross-file
impact analysis, deep call graphs, or ambiguous naming are a real, recurring
cost — monorepos, large multi-package projects, codebases with several
same-named exports across modules. Not worth it for a small, single-package
project where most real questions are simple lookups grep already handles
fine — there the fixed tool-schema cost has nothing to pay itself back
against. This is a per-project decision, orthogonal to the global-vs-per-project
*scope* question the next section covers — that's about where a registration
applies once you've decided to register at all.

### Reducing self-verification cost (optional)

A repeated pattern in g-mesh-bench's own measurements
(`../g-mesh-bench/docs/results/v0.4.0-disambiguation-tail-findings.md`):
Claude Code often re-checks an already-correct, already-complete g-mesh
answer with an extra manual grep anyway — on the benchmark's hardest
disambiguation task this tail alone was 54-72% of that task's total spend.
Restating the guarantees in the MCP server's own instructions did not stop
it, in repeated live spot-checks.

Most of that turned out not to be a wording problem. Until this was fixed,
*every* edge left the extractor `resolved: false`, including the ones it had
matched against a declaration sitting in the same file — so on a typical
`find_callers` result the majority of rows carried the marker that the tool
instructions describe as the row worth double-checking. The agent's extra
grep was a rational response to that. Two genuine wrong-edge bugs behind it
were fixed at the same time (a call to a local shadowing a same-named
file-level function, and a bare name matching a class member no bare name can
reach), and a same-file edge now says `resolved: true`. Corpus-wide that
moves `resolved: false` from 100% of edges to ~8% — the cross-file ones core
really could not confirm.

Measured on the same prompt against the same project, before and after
(4 samples each, `claude -p`, sonnet): mean cost $0.081 → $0.050, mean turns
6.5 → 4.25, and the long verification tails (one run spent 6 greps and 3 reads
re-checking rows) disappeared. What is left in the "after" runs is a single
grep serving a question g-mesh does not answer at all — "which *other*
symbols have similar names?" — not a re-check of what it did answer.

The other half of trusting `resolved: true` is knowing what tier produced it.
A same-file edge is confirmed by parsing alone, but a cross-file edge that
needed a language's semantic tier — `rust-analyzer`, `pyright` — means one
thing when that tier ran for this project and something narrower when it
did not, and until GM-382 nothing in the response said which. Since GM-382,
`find_references`/`find_callers`/`find_callees`/`find_implementations` carry
a response-level `provenance: {language, semanticTier: "absent"}` block, but
only when the anchor's language declares a semantic tier that has not
completed here — a healthy response stays silent, the same way `resolved`
staying `true` does. So a guarantee measured with a language's semantic tier
present is a guarantee about that tier being present, not a universal one:
a new language, or the same language on a machine without its tool
installed, is a new measurement. `provenance` closes the one case that used
to be silent about this everywhere; it does not make the guarantee itself
universal.

If you still want to trim that last step, put a short instruction in your
project's `CLAUDE.md` (a task/project prompt reaches the model more reliably
than a server capability description does). `g-mesh init --agent <tool>`
writes it for you into `AGENTS.md`, between
`<!-- g-mesh:agents-md:begin -->` and `<!-- g-mesh:agents-md:end -->`
markers, and re-running it after an upgrade refreshes that block to the
installed version's text. Anything between the markers is replaced on a
refresh, so keep your own notes outside them. If you paste the snippet by hand
instead (a global `~/.claude/CLAUDE.md`, say), re-copy it after an upgrade;
this is the exact text `init` writes:

```markdown
# Code search (TypeScript/JavaScript, Rust, Python, Go projects)

- Prefer g-mesh (`mcp__g-mesh__*`) for cross-file impact analysis, ambiguous naming (same symbol name declared in different scopes/files), and call-graph/multi-hop questions (callers, implementations, transitive dependencies) — grep can't resolve these reliably and has real unbounded cost (many round-trips, occasionally very expensive) when it tries. For simple, unambiguous single-symbol lookups, grep/`Explore`/manual reading is often just as fast and cheaper — g-mesh's tool schema adds fixed overhead per turn that doesn't pay for itself on easy questions (measured: g-mesh costs *more* tokens than grep on simple lookups, both isolated and in a long session — see `g-mesh-bench/docs/results/v0.2.0-session-economy-findings.md`). Fall back to grep when g-mesh returns no result, errors, or the target isn't something it tracks (non-code files, config, CSS, etc.).
- No manual indexing command exists or is needed. The g-mesh daemon bootstraps and indexes a project automatically on its first tool call in that project's directory. On first use in a new project, just issue any g-mesh call (e.g. `get_file_outline` on a source file) to trigger indexing, then proceed.
- When the g-mesh server covers a folder of several projects, call `select_project` first. In Claude Code its tools may be deferred: load them (ToolSearch) before the first call.
- Trust a complete answer from the structural tools (`find_*`, `get_dependencies`). A response says when it is not complete or not exact (`hasMore`, `truncated`, `allUnresolved`, a `resolved: false` row, a `resolvedBy` other than `id`/`qualifiedName`/`name`/`qualifiedNameSuffix`), and its `hint`/`explanation` says what to do next. Absent those, do not re-check it with grep or Read: that re-verification is the most expensive habit these tools have.
- `find_definition` returns the declaration's source in `source.text`: do not Read the file after it unless `source.omittedLines` says it was cut.
- The index serves the checkout it was built on. In a `git worktree` on another branch, trust g-mesh for code the branch has not changed and read the changed files directly.
- When delegating, put this section in the subagent's brief: a subagent does not inherit it, and it may need to load the g-mesh tools too. grep is still right there for one known symbol or for non-code.
```

Prefer that shape over a blanket "never verify anything". `resolved: false`
is now a narrow, accurate flag rather than a blanket disclaimer, so an
instruction that suppresses it throws away the one honest quality signal in
the response — and the measurements above show the expensive part of the tail
is already gone without it.

**A second, unrelated truncation bug (fixed in 0.13.0):** Claude Code
truncates an MCP server's `instructions` field at 2KB — a single flat cap on
that one field, independent of and not shared with each tool's own 2KB
`description` budget. `GMeshMcpServer::get_info()`'s instructions text had
grown to 3016 bytes, so the model never saw the back half of it, including
the single most directly actionable line ("only fall back to grep when you
specifically suspect a variable-receiver method call was missed, not as a
routine double-check"). Trimmed to 1804 bytes with the core anti-grep rule
moved to the front, per Claude Code's own documented advice to put critical
details near the start of a field that might get cut.

That fix helped, but did not close the gap alone — evidence for the same
point this section already makes above. A live before/after comparison
(`g-mesh-bench`, `G_MESH_BENCH_REPS=low`, 8 `task-tracker-mcp` tasks, `gmesh`
arm): mean turns 3.8 → 3.1 (matching the `gmesh-trusted` arm's 3.1) and
sessions with a habitual re-grep after a fully-resolved (`resolved: true`,
`allUnresolved: false`) answer dropped from 4/8 to 1/8 — real progress, but
not zero. The one remaining case was an ordinary symbol lookup re-checked
with grep for no signaled reason at all, confirming again that a
well-written, correctly-sized server instructions field narrows the habit
but a project-level `CLAUDE.md` instruction (the snippet above) is still
what actually closes it.

## Register with an MCP client

**Recommended (Claude Code): register once, globally.** Since the shim reads
`CLAUDE_PROJECT_DIR`, a single user-scoped registration works for every
project you open Claude Code in — no per-project setup:

```bash
claude mcp add g-mesh -s user -- /path/to/g-mesh/target/release/g-mesh mcp-shim
```

**Fallback (any other stdio MCP client): register per project.** Run from
inside the target project's directory, so the client's own `cwd` — and
therefore the shim's, absent `CLAUDE_PROJECT_DIR` — is the project root:

```bash
cd /path/to/target-project
claude mcp add g-mesh -- /path/to/g-mesh/target/release/g-mesh mcp-shim
```

## First run: the initial index

Connecting to a project's daemon for the first time costs nothing by itself —
`initialize` and `tools/list` answer at once, and nothing is walked yet. The
walk starts lazily, on the first tool call that actually needs the index (see
`docs/architecture/lazy-indexing.md`), and that call waits for it to finish
before answering: the whole tree once (gitignore-aware, skipping `.git`,
`node_modules`, `dist`, and `.claude`), parsing every file each bundled
plugin claims by extension — `.ts`/`.tsx`/`.mts`/`.cts`/`.js`/`.jsx`/`.mjs`/
`.cjs` for TypeScript/JavaScript, `.go` for Go, `.py`/`.pyi` for Python,
`.rs` for Rust. Every structural tool answers as soon as that walk is linked;
`search_code` alone also waits for the embedding pass that follows it, for at
most 20 s (`G_MESH_SEARCH_EMBEDDING_WAIT_MS`); past that it answers from the
symbols embedded so far, with a leading note and a `partial` field. Expect
that first call to take proportionally longer on a large project; every
later call is immediate.

The walk is a cold start, not a startup routine: it runs only until it has
succeeded once (recorded as `meta.bulkIndexedAt` in the project's index), so
a session against an already-indexed project never walks it again. A walk
that was interrupted part way counts as unfinished and is a tool error, with
the next tool call retrying it.

From then on the file watcher keeps the index live, reindexing each file as
it changes. Edits made while **no** daemon is running are the one gap: there
is no rescan on start, so such a file is only picked up the next time it
changes with a daemon up — or by deleting the project's state directory (see
below) to force a fresh full walk.

### A linked `git worktree`: seeded from the main checkout

A linked worktree (`git worktree add`) gets an index of its own. When it has
none yet and the main working tree has a complete index built by the same
g-mesh and plugin builds, the daemon copies that index (SQLite online backup,
about a second for 110 MB) instead of walking. Its first start then
reconciles the copy with the worktree: every walked file is hashed, the ones
that differ are reparsed, and files the main checkout indexed that the
worktree does not walk are dropped. Tool calls wait for that (seconds,
proportional to the files hashed and reparsed), not for a cold walk; the
semantic refresh of the reparsed files runs right after, in the background
(a start that dies before it finishes leaves it owed to the next start).
The log says `index seeded from <main checkout>`; `G_MESH_SEED=0` turns
seeding off (a cold walk, as before).

The gain depends on how far the worktree is from the main checkout. Measured
on g-mesh ([results](docs/results/GM-564-seeded-worktree-first-answer.md)): a
worktree of the main checkout's commit answers its first call in about 1 s
and is ready in about 2 s, against 15 s and 165 s cold; a worktree about a
thousand files away answers its first call in about 25 s, later than a cold
walk's first structural answer, because calls wait for the whole reconcile,
but is still ready several times sooner.

One difference from a cold index remains until the worktree has its own
dependencies: edges the main checkout's language servers resolved into
gitignored inputs (`node_modules`, a virtualenv, build output) are copied
too, so before `npm ci` or a build the seeded worktree answers as if those
were installed, where a cold index would leave them unresolved. A lockfile or
manifest a plugin watches (`[plugin.workspace] watch_files`) is compared with
the main checkout's file at the same path: each language whose watch files
differ is reindexed at that start, as an edit of the file would, while the
copied graph keeps answering until the reindex swaps in. A later start (no
longer seeded) does not compare them; their next edit with the daemon up
reindexes the language.

## Idle behaviour

The daemon is two processes with very different costs, and each has its own
idle timeout:

- The **JS/TS plugin** (the expensive one — tree-sitter parsing in the
  plugin's Rust binary; its semantic tier's language server, vtsls, is a Node
  program that runs as a child, spawned on demand and killed with the plugin)
  exits after an hour with no reparse work.
  While it is asleep the core keeps watching the project and remembers which
  files changed; the next query wakes it and replays exactly that list, not
  the whole project. `g-mesh status` reports it as `asleep`, which needs no
  action.
- The **daemon core** (socket, index handle, watcher) is cheap and stays up
  across that, because re-registering fs watchers is the expensive part of a
  start. It exits on its own only after 24 hours with no MCP requests and
  nobody connected, releasing its socket and pid files; the next query
  bootstraps a fresh daemon exactly as a first-ever query does. The index on
  disk is untouched either way, so nothing is reindexed because of it.

Both are configurable via `[plugin] idleTimeoutMinutes` (per-project
`config.toml`) and `[daemon] coreIdleTimeoutHours` (global `~/.g-mesh/config.toml`)
— see `g-mesh config` / `g-mesh config --global`. The values above are the
defaults when a project or machine has never run either.

### Tuning the embedding pass

`G_MESH_EMBED_*` variables, read once per daemon, tune the ONNX Runtime
session that embeds symbols. Empty or absent means the default; an invalid
value logs one line and keeps the default. **The defaults are unchanged**:
no setting beat them on every measure
([`docs/results/gm-453-onnx-tuning.md`](docs/results/gm-453-onnx-tuning.md)).

| Variable | Values | Default |
|---|---|---|
| `G_MESH_EMBED_INTRA_THREADS` | `N` (>= 1), `physical`, `logical`, `0` | `0`: ONNX Runtime's own choice |
| `G_MESH_EMBED_INTER_THREADS` | `N` (>= 1) | unset (ONNX Runtime's own) |
| `G_MESH_EMBED_OPT_LEVEL` | `disable`, `basic`, `extended`, `all` | `all` |
| `G_MESH_EMBED_SPIN` | `0`, `1`: intra-op workers spin while idle | unset (ONNX Runtime's own) |
| `G_MESH_EMBED_BATCH` | `N` (>= 1): most texts per call | `1` |
| `G_MESH_EMBED_TOKEN_BUDGET` | `N` (>= 1): most padded tokens per batched call | `8192` |
| `G_MESH_EMBED_BUCKET` | `0`, `1`: sort texts by length before batching | `0` |

*Opt-in recipe:* `G_MESH_EMBED_INTRA_THREADS=2` when indexing beside active
use. Query p50 stayed near idle (18.7 ms against 33 ms with the default) at
1.05x the pass time. The cost: an unattended fp32 pass was 1.93x slower. The
latency was measured with an fp32 query probe without the cross-encoder
rerank, so the int8 plus rerank path is unmeasured.

*Batching* (`BATCH`, `TOKEN_BUDGET`, `BUCKET`) changes the int8 vectors (L2
distance up to 0.64 against batch 1). Do not set it on an existing index: old
and new vectors would mix.

## Tools exposed

`find_definition`, `find_references`, `find_callers`, `find_callees`,
`find_implementations`, `get_file_outline`, `get_dependencies` — all
structural, all available with no extra setup.

`get_file_outline` pages are compact (no signatures) and at most about 8k
bytes each, however high `limit` is: follow `nextCursor` for the rest, and
pass `detail: "full"` for signatures, qualified names and columns.

Plus `search_code`: free-text semantic search over doc comments and
signatures, ranked by relevance. It is the one tool with a prerequisite —
the embedding model above — and the one whose top hit is a ranked guess
rather than a resolved graph answer.

**The rerank.** The embedding model's top 30 rows are reordered by a
cross-encoder (by default `qat`, `ms-marco-MiniLM-L6-v2` trained further on
code search pairs; `l6` is the original, see the model section above), which
reads the query and each row's embedded text together: each row is ordered by
the cross-encoder's logit plus the variant's blend weight × its cosine (5 for
`qat` over the default embedding's cosines), ties keep the embedding order, and rows after the 30th keep
the embedding order. On the held-out natural-language eval queries this raised
recall@10 by 3.7 points and MRR by 0.047 over the embedding order alone
([`docs/results/gm-443-recall-rerank.md`](docs/results/gm-443-recall-rerank.md),
"GM-464 S1"). What does not change: the `score` each row carries is still the
embedding cosine (so within the top 30 it need not fall monotonically), and
`noMatch` / `lowSimilarity` are judged on the embedding order's own page, so
the rerank never changes a verdict. Only a first page is reranked, and only
once the embedding pass has finished; a page during the pass, and every
continuation, is ranked as before; so is a first page whose top row's name
is the query (`isMobileOrTablet` finding `isMobileOrTablet`). With `limit` under 30 the cursor carries
the rest of the reranked top 30, so paging neither repeats nor skips a row.
Design and trade-offs: [ADR 0016](docs/adr/0016-cross-encoder-rerank.md),
[ADR 0043](docs/adr/0043-int8-rerank-one-pair-per-run.md),
[ADR 0044](docs/adr/0044-qat-reranker-variant.md) (the variants).

*Cost:* the cross-encoder (23 MB on disk) loads on the first search
that reranks and scores 30 pairs per first page on up to 4 CPU threads.
Measured end to end through the daemon on g-mesh's own index, on a 4-core
laptop ([`docs/results/gm-464-rerank-latency.md`](docs/results/gm-464-rerank-latency.md)):

| `search_code` call | p50 | p95 | first call (fresh daemon) |
|---|---|---|---|
| rerank off | 65 ms | 85 ms | 0.7 s |
| rerank on, 4 threads (default) | 510 ms | 805 ms | 1.5 s (includes the model load) |
| rerank on, 1 thread | 1.1 s | 1.7 s | 2.8 s |

Only a complete first page pays it; continuations and pages during the
embedding pass cost what they did before.

*Turning it off:* `[rerank] enabled = false` in the global
`~/.g-mesh/config.toml`, or `G_MESH_RERANK=off` in the daemon's environment;
either takes effect when the daemon restarts, and `search_code` then answers
exactly as it did before the rerank existed. Not fetching the model (`model
fetch --no-rerank`) keeps the embedding order too, but `search_code` (once per
daemon) and `g-mesh status` then report the model as missing; to opt out
silently, use `[rerank] enabled = false`.

What gets embedded is each symbol's doc comment trimmed to its prose — the
summary, headings and short paragraphs; code examples, parameter and return
lists and link-only lines dropped — then its signature
([ADR 0012](docs/adr/0012-embedded-text-structured.md)). An index whose
vectors embedded the whole doc comment is re-embedded once, in the
background, on upgrade; until that finishes `search_code` ranks a mix of old
and new vectors.

## Known limits

**Computed `import()`/`require()` specifiers.** `import(\`./plugins/${name}/index.js\`)`
resolves when every interpolated part is a same-file constant (a `const`
bound to a string literal, a named string enum member, a literal ternary, or
`path.join`/`path.resolve(__dirname, ...)`) — that is arithmetic over one
file's own syntax, no different in kind from resolving a plain relative
`import "./x"`. `import(getSpecifier(id))` and anything else whose value only
exists at runtime (an argument, `process.env`, an arbitrary function call)
does not resolve and never will — no edge is recorded for it, not a wrong or
partial one. This is a permanent limit, not a gap scheduled to close: a
static analysis pass cannot evaluate an expression that only has a value once
the program is actually running. Full scope and reasoning in
`docs/architecture/g-mesh-v1.md` ("Computed import specifiers").

**TypeScript overloads on the native server.** At a call to an overloaded
function imported from another file, TypeScript 7's native server does not
say which overload the call binds; g-mesh asks it one extra question
(`signatureHelp`) and binds the overload it names, generic ones included.
Where that answer could be ambiguous - the overloads are not written one
after another (an interface merged across statements), the signature count
does not match, or no `(` follows the callee (a tagged template, JSX) - the
call keeps its edge to the function without naming an overload, never a
wrong one. On an erroneous call (no overload matches) both TypeScript
servers report the checker's best candidate.

## State & cleanup

Per-project state lives under `~/.g-mesh/projects/<hash-of-project-root>/`:
SQLite DB, daemon socket, pid files, lock files. Delete a project's directory
there to force a clean reindex.

`G_MESH_HOME` moves that root: set it and `projects/` and the global
`config.toml` are read and written under it instead of `~/.g-mesh`. It is what
this repository's own test suite uses to stop writing into the developer's
state (see "Run tests"), and it makes a sandboxed or throwaway g-mesh possible
without touching your real one. It does *not* move the embedding model —
that is a per-machine cache with its own `G_MESH_MODEL_DIR`, and moving it
would mean re-downloading 154 MiB — nor `~/.g-mesh/bin`, which belongs to the
installer, not to the binary.

Embedding vectors are also cached machine-wide, in
`~/.g-mesh/embedding-cache/cache.sqlite` (it does follow `G_MESH_HOME`), keyed
by the exact text embedded and a fingerprint of the model's files, so a
reindex — of any project on the machine — embeds only text the cache has not
seen. The global `config.toml` sets it with `[embeddingCache] enabled` and
`maxSizeMb` (default 512; the least recently used vectors go first once it is
exceeded), and `G_MESH_EMBEDDING_CACHE=off` bypasses it for one run. A cache
file that turns out unreadable is moved aside to `cache.sqlite.corrupt-<time>`
and replaced; it never fails indexing. Design and trade-offs:
[`docs/adr/0007-embedding-cache.md`](docs/adr/0007-embedding-cache.md).

One constraint comes with it: the daemon's socket lives under that root, and a
Unix domain socket address holds at most 104 bytes of path on macOS (108 on
Linux) — so a `G_MESH_HOME` nested deeply enough pushes
`<root>/projects/<hash>/daemon.sock` past the limit and no daemon can listen
there at all. g-mesh refuses such a root up front, naming the path and both
numbers, rather than starting a daemon that dies on `bind` and leaving you
with a connection timeout ten seconds later. The default `~/.g-mesh` is
nowhere near it; only a deliberately relocated root can reach it.

Upgrading g-mesh does not need that, though: an index records which build of
the indexing pipeline filled it — core's own generation *and* one digest over
every discovered plugin's compiled output, `(language, fingerprint)` for each
(`daemon::registry::indexer_version`) — and an index that no longer matches is wiped
and re-walked on the next daemon start. A daemon already running when the
upgrade lands is retired first, whether it is the core binary or only the
plugin that was rebuilt, so the next MCP call is answered by what is on disk
now. `g-mesh status` says which build the running daemon came from.

Run `g-mesh status` in a project to see whether its daemon and plugins are up,
what the last walk did for each language (with the installed plugin's
version), and which files failed to parse. It does not walk the project's
files; `g-mesh status --full` also does, to report how much of the project the
index covers and which files await reindex. `--json` prints either view as one
JSON object (`formatVersion`, camelCase keys).
`g-mesh stop` shuts the daemon core and its plugin down; running it when
nothing is up is a no-op, not an error.

`g-mesh clean` deletes a cached index: the current project's by default, a
named one with `g-mesh clean <project-id>`, everything unused for 90+ days
with `g-mesh clean expired`, everything whose project directory has been
deleted with `g-mesh clean orphaned --force`, or the lot with `g-mesh clean
all --force` (without `--force` the last two only report what they would
delete). Stop a project's daemon before cleaning it.

`orphaned` compares each index against the project root recorded in its state
directory. Two kinds of state it deliberately leaves alone, and says so rather
than deleting quietly:

- a root that is missing *along with the directory that held it* — an ejected
  external disk looks exactly like a deleted project, and only the parent tells
  them apart. Delete those by id once you know which it was.
- an index built before g-mesh recorded roots (anything from before 2.8.0),
  which has nothing to be checked against. A project still in use records its
  root the next time its daemon starts, so this group shrinks to the genuinely
  dead as you work; `clean expired` or `clean all --force` are the blunt
  instruments for what is left.

### Exporting the dependency graph: `g-mesh deps`

`g-mesh deps --json` prints every file-level import edge g-mesh has indexed
for the project in the current directory (or `--project <DIR>`) as one JSON
document on stdout: which languages it covers, per-language counts, and one
`{from, to, kind, language, module}` row per imported file or Go package
directory. A project with no index yet is indexed first, through its daemon,
within `--timeout` seconds (default 600, `0` for no limit); progress goes to
stderr. Exit codes: 0 printed, 2 usage error, 3 not a project (a folder of
projects), 4 index unavailable, 5 timed out (the daemon keeps indexing, so run
it again). Format, versioning and exit codes:
[`docs/cli/deps-json.md`](docs/cli/deps-json.md).

## Writing a language plugin

A plugin is a directory named after its language, holding a `plugin.toml`
(`language`, `protocol_version`, `[plugin.spawn]`, `[plugin.languages]
extensions`, and the optional `[plugin.capabilities]` / `[plugin.workspace]`
tables) and whatever executable it names. The daemon runs it two ways: once
as `<command> <args> --bulk-index <project-root>`, whose stdout is one NDJSON
node/edge per line, and as a long-lived `<command> <args> <project-root>`
speaking framed JSON-RPC on stdin/stdout — a handshake, then a diff in answer
to each `fileChanged`, and to each `semanticPass` when the manifest declares
`semantic_pass = true`. The wire types are the `g-mesh-wire` crate
(`wire/src/lib.rs`, re-exported by core as `protocol::types`); the design,
including what v2 adds, is `docs/architecture/multi-language-plugins.md`.
A `fileChanged` answer from a process that has no baseline for the file (it
never extracted it, or restarted since) carries `complete: true`, so core
deletes what the file no longer has; a file gone from disk core cleans up on
its own.

### In Rust: the plugin SDK

Everything in the paragraph above except the language itself is already
written, in `plugins/sdk` (`g-mesh-plugin-sdk`). A plugin built on it
implements one trait — "given one file's text, what nodes and edges are in
it" — and the crate owns the handshake, the control loop, `--bulk-index`
streaming, the `.gitignore`-aware walk, the per-file cache and incremental
diff, the id scheme, placeholder builders, and starting a semantic engine
lazily (including writing the marker below, so the lazy check is a `PASS`
rather than a `SKIP`). It does **not** depend on core: the only thing the two
share is the wire crate.

```rust
impl Extractor for MyExtractor {
    const LANGUAGE: &'static str = "mylang";
    type Project = ();
    fn load_project(&self, _root: &Path) -> anyhow::Result<()> { Ok(()) }
    fn extract(&self, _project: &(), path: &RelPath, source: &str) -> FileGraph { … }
}

fn main() -> ! {
    run(MyExtractor, PluginSpec::new("mylang", env!("CARGO_PKG_VERSION"), &[".ml"]), None)
}
```

`testing::PluginCheck` runs `g-mesh plugins check` below from the plugin
crate's own `#[test]`, so every check runs on every `cargo test`. The crate's
module docs carry the contracts an extractor has to keep; `plugins/sdk/toy/`
is a complete, deliberately tiny plugin built on it.

### Checking a plugin: `g-mesh plugins check`

```bash
g-mesh plugins check <plugin-dir> --fixture <project-dir> [--expect <expect.toml>]
```

Runs the plugin against a small project in its language the way the daemon
does — two bulk walks, then one control-plane session, then a third bulk
walk of the tree the session's declaration edit left — through core's real
index writes and linker, and prints one line per check: `PASS`, `FAIL` (with
the offending ids, NDJSON lines or session steps), or `SKIP` with a reason.
The exit status is non-zero if any check failed. The fixture is copied to a
scratch directory first (the session edits files) and never modified, and
the plugin runs with `G_MESH_HOME` pointed into that scratch directory, so
your own `~/.g-mesh` is never touched. (`g-mesh plugin check`, as the design
doc spells it, is accepted too.)

The session, in order: `fileChanged` on the file with the most nodes,
unmodified; again after a whitespace-only edit (one space inserted before
that file's last newline — an edit after which no range can legitimately
move); again after emptying the file; again after restoring it; again after
a declaration edit (a line break inserted before the last line of the file's
first declaration, so it grows or moves and everything after it moves); a
whole-project `semanticPass` if declared; and a final `fileChanged` through
the manifest's own `semantic_pass` gate. A fixture needs at least one file
with a newline in it; a few files with a cross-file import, a re-export and
a call exercise every check. The bundled TS plugin's own fixture (and its
`--expect` file, next section) is `plugins/typescript/conformance/`; a hand-
built fixture exercising individual defects lives under
`core/tests/fixtures/plugin_check/`.

| Check | What a plugin must do |
|---|---|
| `session` | spawn, handshake with the manifest's protocol version and language, exit 0 from every bulk walk, answer every request within its timeout, and send diffs core can commit |
| `shape` | emit lines and diffs that parse as protocol v2 after core's normalization; a placeholder `nativeKind` carries a `target` |
| `stream-order` | in the bulk stream and `fileChanged` diffs, emit an edge only after both its endpoints, and only between nodes of its own file |
| `same-file-rule` | mark a same-file edge onto a declaration `resolved: true`, and an edge onto a placeholder `resolved: false` |
| `id-stability.bulk-repeat` | emit identical node and edge ids on two walks of the same tree |
| `id-stability.whitespace-edit` | answer the whitespace-only edit with an empty diff |
| `id-stability.deletes-known` | only name ids it emitted earlier in `deleteNodeIds` |
| `id-stability.incremental-matches-bulk` | derive the same node ids on the `fileChanged` path as on the bulk path |
| `id-stability.declaration-edit-applies` | answer the declaration edit with a diff that leaves every node it delivered where a fresh bulk walk of the edited file puts it |
| `ownership.defines-exports-from-file` | start every `DEFINES`/`EXPORTS` edge at the file's `File` node |
| `ownership.language` | give every node the manifest's `language` |
| `ownership.no-container` | never emit `nativeKind: "container"` — core owns containers |
| `ownership.diff-stays-in-file` | upsert and delete only the changed file's nodes in its `fileChanged` diff |
| `capabilities.semantic-pass-undeclared` | (`semantic_pass = false`) never be sent `semanticPass`, and never start a semantic engine |
| `capabilities.semantic-engine-lazy` | (`semantic_pass = true`) not start its semantic engine before the first `semanticPass` |
| `capabilities.files-created-resolves` | (`files_created = true`) after a `filesCreated` notification for a new importer and its new target, routed importer first, link the importer's `IMPORTS` edge to the target (or to a container holding it); needs a `[files_created]` table in `--expect`, otherwise `SKIP` |
| `capabilities.resolution-delta-version-bump` | (`resolution_delta = true`) end bulk run 1 with a `resolutionFacts` line, and answer `unchanged` to `resolutionChanged` for a fixture watch file whose only change is its top-level `version` (the shallowest watch file that parses as a JSON object, e.g. `package.json`); `SKIP` when the fixture has none |

`semanticPass` diffs may cross files — a semantic answer legitimately points
an edge at another file's node — so the stream-order, same-file and
diff-stays-in-file checks apply to the structural stream only.

**The semantic-engine marker.** The kit sets `G_MESH_PLUGIN_CHECK_MARKER_DIR`
for every process it spawns. A plugin appends a line to a file named
`semantic-engine-started` in that directory at the moment it starts its
semantic engine (launches its language server, loads its type checker), and
does nothing with the variable otherwise. The lazy-engine check fails if that
file already exists when the first `semanticPass` is sent. A plugin that never
writes it is reported `SKIP ... not instrumented`, not passed — no marker is
no evidence. The bundled TS plugin writes it when it spawns tsserver.

**Timeouts** are the daemon's own: 30s per `fileChanged`, 120s per per-file
`semanticPass`, and for the whole-project `semanticPass` and each bulk walk
the larger of 20 minutes and 10s per claimed file. `G_MESH_FILE_CHANGED_TIMEOUT_MS`,
`G_MESH_SEMANTIC_PASS_FILE_TIMEOUT_MS` and `G_MESH_SEMANTIC_PASS_PROJECT_TIMEOUT_MS`
override them; a plugin that hangs fails `session` rather than hanging the
command.

**Protocol v1** fields (`exported` instead of `visibility`, `source` without
`engine`, a placeholder target packed into `qualifiedName`) still pass `shape`
with a `WARN` line, because core still accepts them — until the protocol v2
migration (GM-275) makes them a failure.

### Post-linking assertions: `--expect <expect.toml>`

```toml
[[callers]]
symbol = "Server.Close"
file = "server.go"            # optional: disambiguates an ambiguous symbol
expect = ["cmd/main.go:run", "server_test.go:TestClose"]
files = ["cmd/main.go:1", "server_test.go:1"]   # the response's own tally,
                                                # omit it to assert none
excluded_references = { count = 1, files = ["doc.go:1"] }  # the non-CALLS
                                                # usages this walk left behind

[[references]]
symbol = "Greetable"
expect = ["shapes.go:Greeter"]

[[implementations]]
symbol = "Greetable"
expect = ["shapes.go:Greeter"]

[[imports]]
file = "cmd/main.go"
expect = ["container:github.com/x/app/server"]

[[importers]]                   # the incoming direction
file = "server/server.go"
via_module = "github.com/x/app/server"   # omit it to assert no substitution
expect = ["cmd/main.go"]

[[definition]]
symbol = "format"
expect = ["overload.go:format"]

[files_created]                 # one plain table, not an expectation: the
target = "pkg/gm_check_target.py"      # inputs of capabilities.files-created-resolves
target_text = "def created() -> int:\n    return 1\n"
importer = "pkg/gm_check_importer.py"
importer_text = "from pkg.gm_check_target import created\n\nn = created()\n"
```

Once the fixture is fully linked (bulk, every session step, and the
whole-project `semanticPass` — so a namespace-import or receiver-call
resolution that only the semantic tier produces is already in the index),
each entry is answered by literally calling the same handler function the
matching MCP tool uses (`find_callers`/`find_references`/
`find_implementations`/`get_dependencies`/`find_definition`) — never a
reimplemented query — and compared as a *set* against `expect`. A row
becomes `"filePath:qualifiedName"` (a usage with no qualifiedName — outside
any tracked symbol — becomes `"filePath:"`); an `[[imports]]` row with no
file of its own (a container, or an import nothing in the project resolves)
becomes `"container:<key>"`. `[[importers]]` is the same walk `[[imports]]`
runs, in the other direction, and carries the one field only that direction
has: `via_module` asserts which module the walk actually ran from
(`resolvedFrom.qualifiedName` — outside TypeScript an import names a module,
not a file, so a file anchor is substituted), and *omitting* it asserts that
no substitution happened rather than that nothing was checked. A row the
linker could not confirm carries a leading `unresolved:` marker, so an entry
that does not spell one asserts that every row it names sits on a confirmed
edge; a page that reports `allUnresolved: true` fails outright, the same way a
truncated one does. `files` and `excluded_references` assert the response's
two per-page summaries as sets of `"path:count"`, and *omitting* either
asserts that the response carries none — which is what makes a plugin that
starts emitting one usage twice, or stops emitting a `REFERENCES` edge it used
to, fail an entry whose row set has not moved at all. For the
categories whose tool answers one row per answer — `[[implementations]]`,
`[[imports]]`, `[[importers]]` — a repeated row fails the entry even when the
set matches; `[[callers]]`/`[[references]]` are exempt, since two rows there
are two usages. `symbol` is resolved the tool's own way; an
ambiguous name fails the expectation with the real candidate list rather
than guessing, unless `file` narrows it to exactly one. A page that reports
`hasMore`/`truncated` even at the maximum page size fails rather than being
silently compared as complete. An expectation this fixture's author simply
got wrong fails with both sides of the diff, named — `expected: {...}`,
`actual: {...}`, then which entries are missing and which are extra. An
unknown key in the file (a typo) is a hard parse error, not a silently
ignored one. See `core/src/cli/plugin_check/expectations.rs`'s own module
doc for the full contract, including exactly when each edit the session
makes is safe to have already happened.

`[files_created]` (GM-516) is read only for a plugin whose manifest declares
`files_created = true`; any other plugin gets `SKIP` and is never sent the
notification. All four keys are required, both paths are workspace-relative,
must not exist in the fixture and must carry an extension the manifest claims.
The kit writes the two files in a short separate session, sends
`filesCreated` for both, then `fileChanged` for the importer before the
target, and passes when the importer has an `IMPORTS` edge onto the target
file or onto a container whose members include it. Without the table the
check is `SKIP` ("not configured"), not `FAIL`.

CI runs `g-mesh plugins check` with `--expect` for every `plugins/*/`
directory that has a `conformance/{project,expect.toml}` pair — see
`.github/workflows/ci.yml`'s `test` job.

## Run tests

```bash
scripts/test-deps.sh             # once per clone/worktree: the test dependencies CI installs
cargo test                       # every crate: core, wire, plugins/sdk and the typescript, rust and python plugins (core: see below)
cargo test -p g-mesh --lib --bins                                   # core's unit tests
cargo test -p g-mesh --test it --test scripts -- --test-threads=2   # core's integration tests
scripts/check.sh                 # the formatting and lint gates, as CI runs them
```

Core's integration tests are two binaries, `it` and `scripts`, and most of
their tests start a real daemon and a Node plugin. Run them two at a time
(`--test-threads=2`, the width of nextest's `daemon-spawning` group in
`.config/nextest.toml`): at libtest's default width they can fail from
contention, not from a bug. ci.yml's Linux row runs core this way (`cargo test -p g-mesh`, full runs).

`scripts/test-deps.sh` installs what the suite drives for real and cargo
cannot fetch: rust-analyzer (`plugins/rust`'s semantic tier) and pyright
(`plugins/python`'s: an `npm ci` into its gitignored `node_modules`, at the
exact version its committed `package.json` and `package-lock.json` pin, the
same step CI's "Install pyright" runs). Without
it the suite does not skip: `plugins/python`'s tests fail naming the missing
pyright and the command above. `scripts/test-deps.sh pyright` (or
`rust-analyzer`) installs just one.

`scripts/check.sh` is the one place those two gates are spelled out:
`.github/workflows/ci.yml` calls it rather than repeating the commands, so a
green run here is the same check the pipeline makes. Run it before pushing.
It exists because the two had drifted — six tasks in one batch ran
`cargo clippy -p g-mesh --lib`, which does not compile test targets, and four
lints in a `#[cfg(test)]` module reached CI unseen (GM-368).

The integration tests spawn real shims, real daemons and a real plugin against
temp-directory fixtures, so they care about the environment they run in:

- **`CLAUDE_PROJECT_DIR` must not leak into the suite.** Every shim spawn in
  `core/tests` clears it (a test enforces that for the whole directory), so
  the suite is safe to launch from a CI runner, a release script, or an MCP
  server that shells out — all of which inherit it from a Claude Code session
  and would otherwise point every fixture's shim at the session's own
  project. Before that fix the symptom was a hang, not an error: the fixture's
  daemon was never started, so its walk never completed and the run failed in
  whichever file happened to reach a shim first with "the cold-start bulk walk
  for /var/folders/…/.tmpXXXX did not finish within 90s".
- Nothing else about the launching process matters: piped stdio, a
  long-running parent, and a one-shot script all behave identically (measured,
  task 192).
- **State is redirected away from your `~/.g-mesh`.** `.cargo/config.toml` at
  the repo root sets `G_MESH_HOME` to `/tmp/g-mesh-test-home` for everything
  cargo launches, so the fixtures' project directories land there and a run is
  safe next to a real daemon serving a real project. (Not `target/`: a daemon
  socket inside a checkout overruns the 104-byte AF_UNIX path limit. `rm -rf
  /tmp/g-mesh-test-home` to clear it; `cargo clean` cannot.)
  Without it the suite left ~350 directories a day in the real home and could
  fail against state something else on the machine was mutating;
  `core/tests/it/state_isolation.rs` fails loudly if the override stops reaching
  either the test binary or the `g-mesh` processes it spawns. Note that cargo
  applies `[env]` to `cargo run` too — `G_MESH_HOME="$HOME/.g-mesh" cargo run`
  if you want a run against your own state.
- `G_MESH_TEST_INDEXED_TIMEOUT_SECS` raises the per-project indexing budget
  (default 90s) on a machine slow enough to need it. If it does not help, the
  walk is not slow — something is wrong.
- `G_MESH_DAEMON_LOG=<file>` makes a shim-bootstrapped daemon append its
  stderr (and its plugins') to that file instead of the project's own
  `daemon.log` in its state directory (`g-mesh status` prints the state
  directory). That default file is moved to `daemon.log.1` when a daemon is
  spawned and it is over 8 MiB; the override is never rotated.

### What CI runs, and what is still only local

`.github/workflows/ci.yml` runs on every push to `main`/`release-*` and every
pull request, and `release.yml` calls the same workflow as a gate — so nothing
can be published from a commit whose tests have not passed:

- **`cargo test` on all four supported targets**, the same rows `release.yml`
  builds (`x86_64-apple-darwin`, `aarch64-apple-darwin`,
  `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`). Before this existed
  the Windows port was verified by compilation alone: no unit test and no
  integration binary had ever been executed there.
- **`cargo fmt --check`** and **`cargo clippy`**, the latter denying warnings.
- **shellcheck** over every `*.sh`, at the lowest severity, with the version
  pinned so a new ShellCheck release cannot turn the gate red on unchanged
  code.

Formatting is enforced against `rustfmt.toml`, whose values were recovered by
measurement rather than picked — that file shows the working. The one-time
reformat that made the check passable is listed in `.git-blame-ignore-revs`, so
`git blame` skips straight past it.

Still only local, deliberately:

- **The embedding-weights tests**, which stay `#[ignore]`d. 154 MiB per runner
  on four runners is not a cost worth paying to check that a download works.
- **The benchmarks** (`g-mesh-bench`), which cost model spend per run.

## License

Licensed under either of

- MIT license ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option — the Rust ecosystem's usual dual license. Take MIT if you want
the shorter terms, Apache-2.0 if you want its explicit patent grant. Unless you
state otherwise, any contribution you intentionally submit for inclusion in
this work shall be dual licensed as above, with no additional terms.

Everything g-mesh depends on is permissively licensed (MIT, Apache-2.0,
CC0/Artistic-2.0, and public-domain SQLite via `rusqlite`'s bundled build);
nothing here is copyleft.

**The embedding model is not part of this repository.** `search_code` needs a
model directory that you fetch yourself (see "Embedding model" above —
`model.onnx` alone is ~154 MiB, which is why it is not vendored). The default
model, `jina-embeddings-v2-base-code`, is Apache-2.0, so redistributing it
inside a machine image or container is permitted under its own terms; if you
point g-mesh at a different model, check that model's license yourself. The
rerank models, `cross-encoder/ms-marco-MiniLM-L6-v2` and the default `qat`
(`madmurdok/g-mesh-reranker-l6-qat`, trained further from it), are Apache-2.0
too; the base was
trained on the MS MARCO dataset, whose terms are for non-commercial research
purposes. Those terms are on the training data, not a licence on the weights,
but a cautious redistributor may want to read them.
