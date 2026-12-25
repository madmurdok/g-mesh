# GM-518: TypeScript semantic tier on the native TypeScript port (tsgo)

Design slice GM-518/S1. A readiness check against GM-325's rejection of the
native port (`docs/architecture/gm-325-typescript-lsp-semantics.md` §1.3,
§1.4, §1.7, owner Q1). Paths and 1-based line numbers are taken on
`feat/GM-518-tsgo-typescript-semantic-tier` at `68f8dc48` (release-4.42.0).
Traced 2026-12-25.

## 1. Verdict

**READY.** With one new bridge question (`signatureHelp`, §3.4.1), tsgo
binds every overload call traced, the generic imported ones included,
exactly as vtsls does. Without it, tsgo is READY only as a fallback that
leaves generic imported overloads unbound. The default order is owner Q1
(§10). The table and paragraphs below are the first round. §3.4 is the
follow-up that closes the generic gap: bridge-side by `signatureHelp`, and
upstream by a 5-line fix that a local build of TypeScript 7's sources
confirms.

| Blocker (GM-325) | State in the latest builds | Evidence |
|---|---|---|
| (a) `definition` at an overloaded call returns the whole overload set | **Still there**, but only for a call through an **import binding** (named, default, renamed re-export). A same-file call, a namespace-qualified call (`ov.format("n")`) and an overloaded **method** through a receiver, same file or another, already name the single bound overload. | §3.1 |
| (b) the call's hover is prefixed `(alias) `, so the hover path cannot bind | **Still there, and cleanly normalisable**: with `(alias) ` stripped from the call's hover, the existing `overload_disambiguation = "hover"` path binds every non-generic imported overload call traced (3/3 on the conformance `format`, on all three native builds, in plaintext and markdown). | §3.2 |

So neither blocker is gone upstream, but (b)'s normalisation also cancels
(a)'s effect: the bridge already falls back to hover when `definition` lists
several bindable declarations (`choose_overload`,
`plugins/sdk-lsp/src/bridge/landing.rs:241-280`). One gap remains, and it
fails closed. At a call to a **generic** imported overload, the call's hover
shows the instantiated signature (`wrap<number>(x: number[]): number`) and
the declaration's hover shows the generic one (`wrap<T>(x: T[]): T`). They
never match, so the call stays unbound: no edge is wrong, but
`to_declaration` is missing where vtsls sets it (§3.3).

Three prerequisites found on the way, none of them in GM-325:

1. **Automatic type acquisition (ATA) runs `npm` and writes to
   `~/Library/Caches/typescript/<ver>/`** in a project with no `tsconfig.json`
   (an inferred project). The plugin's current settings would not stop it:
   tsgo reads the sections `js/ts`, `typescript`, `javascript` and `editor`,
   and the manifest only answers `""` (§4.2).
2. **tsgo rejects `"params": null`** on `shutdown` / `exit` (`InvalidParams`)
   and keeps running. The bridge sends `Value::Null`
   (`plugins/sdk-lsp/src/client.rs:748,752`), so every tsgo client would sit
   out its 500 ms grace and then be killed (§4.3).
3. **`@typescript/native-preview` is frozen.** Its last publish is
   `7.0.0-dev.20260707.2` (2026-07-07), the same build GM-325 traced, and the
   `microsoft/typescript-go` repo is archived. The native server now ships
   as **`typescript@7`** itself: `tsc --lsp --stdio`, latest `7.1.2`, next
   `7.2.0-dev.20261217.1` (§2).

Latency is decisive in tsgo's favour. On a real 315-file monorepo the first
correct answer took **257-541 ms on tsgo** against **5.3-9.9 s on vtsls**,
both with the settings the plugin ships (§6).

## 2. Method and versions

The method is GM-325 §1.1's. GM-325's `trace.mjs` / `run.sh` lived in a
session scratchpad and no longer exist, so they were rewritten to the same
spec. A minimal Node LSP client sends the bridge's own `initialize`
parameters, copied from `plugins/sdk-lsp/src/client.rs:314-334`:
`positionEncodings [utf-8, utf-16]`, `workDoneProgress`, `configuration`,
`workspaceFolders`, and `definition` / `implementation` with `linkSupport`. It
answers `workspace/configuration` with null per item (or with given
settings, where stated) and answers every other server request with null.
The fixture is a scratch copy of `plugins/typescript/conformance/project`
(which now has `src/inherit/{base,derived}.ts`) plus two files:

- `src/extra/locals.ts`: receivers on locals (`new Greeter()`, `new Store()`,
  `gi: Greetable = g`), an imported `format(2)`, a namespace call
  `ov.format("n")`, and `sh2.area(5)` on a class imported from another file.
- `src/extra/localOverload.ts`: same-file overloads `pad` and a class
  `Shape` with an overloaded method `area`.

A second fixture (`fixture2`) adds a generic overload `wrap<T>` with a
different JSDoc per overload, an overloaded default export `dflt`, and a
renamed barrel re-export `wrapAgain`.

Modes, as in GM-325: `COLD=main` (open `main.ts`, ask `m.double` at once),
`all` (open everything first), `wait3` (open `main.ts`, wait 3 s). Each was
re-run with `hover.contentFormat = [markdown, plaintext]` (`-md`).

| Label | Package | `serverInfo` | Binary |
|---|---|---|---|
| np | `@typescript/native-preview@7.0.0-dev.20260707.2` (npm `latest`, **unchanged since GM-325**) | `typescript-go 7.0.0-dev.20260707.2` | `native-preview-darwin-x64/lib/tsgo --lsp --stdio` |
| ts71 | `typescript@7.1.2` (npm `latest`) | `typescript 7.1.2` | `typescript-darwin-x64/lib/tsc --lsp --stdio` |
| tsnext | `typescript@7.2.0-dev.20261217.1` (npm `next`) | `typescript 7.2.0-dev.20261217.1` | same, from its own platform tarball |
| vtsls | `@vtsls/language-server@0.3.0` (still npm `latest`; last publish 2025-12-24) | `vtsls 0.3.0` | `/opt/local/bin/vtsls --stdio` |

Host: darwin x86_64, Node v22.23.4, npm 10.9.10. On Node 22 the npm bin
wrappers run (`node_modules/.bin/tsc --version` gives `Version 7.1.2`, and
`.bin/tsgo` gives `Version 7.0.0-dev.20260707.2`, both exit 0). GM-325 saw
them fail on Node 20.6.

Scripts and raw output (scratchpad, not durable):
`/private/tmp/claude-501/s/616492772911/scratchpad/gm518/scripts/{trace.mjs,trace2.mjs,trace3.mjs,trace4.mjs,trace4min.mjs,trace5.mjs,run.sh,latency.sh,latency2.sh,fork.sh,patch.py,summ.py,simhover.py}` (fork sources in `…/gm518/fork/ts`, its diff in `…/gm518/out/fork.diff`)
and `/private/tmp/claude-501/s/616492772911/scratchpad/gm518/out/*.json|*.txt`.

## 3. Traces per blocker

### 3.1 Blocker (a): `definition` at an overloaded call

All three native builds gave **identical** answers on every row (1-based
`file:line:col`).

| Site | native (np = ts71 = tsnext) | vtsls |
|---|---|---|
| `format("a")`, named import (main.ts:38:10) | `overload.ts:11:17, 12:17, 10:17` (**set**) | `overload.ts:10:17` |
| `format(1)`, named import (main.ts:38:24) | `10:17, 12:17, 11:17` (**set**) | `11:17` |
| `format(2)`, named import, another file | `10:17, 12:17, 11:17` (**set**) | `11:17` |
| `ov.format("n")`, namespace import | **`10:17`** (bound) | `10:17` |
| `pad("x")` / `pad(1, 2)`, same file | **`1:17` / `2:17`** (bound) | same |
| `sh.area()` / `sh.area(3)`, method, same file | **`8:3` / `9:3`** (bound) | same |
| `sh2.area(5)`, method on a class imported from another file | **`9:3`** (bound) | same |
| fixture2 `dflt(4)`, overloaded default import | set of 3 | 1 |
| fixture2 `wrapAgain(5)`, renamed barrel re-export | set of 3 | 1 |

Raw (ts71; np and tsnext byte-identical apart from the URI root):

```json
{"method":"textDocument/definition","params":{"textDocument":{"uri":"file:///…/src/main.ts"},"position":{"line":37,"character":9}}}
-> [{"originSelectionRange":{"start":{"line":37,"character":9},"end":{"line":37,"character":15}},
     "targetUri":"file://…/src/overload.ts","targetRange":{"start":{"line":10,"character":0},"end":{"line":10,"character":46}},
     "targetSelectionRange":{"start":{"line":10,"character":16},"end":{"line":10,"character":22}}},
    {"…":"…","targetRange":{"start":{"line":11,"character":0},"end":{"line":13,"character":1}},
     "targetSelectionRange":{"start":{"line":11,"character":16},"end":{"line":11,"character":22}}},
    {"…":"…","targetSelectionRange":{"start":{"line":9,"character":16},"end":{"line":9,"character":22}}}]
```

vtsls at the same request:

```json
-> [{"originSelectionRange":{"start":{"line":37,"character":9},"end":{"line":37,"character":15}},
     "targetUri":"file://…/src/overload.ts","targetRange":{"start":{"line":9,"character":0},"end":{"line":9,"character":46}},
     "targetSelectionRange":{"start":{"line":9,"character":16},"end":{"line":9,"character":22}}}]
```

In every traced set the bound overload is the **last** element. This is not
documented and is not relied on (§8).

### 3.2 Blocker (b): the `(alias) ` hover prefix, and the normalisation

Plaintext hover (no `hover` capability sent, which is what the bridge does
today). ts71 is shown; np and tsnext are identical:

```json
{"method":"textDocument/hover","params":{"textDocument":{"uri":"file:///…/src/main.ts"},"position":{"line":37,"character":9}}}
-> {"contents":{"kind":"plaintext","value":"(alias) function format(value: string): stringFormats a value for display - two overload signatures over one\nimplementation. …"}}
hover at overload.ts:10:17 (declaration 0)
-> {"contents":{"kind":"plaintext","value":"function format(value: string): stringFormats a value for display - …"}}
hover at overload.ts:11:17 (declaration 1)
-> {"contents":{"kind":"plaintext","value":"function format(value: number): stringFormats a value for display - …"}}
```

With `hover.contentFormat = [markdown, plaintext]` the signature is fenced
and the documentation is separate:

```json
-> {"contents":{"kind":"markdown","value":"```typescript\n(alias) function format(value: string): string\n```\nFormats a value …"}}
```

`ov.format("n")` (namespace) and the same-file `pad` / `Shape.area` calls
carry no `(alias) `.

**Simulation of the bridge.** `simhover.py` is a line-for-line port of
`hover_text`, `normalise_hover` and `hover_matches`
(`plugins/sdk-lsp/src/bridge/hover.rs:12-68`), with the implementation
excluded as `choose_overload` excludes it. It was run on the traced hovers:

```
ts71-all.json    as-is | format("a")->[] UNBOUND; format(1)->[] UNBOUND; format(2)->[] UNBOUND
ts71-all.json    strip | format("a")->[0] OK;     format(1)->[1] OK;     format(2)->[1] OK
ts71-all-md.json strip | format("a")->[0] OK;     format(1)->[1] OK;     format(2)->[1] OK
(np and tsnext: the same six lines)
```

So `overload_disambiguation = "hover"` plus "strip a leading `(alias) `
from the call's hover" binds each of these to the overload vtsls's
`definition` names. Plaintext works without a capability change, because
the call and the declaration carry the same documentation, which runs onto
both signatures identically. Markdown is cleaner (§7, option).

### 3.3 Residual gap: generic and default imported overloads

fixture2, ts71 (tsnext identical):

```json
call wrap([1, 2]):  def = [gen.ts:7:17, 8:17, 5:17]
                    hover "(alias) function wrap<number>(x: number[]): numberFirst: wraps an array.\n\nSecond paragraph…"
decl wrap #0:       hover "function wrap<T>(x: T[]): TFirst: wraps an array.\n\nSecond paragraph…"
call dflt(4):       def = [gen.ts:11:25, 13:25, 12:25]   hover "(alias) function dflt(a: number): number"
decl dflt #1:       hover "function dflt(a: number): number"
call wrapAgain(5):  hover "(alias) function wrap<5>(x: 5): 5Second: wraps a value."
```

- A non-generic default import (`dflt`) matches after the strip.
- A renamed re-export (`wrapAgain`) shows the declaration's own name
  (`wrap`), so the name is not the problem.
- A generic overload never matches: the call hover is instantiated
  (`<number>`, `<5>`), the declaration hover is not. The bridge leaves it
  unbound. That is the safe failure, but vtsls binds it (`gen.ts:5:17`).
  How many such sites a real project has is a measure-slice question (§9 S6).

Everything else in fixture2 behaved as in §3.1. (`wrap(3)` and `dflt("s")`
in the first fixture2 run were asked at the first call on the same line, a
script bug; §3.4 re-traces every call at its own position.)

### 3.4 Closing the generic gap: three routes, traced

The owner asked whether tsgo can be patched to bind generic imported
overloads too. The routes, cheapest first.

#### 3.4.1 Route 1, bridge only: `textDocument/signatureHelp`

`signatureHelp` asked just inside the call's `(` returns the call's
candidate signatures and `activeSignature`, the index of the one the checker
resolved. Traced on fixture2 (rewritten so every call has its own line and
type-checks) and on the conformance `format`, with the bridge's own minimal
capabilities (no `signatureHelp` client capability, no `context`;
`trace4min.mjs`):

```json
{"method":"textDocument/signatureHelp","params":{"textDocument":{"uri":"file:///…/src/use.ts"},"position":{"line":5,"character":17}}}
-> {"signatures":[{"label":"wrap(x: number[]): number"},{"label":"wrap<T>(x: T): T"}],"activeSignature":0,…}
```

| Call (fixture2 `use.ts`) | tsgo `definition` | tsgo `activeSignature` | → k-th bodiless declaration | vtsls `definition` |
|---|---|---|---|---|
| `wrap([1, 2])` (generic) | set of 3 | 0 | `gen.ts:5:17` | `gen.ts:5:17` |
| `wrap(3)` (generic) | set of 3 | 1 | `gen.ts:7:17` | `gen.ts:7:17` |
| `dflt(4)` (default import) | set of 3 | 1 | `gen.ts:12:25` | `gen.ts:12:25` |
| `dflt("s")` | set of 3 | 0 | `gen.ts:11:25` | `gen.ts:11:25` |
| `wrapAgain(5)` (renamed re-export, generic) | set of 3 | 1 | `gen.ts:7:17` | `gen.ts:7:17` |
| `format("x")` (conformance) | set of 3 | 0 | `overload.ts:10:17` | `overload.ts:10:17` |
| `format(7)` | set of 3 | 1 | `overload.ts:11:17` | `overload.ts:11:17` |

7/7 agree with vtsls, on ts71 and tsnext (`trace4.txt`, `trace4min.txt`).
The signature list holds the overloads only (never the implementation), so
the index maps onto the bodiless declarations in declaration order.

Edge cases (`fixture3`, `trace5.mjs`):

| Case | tsgo `definition` | `activeSignature` / count | vtsls `definition` | Verdict for the rule |
|---|---|---|---|---|
| `amb(amb(1))`, outer and inner (paren of each) | set | 1/3 both | `lib.ts:8:25` both | agrees |
| `gen<number>(3)`, explicit type arguments | set | 1/2 | `lib.ts:11:17` | agrees (the `(` is found after the `<…>`) |
| `amb(` with arguments over 3 lines | set | 2/3 | `lib.ts:9:25` | agrees |
| `amb({})` / `amb()`, no overload matches (`@ts-expect-error`) | set | 0/3 | `lib.ts:7:25` | agrees: both servers report the checker's "best candidate" on an erroneous call. Parity with vtsls, not a new risk |
| `mm.m("s")` on an interface merged from **two** declarations | `lib.ts:2:3` (already bound) | **1**/2, signatures in **reverse** declaration order | `lib.ts:2:3` | **index ≠ declaration order**. Never reached, because `definition` already binds receiver methods, and the rule below excludes it anyway |

The merged-interface row is the one way `activeSignature` could mis-bind.
The rule therefore fails closed unless all of these hold:

1. `definition` named ≥2 declarations of one node (else `"none"` already
   decided);
2. the node's bodiless declarations are contiguous ordinals in one file (a
   function overload set always is; merged interfaces and namespaces are not);
3. `signatures.len()` equals the number of bodiless declarations;
4. `0 ≤ activeSignature < len`;
5. the bridge finds the call's `(` in the source after the callee name,
   skipping whitespace, one balanced `<…>` type-argument list and `?.`.
   No `(` (a tagged template, JSX, a decorator without arguments) means
   unbound.
6. the call has no trailing comma (`f(a, b,)`), or the server was sent the
   file with it replaced by a space (§11, F1+F2). A recorded comma position
   that holds no `,` (an argument list with a syntax error) means unbound.

Other requests tried, none of which names the bound overload:

- `textDocument/prepareCallHierarchy` returns the first declaration
  (`gen.ts:5:17`) for every call.
- `textDocument/typeDefinition` returns the whole set on tsgo and the
  implementation on vtsls.
- `textDocument/implementation` and tsgo's `customSourceDefinition` are about
  other things.

**A hover rule that erases type parameters is rejected.** `wrap<number>(x:
number[]): number` against `wrap<T>(x: T[]): T` can only be matched by
unifying types. A textual erasure (drop `<…>`, replace type names) makes
`f<T>(x: T)` and `f(x: number)` equal, which mis-binds instead of failing
closed. `signatureHelp` carries the checker's own resolution, so it needs
no such guess.

Cost: one extra request per overloaded call whose `definition` lists a set
(the hover path costs 1 + N). That is 0-15 ms per question on a loaded
project (§6).

#### 3.4.2 Route 2, upstream: the root cause is a 5-line fix

The native port's sources moved: `microsoft/typescript-go` is archived, and
the Go code now lives in **`microsoft/TypeScript`** under `tsc/` (binary
symbols `github.com/microsoft/TypeScript/tsc/internal/...`; `main` at
`89f33179f4`, 2026-12-23). The place is
`tsc/internal/ls/definition.go`, `provideDefinitionAtPosition`:

```go
declarations := getDeclarationsFromLocation(c, node)        // resolves the alias: all 3 declarations
calledDeclaration := tryGetSignatureDeclaration(c, node)    // GetResolvedSignature: the bound overload
if calledDeclaration != nil && … {
    symbol := c.GetSymbolAtLocation(getDeclarationNameForKeyword(node))   // the *import alias* symbol
    if symbol != nil && core.Some(c.GetRootSymbols(symbol), func(rootSymbol *ast.Symbol) bool {
        return symbolMatchesSignature(rootSymbol, calledDeclaration)      // alias != function symbol → false
    }) {
        declarations = nil                                                  // (not reached for an import)
    } else {
        declarations = core.Filter(declarations, func(n) bool { return n != calledDeclaration })
    }
    declarations = append(declarations, calledDeclaration)                 // hence "bound one last"
}
```

`getDeclarationsFromLocation` resolves the alias (`c.ResolveAlias`), but the
signature-match test uses the unresolved alias symbol. It never matches for an
imported callee, so the code keeps every other declaration and appends the
bound one. This also explains §3.1's "bound overload is always last". The JS
implementation (TS 5.x `goToDefinition.ts`) resolves the alias first
(`getSymbol(node, checker, stopAtAlias)`) and returns only the signature.
The fix resolves the alias before the test:

```diff
 		symbol := c.GetSymbolAtLocation(getDeclarationNameForKeyword(node))
+		if symbol != nil && symbol.Flags()&ast.SymbolFlagsAlias != 0 {
+			if resolved, ok := c.ResolveAlias(symbol); ok {
+				symbol = resolved
+			}
+		}
 		if symbol != nil && core.Some(c.GetRootSymbols(symbol), …
```

**Traced on a local build** (`fork.sh`). It was a blobless sparse clone of
`tsc/` at `89f33179f4`, built with `go1.27.5 darwin/amd64`, once unpatched
(the control) and once patched. Each binary was dropped into the
`7.2.0-dev.20261217.1` platform package for its `lib.*.d.ts`:

| | unpatched build (control) | patched build | vtsls |
|---|---|---|---|
| fixture2, 7 imported overload calls | 7 × set of 3 | **7 × the single bound declaration** | same as patched |
| fixture3, 8 edge cases | 6 sets, 2 receiver methods bound | **all 8 single**, equal to vtsls row by row | - |
| conformance fixture, 24 definition rows | `format` ×3 sets; the other 21 single | **all 24 single**; the 21 unchanged | same as patched |

The control reproduces the released behaviour, and the patch alone moves
every imported overload to the bound declaration without changing any
other row. Build cost on this host: cold 184.9 s real (user 373.9, sys
25.7) at load average 16.8-23.1, incremental after the patch 34.8 s real
(user 84.6, sys 7.8) at 22.9. Binary 43.9 MB.

Upstream status: no open issue or PR found
(`gh api search/issues`, three queries on `microsoft/TypeScript` and
`microsoft/typescript-go`). The closest test,
`tsc/internal/fourslash/tests/goToDefinitionSignatureAlias_test.go`, covers
`const g = f` aliases, not imports. A PR is the diff above, plus a
fourslash test with an imported overload, plus the baseline updates any
existing go-to-definition baselines need (not run here). **Effort:** about
half a day including the CLA and review round-trips. **Odds:** good. It
restores parity with the JS implementation, which the TS 7 team treats as a
bug class, and the change is local to one function. Timing is theirs: a
fix would reach a `7.x` release weeks to months after merge, and we cannot
force it.

#### 3.4.3 Route 3, a fork we build and ship

Same patch, our binary. Cost:

- builds for 7 targets (`darwin-arm64/x64`, `linux-x64/arm64/arm`,
  `win32-x64/arm64`) in CI. Go cross-compiles them, so it is ~3 min of CPU
  each cold;
- hosting 7 × ~44 MB binaries plus the `lib.*.d.ts` set per release, with
  our own checksums. npm's `integrity` no longer vouches for them;
- a rebase and rebuild for every TypeScript 7 release we want to follow
  (7.1 → 7.2 already in flight), forever, or a fork that ages;
- users then run a compiler that is not Microsoft's release, a supply-chain
  claim we would have to own.

#### 3.4.4 Recommendation

**Route 1 now, route 2 in parallel, no route 3.**

- Route 1 binds every traced case on the **released** `typescript@7.1.2`,
  which is what the managed install downloads from npm with npm's own
  checksums (owner Q3). It fails closed on the one ordering hazard.
- Route 2 costs half a day and makes route 1 dormant once it ships:
  `definition` then names one declaration, and the existing `"none"` rule
  binds before `signatureHelp` is ever asked. Nothing has to be removed when
  it lands.
- Route 3 buys nothing route 1 does not, at a standing cost.

Route 1 also **replaces** the `(alias) ` hover normalisation proposed in
§3.2: it covers the non-generic cases too (7/7 above), in one request
instead of 1 + N. So no hover-prefix field is needed in the SDK (§7).

## 4. Readiness

### 4.1 Signal

| | tsgo (all three builds) | vtsls |
|---|---|---|
| server→client requests | `workspace/configuration` (sections `js/ts`, `typescript`, `javascript`, `editor`), `client/registerCapability` (`workspace/didChangeConfiguration`), `window/workDoneProgress/create` (token `tsgo-loading-N`) | `workspace/configuration` (section `""`), `window/workDoneProgress/create` |
| `$/progress` | `begin "Loading"` … `end` around a project load (robocora-fe: begin 284 ms, end 291 ms; fixture with ATA: "Installing types for 'fixture'", 40 reports) | `"Analyzing '<file>' and its dependencies"`, `"Initializing '<tsconfig>'"` |
| `window/logMessage` | ~490 per fixture run (snapshot dumps). Noise only; the bridge treats notifications as noise | 12 |
| `publishDiagnostics` | 1 (a tsconfig), plus a pull `diagnosticProvider` | none |
| positionEncoding | `utf-8` | absent (UTF-16) |

**Readiness behaviour.** tsgo blocks a `definition` until the project of the
opened file is loaded, then answers correctly:

- the fixture's cold question in mode `main` came back correct after 61-73 ms
  (np/ts71/tsnext), with no empty answer;
- on robocora-fe, 12 of 12 runs answered correctly on the first attempt
  (`attempts: [[257, 256, 1]]` = since didOpen, request time, number of
  locations).

vtsls in `main` mode with null settings returned `[]` after 1162 ms and again
on a 200 ms re-ask (the GM-325 behaviour). `readiness = "on-demand"`
(GM-325 §3) fits tsgo with no change, and nothing tsgo emits needs a new
readiness rule. The 120 s `WARM_UP` (`plugins/typescript/src/semantic.rs:79`)
is harmless but unnecessary for tsgo.

### 4.2 ATA: a write and an `npm` run unless switched off

```
$/progress {"token":"tsgo-loading-2","value":{"kind":"begin","title":"Loading","message":"Installing types for 'fixture'"}}
$ stat -f "%SB %N" ~/Library/Caches/typescript/7.*
Dec 25 18:19:50 2026 …/typescript/7.0    (created by the np run)
Dec 25 18:20:15 2026 …/typescript/7.1    (ts71)
Dec 25 18:20:16 2026 …/typescript/7.2    (tsnext)
$ cat ~/Library/Caches/typescript/7.1/package.json
{"private":true,"dependencies":{"types-registry":"^0.1.799"}}
```

Isolation runs on ts71, cache removed before each:

| `workspace/configuration` answer | ATA progress | cache created |
|---|---|---|
| null everywhere (twice) | yes | yes |
| `{"js/ts":{"foo":1}}` (control) | yes | yes |
| `initializationOptions {"disableAutomaticTypeAcquisition":true}` | yes | yes |
| `{"typescript":{"disableAutomaticTypeAcquisition":true}}` | no | no |
| `{"js/ts":{"disableAutomaticTypeAcquisition":true}}` | no | no |

The plugin's shipped settings (`[plugin.semantic.settings.""]`,
`plugins/typescript/plugin.toml`) answer only section `""`. On robocora-fe,
which has a `tsconfig.json`, ATA did not run under them (no cache, 3/3 runs),
because ATA acts on inferred projects. On the fixture, which has none, it
did. **A tsgo candidate must add a `typescript` section with
`disableAutomaticTypeAcquisition = true`.** The bridge already answers
sections by name (`server_request_reply`, `client.rs:820-842`), so this needs
no SDK change. The caches these runs created were removed.

### 4.3 Shutdown

```json
{"id":45,"method":"shutdown","params":null}
-> {"error":{"code":-32602,"message":"InvalidParams: expected no params, got null"}}
{"method":"exit","params":null}       -> server still running 3 s later
{"id":45,"method":"shutdown"}          -> {"result":null}
{"method":"exit"}                      -> exited 6 ms later (code 1)
vtsls, params null                     -> {"result":null}; exited 9 ms later (code 0)
```

`LspClient::shutdown` (`client.rs:746-770`) sends `Value::Null` for both, so
tsgo would hit `Drop`'s 500 ms grace (`client.rs:782-786`) and then the kill,
on every client drop. The fix is to omit `params` when it is `Null`. That is
spec-conformant for every server, but it touches every language, so the
review and verify slices must cover python, rust and go.

## 5. Receiver calls (`x.foo()`)

Identical on np / ts71 / tsnext / vtsls:

| Site | Answer |
|---|---|
| `g.greet()`, `g: Greetable` parameter (shapes.ts:25:12) | `shapes.ts:7:3` (interface method) |
| `g.greet()`, `g = new Greeter()` local | `shapes.ts:11:3` (`Greeter#greet`) |
| `gi.greet()`, `gi: Greetable = g` local | `shapes.ts:7:3` |
| `s.pick()`, `s = new Store()` local | `members.ts:9:3` |
| `this.hello()` / `super.hello()`, base class in another file | `inherit/base.ts:8:3` |
| static `Store.drop()` | `members.ts:13:10` |
| `sh2.area(5)`, overloaded method, class from another file | `localOverload.ts:9:3` (bound) |

Every other GM-325 §1.3 row (namespace call and read, re-exports, `export *`,
ambiguous `export *`, default import, named import, workspace package
fallback to the import binding) matched vtsls exactly. Implementation:
`Greetable` → `shapes.ts:10:14`, `Greetable#greet` → `shapes.ts:11:3` on
every server. `receiver_calls = "resolved"` holds for tsgo unchanged.

## 6. Latency: time to first answer

**robocora-fe** (`~/Projects/ClaudeProjects/robocora-fe` @ `d7b6389`, pnpm
monorepo, 315 `.ts`/`.tsx` files, `node_modules` present, no tsconfig
`plugins`). Open `apps/web/src/ui/DataSources/DataSources.tsx` only, then
ask `definition` at `toDecimal(` (another file), re-asking every 200 ms until
non-empty. Then ask a cross-package type (`DataSource` from
`@robocora/core/contract`) and a `node_modules` symbol (`useIntl`). Every
server got the settings the plugin ships, sent to whichever section it asks
for (`latency2.sh`). The native runs also answered `typescript` with ATA off
(`latency.sh`). The project tree was clean after all runs.

| Run | load avg (1/5/15) | initialize | first correct answer since didOpen | `time -p` real / user / sys |
|---|---|---|---|---|
| ts71 #1-3 (latency.sh) | 5.06-5.35 | 21-26 ms | 257 / 325 / 349 ms | 0.66-0.79 / 1.09-1.66 / 0.36-0.48 |
| tsnext #1-3 | 5.06-5.35 | 18-20 ms | 262 / 263 / 374 ms | 0.68-0.81 / 1.14-1.60 / 0.34-0.47 |
| np #1-3 | 5.06-5.35 | 16-21 ms | 270 / 350 / 445 ms | 0.68-0.90 / 1.24-2.09 / 0.37-0.58 |
| ts71 #1-3, plugin settings (latency2.sh) | 5.00-5.11 | 19-33 ms | 273 / 440 / 541 ms | 0.68-1.04 / 1.09-2.21 / 0.37-0.66 |
| **vtsls #1-3, plugin settings** | 5.00-5.29 | 200-352 ms | **5333 / 6469 / 9906 ms** | 6.36-11.64 / 0.29-0.54 / 0.07-0.12 |

All answers were correct (`decimal.ts:32:17`, `passport.ts:98:18`, the
react-intl `.d.ts`). Later questions took 0-15 ms on every server.

Reading the clocks:

- tsgo's user time exceeds real: it loads the project on several threads,
  CPU-bound.
- vtsls's user+sys (≤0.66 s) against 6-12 s real does **not** mean it was
  waiting. The trace kills vtsls, so its tsserver child is never reaped, and
  the child's CPU is missing from `time`'s children rusage. That makes this
  wall-clock comparison only, not a CPU comparison.
- vtsls without the plugin's settings answered in 0.96-1.5 s, but from its
  **syntax server**: `DataSources.tsx:4:38`, the import binding. That is
  the reason the plugin pins `useSyntaxServer = "never"`. Those runs are
  not used.

Fixture (§2, GM-325's comparison): tsgo `initialize` 14-23 ms, cold `main`
61-73 ms, `all` 115-166 ms, `wait3` 3-13 ms. vtsls: 194-256 ms, `main` empty
after 1162 ms, `all` 1309-1629 ms, `wait3` 17 ms. Whole run `time -p`: tsgo
real 1.11-1.21 s, user 0.51-1.33, sys 0.15-0.44; vtsls real 3.21-5.38 s,
user 0.42-0.57, sys 0.10-0.12. Load 6.0-7.3 during these.

## 7. Edit map

The design adds tsgo as a resolvable **candidate** in the TypeScript plugin,
classified by its probe output, with per-server config applied in
`prepare`. No new manifest table. An explicit `command` that points at a
`tsc` 7 / `tsgo` binary takes the same path, which is the override.

### 7.1 Cross-file facts and where they came from (g-mesh)

g-mesh answered from its default index root (the main checkout).
`select_project` was not in the loaded tool set, so the worktree was not
selected. The branch differs from `main` only by the version bump, so the
answers stand.

| Question | g-mesh call | Answer |
|---|---|---|
| Where the server candidate list is resolved | `find_callers` `symbol_id` of `semantic::candidates` (plugins/typescript) | only `semantic::resolve` (`plugins/typescript/src/semantic.rs:151`), which calls `lsp::resolve` (`plugins/sdk-lsp/src/resolve.rs:351-367`) |
| Who calls `engine` | `find_callers` `semantic::engine` by id | `tests/no_project_code/mod.rs::pass`, two tests in `tests/semantic_runs_no_project_code.rs`; non-call use in `semantic.rs` (`factory`, via `lsp::reresolving`) |
| Who calls the overload-disambiguation path | `find_callers choose_overload` → `Answers::bind_overload` (answers.rs:499); `find_callers bind_overload` (by id) → `pass::record_answer` (pass.rs:341); `find_callers hover_matches` → `Answers::hovered` (answers.rs:555); `find_callers hover_text` → `pass::record_answer` (pass.rs:539-540) and `Question::is_empty_answer` (questions.rs:89-92) | as listed |
| What references `overload_disambiguation` | `find_references` (ambiguous) → by id `config::SemanticConfig.overload_disambiguation`: `SemanticConfig::new`, `SemanticConfig::from_manifest_at` (config.rs), `tests/lsp_bridge.rs::overload_bridge` (3200). `manifest::SemanticSection.overload_disambiguation` (manifest/src/lib.rs:165): **0 references** (a field read inside `from_manifest_at`, not tracked as a reference). Runtime reads: `pass.rs:45-48, 850, 889` (grep) | as listed |
| Files a tsgo candidate touches | `get_dependencies Incoming` on `plugins/typescript/src/semantic.rs` → `src/main.rs`, `src/semantic/managed_tests.rs`, `tests/no_project_code/mod.rs`, `tests/semantic_runs_no_project_code.rs`; `find_references VTSLS_LAYOUT` → `core/src/language_servers.rs::presence` (303) | plus grep, for non-code: `plugin.toml`, `package.json` / lock, `core/src/cli/servers/pins.rs`, `scripts/test-deps.sh`, `.github/workflows/ci.yml`, README |
| Who calls `LspClient::shutdown` | `find_callers` by id | `<LspClient as Drop>::drop` only (client.rs:782) |
| Follow-up (§3.4, §7.6): `signatureHelp` sites and the managed install | none new. `select_project` was still unavailable, so a worktree index could not be selected; the overload path's callers above (g-mesh) cover the bridge. The sites inside known files came from `grep -n`: `Ask` / `method` / `is_empty_answer` (questions.rs:28-95), `Choice` (landing.rs:229), the `record_answer` arms (pass.rs:518-545), `managed_binaries` (resolve.rs:221), `install_language` / `OWNED_DIRS` / `status_of` (servers.rs:175, 692, 716) | as listed |

### 7.2 Functions to change

| File | Function / site | Lines | Change |
|---|---|---|---|
| `plugins/sdk-lsp/src/config.rs` | `OverloadDisambiguation`, `parse`; the field doc | 200-224, 293-298 | new variant `SignatureHelp` (manifest `"signature-help"`): a `definition` naming several declarations is narrowed by the call's `signatureHelp.activeSignature` under §3.4.1's five conditions |
| `plugins/sdk-lsp/src/bridge/landing.rs` | `Choice`, `choose_overload` | 229-280 | new `Choice::SignatureHelp(candidates)` when the disambiguation is `SignatureHelp` and conditions 1-3 hold; otherwise `Unbound` |
| `plugins/sdk-lsp/src/bridge/questions.rs` | `Ask` (new `OverloadSignature { pending, for_file }`), `method`, `accounted_to`, `is_empty_answer`; new `call_paren_position(source, site)` beside `declaration_name_position` | 28-56, 69-95, 434 | `textDocument/signatureHelp`; an empty answer is `result == null` or no `signatures`; the position is condition 5 |
| `plugins/sdk-lsp/src/bridge/answers.rs` | `bind_overload`; new `signature_helped` beside `hovered` | 499-551, 555-586 | ask one `OverloadSignature` at the call's `(`; conclude with the k-th bodiless ordinal when conditions 3-4 hold, else unbound |
| `plugins/sdk-lsp/src/bridge/pass.rs` | `record_answer`, beside the `Ask::OverloadHover` arm | 518-545 | route `Ask::OverloadSignature` answers to `signature_helped` |
| `plugins/sdk-lsp/src/client.rs` | `request`, `notify`; `shutdown` | 556-570, 746-770 | omit `params` when it is `Value::Null` (tsgo rejects `null`, §4.3; owner Q4: for every language). No new client capability: `signatureHelp` answered without one (§3.4.1) |
| `plugins/typescript/src/semantic.rs` | constants (`SERVER_BIN`, `VTSLS`, `PROFILE`, new `TSGO`/`TSC7` `NpmServer`s, new `MANAGED_NATIVE`, `PROFILE_NATIVE`) | 79-98 | `PROFILE_NATIVE = { language_ids, warm_up: None, .. }` |
| same | `engine`, `bridge` | 110-127 | choose `PROFILE` or `PROFILE_NATIVE` from the classification `prepare` returns |
| same | `prepare` | 132-145 | classify `resolved.version`: `Version 7.` / higher → native. Then set `args = ["--lsp","--stdio"]` (replace the manifest's `--stdio`), `engine = "tsgo"`, `overload_disambiguation = SignatureHelp`, insert settings section `typescript = {disableAutomaticTypeAcquisition = true}` |
| same | `resolve`, `candidates` | 151-175 | candidates in owner-Q1 order: managed vtsls, `vtsls` on PATH, **managed native** (`lsp::managed_binaries(root, "tsgo", <platform bin>)`, `resolve.rs:221`), then PATH-only `tsc` and `tsgo` spellings (`npm_candidates_on_path`). `tsc` is accepted only when its probe prints major ≥ 7 (a TS ≤6 `tsc` has no LSP). Never `<root>/node_modules/.bin` (ADR 0032 D7). Remedy text recommends `g-mesh servers install typescript` or `npm install -g typescript@7` (owner Q2) |
| same | module doc | 1-41 | describe both servers, which one wins, and the ATA and alias rules as present-tense invariants (no history) |
| `plugins/sdk-lsp/src/resolve.rs` | `resolve` | 351-367 | none if the ≥7 check lives in the TS plugin's probe twin/classifier. If it must reject *during* resolution (so a TS 5 `tsc` falls through to the next candidate), add an optional `accept: fn(&str) -> bool` per `Candidate`, or a TS-local loop over `lsp::probe` (299). **Design choice for S2:** the TS-local loop avoids an SDK API change |
| `plugins/typescript/plugin.toml` | header comment; `[plugin.semantic.settings]` | `[plugin.semantic]` block | add `[plugin.semantic.settings.typescript] disableAutomaticTypeAcquisition = true`. Harmless for vtsls, which asks only `""` |
| `plugins/typescript/package.json` + `package-lock.json` | dependencies | - | add `"typescript": "7.1.2"` beside `@vtsls/language-server`. The lock then records all 7 `@typescript/typescript-<os>-<cpu>` optional packages with npm `integrity`, which `server-pins.sh` reads (§7.6) |
| `scripts/server-pins.sh` | npm pin generation and `--check` | 1-30 + its npm block | emit `TS_NATIVE_VERSION` and `TS_NATIVE_PACKAGES: &[(target, NpmPackage)]`, one per platform package, from the lock. Today it **drops** optional packages (pyright's `fsevents`), so these need their own rule |
| `core/src/cli/servers/pins.rs` | generated | - | regenerated, never hand-edited |
| `core/src/cli/servers.rs` | `PINS`, `install_language` (Typescript arm), `node_platform`-like target fn, `status_of`, `OWNED_DIRS`, `remove_from` | 51-55, 175-209, 510-528, 692-757 | Typescript arm installs vtsls (as now) **and** the native package for this host only: `install_npm(root, "tsgo", TS_NATIVE_VERSION, &[that package], from, out)`. Same staging, sha512 `integrity` check, `--from` offline directory and prune as vtsls. No Node needed (a native binary). `make_executable` on `lib/tsc`. `OWNED_DIRS` gains `"tsgo"`. An unsupported host (e.g. FreeBSD) gets a "not available for this platform" line, not an error |
| `core/src/language_servers.rs` | new native layout beside `VTSLS_LAYOUT`; `presence` | 304, 330-353 | report the managed native server (`tsgo/<ver>/node_modules/@typescript/typescript-<plat>/lib/tsc[.exe]`) and a PATH one in `g-mesh status` |
| `core/tests/scripts/server_pins_script.rs` | pin-script tests | - | cover the per-target block and `--check` drift |
| `scripts/test-deps.sh`, `.github/workflows/ci.yml` | `install_typescript`; the vtsls install step | - | `npm ci` in `plugins/typescript` already installs the host's platform package once `typescript` is in the lock; add its `node_modules/.bin` `tsc` to the conformance arm's PATH |
| `README.md` | TS semantic paragraph, Known limits, `servers install` | - | both servers, the order, the managed native download (~12 MB) |
| `docs/adr/` | new ADR (and an ADR 0046 amendment for the managed download) | - | "TypeScript: vtsls and native `tsc --lsp`, classified by probe; overloads bound through `signatureHelp`; managed native install per platform" |

### 7.3 Functions to read for context (S2)

`choose_overload` / `refines` (`bridge/landing.rs:241-300`),
`Answers::bind_overload` (`answers.rs:499-551`), `declaration_name_position` (`questions.rs:434`)
(the candidate hover position), `server_request_reply` (`client.rs:820-842`),
`SemanticConfig::from_manifest_at` settings handling (`config.rs:352-440`),
`npm_candidates_on_path` / `probe` (`resolve.rs:134-160, 299-345`),
`lsp::reresolving` (the factory), and the TS tests
`tests/semantic_runs_no_project_code.rs` (the ADR 0032 guarantees that a new
`tsc` candidate must not weaken).

### 7.4 Alias-hover normalisation: not needed

It was the first round's proposal (§3.2), and it is superseded by
`signatureHelp` (§3.4.1): that binds all 7 traced imported overload calls,
generic ones included, in one request, where the hover rule binds only the
non-generic ones in 1 + N. No `ServerProfile` hover-prefix field and no change to
`bridge/hover.rs`. The pyright `"hover"` path is untouched.

### 7.5 Resolution / override configuration (vs GM-325 §2)

GM-325 §2 (superseded by ADR 0032 D7): a path `command` is the only
candidate, and a bare name is looked up on `PATH` only. Proposed order:

1. A `command` that is a path: that file only. It is classified by its
   probe, so pointing `command` at a TS 7 `tsc` or a `tsgo` **is** the
   override, with no other key to edit.
2. Bare default `vtsls`: managed vtsls, then `vtsls` on PATH (unchanged),
   then **managed native, then `tsc` on PATH if its probe prints `Version 7`
   or later, then `tsgo` on PATH** (new). Owner Q2: look for both, prefer
   `typescript@7`. Whether the native group goes before vtsls is owner Q1.
3. Nothing usable: the existing error, with the remedy naming both installs.

### 7.6 Managed native install (owner Q3: "Да, скачивать")

| | |
|---|---|
| What | `@typescript/typescript-<os>-<cpu>@7.1.2`: the platform package `typescript@7.1.2` lists as optional. It is self-contained: `lib/tsc` (or `tsc.exe`) plus the `lib.*.d.ts` set. No Node, no install script |
| Targets (7) | `darwin-arm64`, `darwin-x64`, `linux-x64`, `linux-arm64`, `linux-arm`, `win32-x64`, `win32-arm64`. The Go binary is static, so the `linux-x64` package should serve musl too (rust-analyzer has a separate musl target; S6 checks one Alpine run) |
| Size | 29.2-31.7 MB unpacked per platform (`npm view … dist.unpackedSize`); the darwin-x64 tarball of the 7.2-dev build is 11.6 MB. One platform is downloaded per machine |
| Pinning | `plugins/typescript/package-lock.json` holds each platform package's `resolved` URL and sha512 `integrity`. `scripts/server-pins.sh` copies them into `pins.rs` (e.g. darwin-x64 `sha512-M6lYqP/RRk/R7qhC1…`, computed by npm, read from the registry). `--check` fails on drift, and `cut-release.sh` already refuses a release whose pins differ from the lockfiles |
| Verification | the existing `obtain(…, Expected::Integrity(..))` path (`servers.rs:270`), as for every vtsls tarball |
| Layout | `<servers>/tsgo/7.1.2/node_modules/@typescript/typescript-<plat>/lib/tsc[.exe]`; `prune_other_versions` keeps one |
| Upgrades | bump `typescript` in `package.json`, `npm install`, `scripts/server-pins.sh`: the same three steps as vtsls |
| Route 2 lands upstream | bump the pin to the first 7.x with the fix. The bridge needs no change (§3.4.4) |

## 8. Risks

| Risk | Effect | Mitigation |
|---|---|---|
| `activeSignature` in a different order from the declarations (merged interfaces, §3.4.1) | a wrong `to_declaration` | conditions 2-3 (contiguous bodiless ordinals in one file, equal count) fail closed; a test with a two-block merged interface whose `definition` returns a set |
| An erroneous call (no overload matches) binds the checker's best candidate | `to_declaration` on a call that does not compile | the same answer vtsls's `definition` gives today (traced), so not a regression |
| `signatureHelp` asked at the wrong `(` (nested call, type arguments, optional call) | a wrong overload | condition 5's parser; the traced nested, `<number>` and multi-line cases agree with vtsls; tests for `f?.(x)` and `f<T>(g(x))` |
| Route 2 never lands upstream | `signatureHelp` stays the only channel | it is a supported LSP request that every TS editor uses, so it is not an undocumented quirk |
| ATA on a project without tsconfig (§4.2) | an `npm` run and a write to `~/Library/Caches/typescript`, against ADR 0032's spirit, and network | the `typescript` settings section; a test that the native config carries it; the seatbelt/landlock sandbox (GM-600/601) also denies the write |
| A TS ≤6 `tsc` on PATH | taken for a server, fails at `initialize` | classify by probe (`Version 7`+ only); a test with a fake `tsc` printing `Version 5.9.3` |
| `params: null` fix changes every server's shutdown | a server that *requires* `params` would now fail | spec says void; verify runs python/rust/go sections |
| The ordering of tsgo's `definition` set changes upstream | none: the "bound one last" ordering is not used | the conformance tsgo arm pins `format` ordinals |
| Managed native download per platform | 7 pins to keep in step; a host with no platform package | pins generated from the lock, never typed; `--check` in the release gate; an unsupported host gets a message, and vtsls still serves it |
| `@typescript/native-preview` is frozen and `typescript-go` archived | `tsgo` on PATH ages | prefer `tsc` from `typescript@7`; engine label `tsgo` names the engine, not the package |
| tsgo logs ~490 `window/logMessage` per small pass | stdout parsing and allocation overhead in the bridge; noise keeps the client "busy" for the settle | measured cost: none visible in the latencies; the measure slice watches the pass time |
| Different compiler from vtsls's TS 5.9.3 | an edge diff between engines on real code | measure slice diffs the two edge sets on a real repo |

## 9. Proposed slicing

| Slice | Kind | Model | Content |
|---|---|---|---|
| S2 | code | opus (real logic: `signatureHelp` disambiguation, classification) | sdk-lsp rows of §7.2 (`SignatureHelp` variant, `Ask::OverloadSignature`, `(` finder, null params); TS plugin rows; ADR; README |
| S3 | code | sonnet with §7.2/§7.6 | managed native install: `package.json`/lock, `server-pins.sh` per-target block, `pins.rs` regenerated, `servers.rs` install/status/remove, `language_servers.rs`, ADR 0046 amendment |
| S4 | review | opus, fresh | S2+S3 diff against §7; ADR 0032 guarantees (no project `tsc`); fail-closed conditions of §3.4.1; shutdown change across languages; pins never hand-typed |
| S5 | tests | sonnet with this edit map | sdk-lsp unit tests (`signatureHelp` binding, each of the five conditions failing closed, merged-interface set, `(` finder cases, omitted null params); TS plugin tests (classification, native `prepare`, candidate order, TS5 `tsc` rejected, `typescript` ATA section, managed native candidate); servers tests (per-target selection, integrity mismatch refused, `--from` offline, remove); conformance tsgo arm (`format` ordinals 0/1, a generic overload, `Greetable#greet`, `Base#hello`) gated on `tsc` 7 on PATH |
| S6 | verify | opus, fresh | `scripts/test-local.sh --base release-4.42.0`; controls in one background script |
| S7 | measure | sonnet | robocora-fe and excalidraw: overload sites bound by vtsls vs tsgo+`signatureHelp` (target: equal), first-answer latency ×3 with `uptime` and `time -p`, false-empty count, edge-set diff vs vtsls; one managed install per available platform (macOS x64, Linux x64, an Alpine container) |
| S8 (optional, owner Q1b) | upstream | opus | the §3.4.2 PR to `microsoft/TypeScript`: patch, a fourslash test with imported generic and default overloads, baselines. Outside the release gate: our code does not wait for it |

Controls for S5/S6 (8; revert code, never the test):

1. `choose_overload` never returns `SignatureHelp` → the sdk-lsp generic
   overload binding test fails.
2. Drop condition 2 (contiguous ordinals) → the merged-interface test
   (which must stay unbound) fails.
3. Drop condition 3 (signature count) → the count-mismatch test fails.
4. `(` finder ignores `<…>` → the `gen<number>(3)` test fails.
5. `prepare` leaves `overload_disambiguation = None` for native → the
   conformance tsgo arm (`format` ordinals) fails.
6. Classification accepts `Version 5.9.3` → the TS5-`tsc`-rejected test
   fails.
7. Remove the `typescript` settings section → the ATA-off config test fails.
8. `shutdown` sends `params: null` again → the client test with a server that
   rejects `null` params (exits only on a param-less `exit`) fails.

The managed install's integrity check already has its own tests and
control (vtsls). S5 adds the per-target selection test. It is not counted
as a new control because it reuses `obtain`.

## 10. Owner questions

### 10.1 Answered (2026-12-25, quoted verbatim)

- **Q2. Which install to look for and recommend:** "Искать обе, советовать
  typescript@7 (Recommended)". Applied in §7.2 (`candidates`, remedy) and
  §7.5.
- **Q3. Should `g-mesh servers install typescript` download the native
  server too:** "Да, скачивать". This was not the recommended option.
  Applied in §7.2 (managed-install rows), §7.6 and slice S3.
- **Q4. Fix the shutdown message for every language:** "Да, для всех
  (Recommended)". Applied in §7.2 (`client.rs`) and control 8.
- **Q1 (first round)** got a question back instead of an answer: "А мы
  можем пропатчить tsgo чтобы он и обобщенный перегруз функций тоже
  разбирал бы?" Answered by §3.4. Yes, two ways, and neither needs us to
  ship a modified tsgo. Q1 is asked again below.

- **Q1 (second round). Which TypeScript server first:** "Нативный первым +
  обход, плюс PR в Microsoft (Recommended)". Native group (managed native,
  `tsc` 7 on PATH, `tsgo` on PATH) goes before vtsls, overloads bound through
  `signatureHelp` (§3.4.1); the §3.4.2 upstream PR is slice S8, submitted
  only after a separate owner confirmation.
- **Batch plan:** "Утверждаю, GM-755 в следующий релиз (Recommended)".

### 10.2 Open (answered above, kept as asked)

1. **Which TypeScript server should g-mesh try first, now that the native
   one can be made exactly as precise?**

   Background. g-mesh uses a TypeScript "language server" to work out what
   each call in a TypeScript project points to. Today that is vtsls, built
   on Microsoft's older JavaScript-based TypeScript engine. The new native
   engine (shipped as TypeScript 7) is much faster on the first question:
   about 0.3-0.5 s instead of 5-10 s on a 315-file project.

   Out of the box it had one blind spot. For an overloaded function
   imported from another file (one name, several signatures, e.g.
   `wrap(list)` / `wrap(value)`), it did not say *which* signature a call
   uses. This round found two fixes:
   - **(a) No change to TypeScript.** g-mesh asks the server one extra,
     standard question at such calls ("which signature is active here?").
     It gave the right answer on all 7 test calls and agreed with vtsls on
     8 edge cases. Where the answer could be ambiguous, g-mesh skips the
     detail rather than guess.
   - **(b) A 5-line fix inside TypeScript itself.** We built it locally:
     with it, the native server answers like vtsls on every test without
     the extra question. It would go to Microsoft as a pull request, and
     when it ships is up to them.

   The third idea, shipping our own patched build of TypeScript, is not
   recommended. It means 7 builds per release, hosting our own binaries,
   and following every TypeScript release forever, for nothing (a) does
   not already give.

   Options:
   - *Native first (with fix a), vtsls as fallback; also send Microsoft
     the 5-line fix (Recommended).* Benefit: every user gets the 15-20×
     faster first answer, at vtsls's precision, on the released
     TypeScript 7 that `g-mesh servers install typescript` will now
     download. Microsoft's fix later makes the extra question unnecessary,
     with no change on our side. Risk: a different compiler than today
     (TypeScript 7 vs 5.9), so some links on real projects may differ. The
     measure slice compares both servers on two real projects before
     release, and a fallback to vtsls remains.
   - *Native first (with fix a), without the upstream pull request.*
     Benefit: half a day less work. Risk: the extra question stays
     forever (cost: one quick request per such call).
   - *vtsls first, native only when vtsls is missing (with fix a).*
     Benefit: nothing changes for current users. Risk: most users never
     get the speed-up, and vtsls has had no release for a year (last
     2025-12).
   - *Wait for Microsoft's fix before switching (no fix a).* Benefit: the
     least code in g-mesh. Risk: unknown wait (weeks to months, or never),
     with generic overload calls losing detail meanwhile.

## 11. S18 diagnosis: wrong overload ordinals on excalidraw

### 11.1 Cause

**A trailing comma in the call's argument list.** In signature-help mode the
checker counts a trailing comma as one more argument
(`tsc/internal/checker/checker.go`, `resolveCall`:
`signatureHelpTrailingComma = checkMode&CheckModeIsForSignatureHelp != 0 &&
ast.IsCallExpression(node) && node.ArgumentList().HasTrailingComma()`; then
`hasCorrectArity`: `argCount = len(args) + 1`). That exists so that `f(a, |`
offers overloads that take another argument, but the flag comes from the
syntax tree, not from the cursor. So for a call formatted the prettier way:

- `addEventListener(document, EVENT.KEYDOWN, (event) => …, { capture: true },)`
  is checked as 5 arguments. No overload takes 5, so resolution fails, the
  resolved signature is the failure candidate, which is not one of the
  candidates, and `createSignatureHelpItems` keeps `selectedItemIndex = 0`.
  `activeSignature: 0` is window+K.
- `pointFrom(viewportCoordsToSceneCoords(…),)` is checked as 2 arguments.
  Only the `(x, y)` overload passes the arity check, so it is reported:
  `activeSignature: 0`.

The answer does not depend on where the question is asked. The bridge asks
at the right place and maps the index correctly: ordinal = k-th bodiless
declaration holds on every call here once the trailing comma is gone. Nor is
this tsgo-specific: vtsls 0.3.0 (TypeScript 5.9) gives the same
`activeSignature` on 36 of 36 calls. vtsls binds through `definition`, which
uses the normal resolution, not signature help. The §3.4.1 traces passed
because none of their calls ended in a trailing comma.

**Case 3 is mis-bound, not unbound.** The native arm bound all 25 affected
calls in `App#addEventListeners` to ordinal 0. It keeps one edge per
`(caller, target, ordinal)` (S17 db: `addEventListeners` → ordinals {0, 2}
native, {0, 2, 3, 4, 5} vtsls), so these mis-bindings merged into the
correct ordinal-0 edge that the `window` calls already produced. The 3
"missing" edges are what is left of 25 wrong calls. **S17's edge diff
undercounts**: per call, the native arm is wrong on 25 of the 36
`addEventListener` calls in that method. A re-measure must compare call by
call (the S18 probe, or the bridge's decisions per site), not edge rows.

### 11.2 Evidence (stdio probe, excalidraw @1acf66ed, native 7.1.2 and vtsls 0.3.0)

Probe: `s18/probe.mjs` in this session's scratchpad (not durable). It opens
each file with the bridge's capabilities and asks `definition` and `hover`
at the callee, and `signatureHelp` at: just inside `(` (the bridge's
position), the same with `context` `triggerKind` 1 and 2 (`"("`), the first
argument, after the last comma and just before `)`. The calls are
`LibraryMenu.tsx:275`, `App.tsx:1530` and `App.tsx:1539`, plus all 33
`addEventListener` calls in `App#addEventListeners` (36 calls).

| Call | bridge `activeSignature` (all 6 positions/contexts, both servers) | same, trailing comma removed in the opened text (native) | `hover` at the callee (native: the checker's own resolution) |
|---|---|---|---|
| `LibraryMenu.tsx:275` `addEventListener(document, KEYDOWN, …, {capture},)` | 0 / 6 | **2** | `addEventListener<EVENT.KEYDOWN>(target: Document, …` |
| `App.tsx:1530` `pointFrom(viewportCoordsToSceneCoords(…),)` | 0 / 3 | **1** | `pointFrom<GlobalCoord>(coords: GlobalCoord): GlobalPoint` |
| `App.tsx:3852` `addEventListener(document.fonts, "loadingdone", …,)` | 0 / 6 | **4** | `…(target: FontFaceSet, …` |
| `App.tsx:3882` `addEventListener(this.excalidrawContainerRef.current, WHEEL, …,)` | 0 / 6 | **5** | `…(target: Document \| (Window & …) \| HTMLElement \| …` |
| `App.tsx:3905` `addEventListener(document, GESTURE_START, … as any, false,)` | 0 / 6 | **3** | `…(target: Document, type: string` |
| `App.tsx:3848` `addEventListener(document, POINTER_UP, …, {` (no trailing comma) | 2 / 6 | 2 | `…(target: Document, …` |

Raw shape (native, `LibraryMenu.tsx:275`, bridge position line 274, character 28, zero-based):
`{"activeSignature":0,"activeParameter":0,"signatures":[{"label":"addEventListener(target: Window & typeof globalThis, type: EVENT.KEYDOWN, …"},{"label":"addEventListener(target: Window & typeof globalThis, type: string, …"},{"label":"addEventListener<K extends keyof DocumentEventMap>(target: Document, …"},…]}`.
Only the active label is instantiated; the others print their declared
generics. `activeParameter` just before `)` is 4 on a 4-argument call with a
trailing comma (the cursor sits in the phantom 5th argument), 3 without one.

Totals over the 36 calls:

- 28 end in a trailing comma. Native is wrong on 25 of them; the other 3 are
  calls whose correct answer is 0.
- Removing the comma in memory (`didOpen` text only, nothing on disk) makes
  `activeSignature` equal the hover's resolution on 36/36.
- The upstream `definition` fix of §3.4.2 (`pkg-patched`, 7.2.0-dev) returns
  one declaration, the correct one, on 36/36. It uses the normal resolution.
- Definition at the callee: native returns all 7 declarations, vtsls 1.

### 11.3 What does not fix it

- **Another position or `context`.** Six variants give the same answer on
  every call.
- **An arity cross-check on the active signature** (its parameters must fit
  the written argument count). It catches `pointFrom` (2 required, 1 given).
  It misses `addEventListener`: the failure candidate, window+K, accepts the
  4 arguments written.
- **Comparing `hover` with the active label.** It only detects the mismatch:
  the other labels are uninstantiated, so the hover's signature cannot be
  matched to them (the §3.4.1 objection to hover).

### 11.4 Fix proposal

The syntactic fact the server mis-handles is exact and cheap to know at
extraction time: the TypeScript extractor has the tree-sitter `arguments`
node of every call.

- **F1 (fail-closed, required).** An `OverloadCall` site carries the position
  of its argument list's trailing comma. `ask_signature` leaves a call that
  has one unbound, so its structural edge stands. Exact, small. Cost: on
  prettier-formatted code most multi-line overloaded calls lose their
  ordinal (28 of the 36 here; vtsls binds them all).
- **F2 (recover, on top of F1).** `sync_documents` sends the server the text
  with each such comma replaced by a space: same length, so every position
  is unchanged and it is TypeScript with identical meaning (the 36/36 probe
  row). The text hash stays over the original, so no spurious `didChange`.
  F1's refusal then applies only when the character at the recorded
  position is not `,` (the index and the text disagree). Parity with vtsls
  on these calls, with no upstream change.
- **F3 (upstream, longer term).** The §3.4.2 `definition` fix removes the
  `signatureHelp` hop altogether, and is verified here on 36/36. A second
  upstream report: signature help should count the trailing comma only when
  the cursor is past it.

### 11.5 Edit map

| File | Function / item | Lines (tip 8238e6cb) | Change |
|---|---|---|---|
| `plugins/sdk/src/graph.rs` | `OpenSite` | 148-200 | new field `trailing_comma: Option<Position>`: the `,` that ends a call's argument list, wire columns; `None` for no comma and for every non-call site |
| `plugins/sdk/src/graph.rs`, `plugins/sdk/toy/main.rs`, `plugins/python/src/extractor/bodies.rs`, `plugins/rust/src/extractor/bodies.rs`, `plugins/sdk-lsp/src/bridge/tests.rs`, `plugins/sdk-lsp/tests/lsp_bridge.rs`, `plugins/typescript/src/extractor/sites.rs` | the 25 `OpenSite { … }` literals | - | `trailing_comma: None`, except the TS `OverloadCall` one |
| `plugins/typescript/src/extractor/model.rs` | `CallSite` | 119-124 | field `trailing_comma: Option<Position>` |
| `plugins/typescript/src/extractor/sites.rs` | `record_call_site` | 46-57 | from `at` (the callee name) up to the `call_expression` whose `function` contains it; its `arguments` node's last token before `)` is `,` → that position via `self.columns.at`. An `arguments` node with an `ERROR` child → treat as a trailing comma at an impossible position (F2's `,` check then fails, so unbound). **As built (S19, S24):** the rule is `arguments.has_error()` (an `ERROR` or `MISSING` node anywhere inside, a callback body included), not a direct `ERROR` child: stricter, fails closed, and also catches a missing `)`. An empty argument (`f(1,,)`, `f(,)`), which tree-sitter accepts without an error, gets the same impossible position: blanking the last comma would leave TS another. The comma is recorded on `ReceiverCall` sites too: an untyped receiver call onto an overload set also reaches `ask_signature` |
| `plugins/typescript/src/extractor/sites.rs` | `record_overload_call_sites` | 63-82 | copy it onto the `OpenSite` |
| `plugins/sdk-lsp/src/bridge/answers.rs` | `ask_signature` | 559-588 | F1: a site with `trailing_comma` and no blanked comma (F2's check) → `conclude(landing, None)`. **As built (S24):** "blanked" is read from what the server holds, not from the index text: each open document records the comma positions blanked in the copy sent (`OpenDocument::blanked`), the pass hands them to `Answers::blanked`, and a site's comma must be in that set |
| `plugins/sdk-lsp/src/bridge.rs` | `sync_documents` | 743-797 | F2: when the profile's disambiguation is `SignatureHelp`, the `text` of `didOpen`/`didChange` is the source with every `OverloadCall` site's trailing comma (in that file's open sites) replaced by `' '`, only where that character is `,`; hash unchanged. **As built (S24):** a file is re-sent when its text hash or its set of commas to blank changed (a resolution change re-extracts a file with unchanged text and can add an `OverloadCall` site); the blanked text is built only for a file actually sent; a newly started server gets every file opened again |
| `plugins/sdk-lsp/src/bridge/questions.rs` | doc of `Ask::OverloadSignature`, `call_paren_position` | 57-61, 438-449 | doc only: the trailing-comma rule |
| `docs/design/GM-518-tsgo.md` §3.4.1 | the five conditions | 254-264 | add condition 6 (trailing comma: F1/F2) |

### 11.6 Behaviours to pin

1. The extractor records the trailing comma exactly:
   - `f(a, b,)` and `f(a, // c` + newline + `)` have one;
   - `f(a, b)`, `f(",)")` and `` f(`${x},`) `` have none;
   - nested `f(g(a,), b)`: the inner call has one, the outer none;
   - a call with a syntax error in its arguments is never bindable.
2. F1: a multi-line call with a trailing comma to an overload set whose
   arity n+1 fails (the `addEventListener(document, K, fn, opts,)` shape) is
   unbound, never ordinal 0. Control: drop the F1 check, and the bridge test
   with a scripted `activeSignature: 0` binds 0.
3. F2: the server receives the text with a space at the comma's offset and
   the same length; a later question's position is unchanged; an unchanged
   file sends no `didChange`.
4. F2 end to end on the native server (fixture, real tsgo):
   - `addEventListener(document, …,)` binds the document overload;
   - `pointFrom(coords,)` binds the one-argument overload, not `(x, y)`.

   Control: revert the blanking, and both bind ordinal 0.
5. The recorded position does not hold a `,` (index and text disagree): no
   blanking, and the call is unbound.
6. The re-measure (S17 repeat) compares the decision per call site on
   excalidraw. Target: 0 calls where native and vtsls bind different
   declarations.

### 11.7 Owner decision

Whether 4.42.0 ships F1 alone or F1+F2:

- F1 alone is the smaller change. It leaves most multi-line overloaded calls
  in prettier-formatted projects without their exact signature, an edge
  without `toDeclaration`, until F3 lands upstream.
- F2 restores parity with vtsls. It costs one more function (`sync_documents`)
  and the extra principle that the server's copy of a file may differ from
  the index by whitespace-equivalent bytes.

Recommendation: F1+F2.
