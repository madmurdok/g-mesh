# 0049. TypeScript's semantic tier runs the native server first, told apart from vtsls by its probe, and binds overloads through `signatureHelp`

## Status
Accepted (GM-518). Design note, with every trace:
[`GM-518-tsgo.md`](../design/GM-518-tsgo.md). Refines the server choice of
[`gm-325-typescript-lsp-semantics.md`](../architecture/gm-325-typescript-lsp-semantics.md)
(vtsls only); keeps [ADR 0032](0032-semantic-tiers-execute-no-project-code.md)
and [ADR 0033](0033-semantic-tiers-reach-no-network-and-write-nothing.md);
extends overload binding of
[ADR 0024](0024-semantic-tier-refines-by-binding-a-declaration.md). The
managed download of the native server is
[ADR 0046](0046-language-servers-provisioned-on-command.md)'s.

## Context
TypeScript 7 ships a native language server: `tsc --lsp --stdio` in
`typescript@7` (and `tsgo --lsp` in the frozen
`@typescript/native-preview`). On a 315-file monorepo its first correct
answer took 0.26-0.54 s against vtsls's 5.3-9.9 s. Two gaps stood in the
way (GM-325):

- at a call through an import binding, its `definition` names the whole
  overload set, and its hover of a generic overload is the instantiated
  signature, which no declaration's hover equals, so neither the
  containment path nor the hover path binds a generic imported overload;
- it rejects `"params": null` on `shutdown` and `exit`, which the bridge
  sent, and it runs automatic type acquisition (`npm` plus a cache write) in
  a project with no tsconfig unless section `typescript` switches it off.

`textDocument/signatureHelp` asked just inside the call's `(` carries the
checker's own resolution as `activeSignature`, indexing the overload
signatures in declaration order: 7/7 traced imported calls agreed with
vtsls, generic ones included. The one way it can disagree is an interface
merged across statements, whose signatures come back in another order.

## Decision
- **Native first, vtsls as the fallback.** For the default `command`, the
  order is: the managed native server, `tsc` on `PATH`, `tsgo` on `PATH`,
  the managed vtsls, `vtsls` on `PATH`. A `command` that is a path or
  another name is the only candidate.
- **A `PATH` search skips the indexed project.** `tsc` is the bin of
  nearly every project's own `typescript`, and a daemon started from an
  `npm run` script, direnv or an IDE terminal can have the project's
  `node_modules/.bin` on `PATH`. A `PATH` entry that is relative, or that
  (or whose file) resolves under the indexed root, is skipped, and the
  command found is run by its absolute path (ADR 0032).
- **The probe decides which server a candidate is.** `--version` printing
  `Version <major>.…` with a major of 7 or more is the native server; an
  older `Version` is a compiler without a language server and is refused,
  so the search goes on; a bare version is vtsls. A `tsc`/`tsgo` candidate
  must probe as native. The check lives in the TypeScript plugin's own loop
  over the SDK's `probe`, not in the SDK's `resolve`, which stays
  language-neutral.
- **The native server is configured in code, not in the manifest.** It runs
  `--lsp --stdio`, its edges carry `engine = "tsgo"`, it gets no extra
  warm-up, and automatic type acquisition is switched off in section
  `typescript` both in `plugin.toml` and again in code, so a manifest edit
  cannot turn it on.
- **A new overload disambiguation, `signature-help`.** When `definition`
  names several declarations of one node, the bridge asks `signatureHelp`
  at the call's `(` and binds the `activeSignature`-th bodiless declaration.
  It fails closed (no binding, the structural edge stands) unless all hold:
  the answer named every bodiless declaration; those are consecutive
  ordinals, each with a signature of its own, with nothing between them in
  the source but whitespace, comments, `;` and declaration modifiers (which
  excludes merged interfaces and namespaces); the signature count equals
  their count; `activeSignature` is in range; the call's `(` is found
  after the callee name (skipping whitespace, one `<…>` type-argument list
  and `?.`); and the call has no trailing comma, or the server holds the
  file with it blanked.
- **The server's copy of a file has its call sites' trailing commas
  blanked.** In signature-help mode TypeScript counts the `,` of `f(a, b,)`
  as one more argument, whatever position the request names, so a call
  formatted the prettier way reports a wrong overload (25 of 36 traced
  calls in excalidraw, design note `docs/design/GM-518-tsgo.md` §11). The
  extractor records where that comma is on each call site; under
  `signature-help` the bridge sends `didOpen`/`didChange` with each such `,`
  replaced by a space: same length, so no position moves, and the same
  meaning. A file is re-sent when its text or the set of commas to blank
  changed, and binding trusts only the commas recorded as blanked in the
  copy the server holds. A call whose comma the server may still see (an
  argument list with a syntax error or an empty argument, a recorded
  position that holds no `,`) is left unbound. Rejected: refusing every such call without blanking (most
  multi-line overloaded calls in prettier-formatted code would lose their
  declaration, which vtsls binds), and cross-checking the active signature's
  arity (the failure candidate often accepts the arguments written).
- **`params` is omitted when it is null**, on every request and
  notification, for every language. JSON-RPC allows it and every server
  traced accepts it.

## Consequences
- Generic imported overload calls get `toDeclaration` from the native
  server, as from vtsls, at one extra request per such call.
- A host with TypeScript 7 on `PATH` switches to the native server without
  configuration; a TypeScript 5 `tsc` on `PATH` is passed over, and its
  refusal shows in the failure message only if nothing else answers.
- Rejected: a hover rule that erases type parameters (it makes `f<T>(x: T)`
  equal `f(x: number)` and mis-binds instead of failing closed), and
  shipping a patched native server. The upstream fix that would make
  `definition` name the bound overload needs no bridge change when it lands.
