# 0046. Language servers are provisioned by g-mesh on a person's command

## Status
Accepted (GM-769, 2026-12-18). Design note:
[`GM-769-language-server-provisioning.md`](../design/GM-769-language-server-provisioning.md).
Amends [`plugin-distribution.md`](../architecture/plugin-distribution.md) and
[ADR 0032](0032-semantic-tiers-execute-no-project-code.md) (D4, D7). ADR 0033
is unchanged. Amended 2026-12-20 (GM-773, owner: "Always download our own
Node (Recommended)"): the managed Node is installed with every npm server,
not only when no Node is on `PATH`. Amended 2026-12-25 (GM-518, owner: "Да,
скачивать"): `g-mesh servers install typescript` also downloads the native
TypeScript server (D5).

## Context
plugin-distribution.md (C + S2) made every semantic tier resolve an external
server from `PATH` and left installation to the user. GM-754: pyright was
missing for three weeks; the owner asked that g-mesh install what it needs.

## Decision
- D1. g-mesh keeps a managed server directory, `~/.g-mesh/servers/`
  (`G_MESH_SERVERS_DIR` overrides), holding pyright, vtsls, the pinned
  Node runtime they run under, and rust-analyzer when `rustup` is absent.
  Node is installed with pyright or vtsls even when a Node is on the
  installing shell's `PATH`, and the plugins run the managed Node first: the
  daemon's `PATH` (set by an MCP client or an IDE) may lack the shell's
  Node. Only where nodejs.org publishes no build (musl) does a Node >= 18
  on `PATH` stand in. Each artifact's version and digest are compiled into the
  g-mesh binary and equal the test suite's pins (`plugins/*/package-lock.json`).
- D2. Only the person-run CLI fills it: `g-mesh servers install`, and the
  installer and `g-mesh plugins install`, which call it. The daemon, the
  shim and every plugin never fetch (ADR 0033 and `model.rs`'s invariant
  unchanged). No server is bundled in a release archive.
- D3. Resolution order per plugin: a path the manifest names (as today,
  used as written); else the managed directory; else (Rust) `rustup
  which` for the daemon's `RUSTUP_TOOLCHAIN` or rustup's default toolchain,
  never a directory override; else `PATH`. Never the project's own `node_modules` or `npx`
  (ADR 0032 D4/D7 unchanged in that respect: the managed directory is not
  under any project root).
- D4. A missing server is reported at install time, in `g-mesh status`,
  and in the MCP instructions at cold start, each with the command that
  fixes it.
- D5. The TypeScript install adds the native server beside vtsls:
  `@typescript/typescript-<os>-<cpu>` of the pinned `typescript` release
  (7 targets, one package per host, 29-32 MB unpacked, about 12 MB
  downloaded) into `tsgo/<version>/`. It is a self-contained binary, so it
  needs no Node. Its URL and sha512 integrity come from
  `plugins/typescript/package-lock.json` through `scripts/server-pins.sh`,
  like every other npm pin, and the same staging, `--from` and prune rules
  apply. A host with no package prints "not available for this platform"
  and the install still succeeds. The plugin resolves it first, in the
  order of ADR 0049: the managed native server, TypeScript 7's `tsc` on
  `PATH`, `tsgo` on `PATH`, the managed vtsls, `vtsls` on `PATH`.

## Consequences
g-mesh bumps three upstream pins per release by script; a managed Node
receives no security updates between pin bumps; the daemon's `PATH` stops
deciding whether a semantic tier runs.
