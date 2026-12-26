//! The TypeScript plugin's semantic tier: finding a TypeScript language
//! server and handing it to the SDK's generic [`LspBridge`].
//!
//! Everything about *driving* a language server is the SDK's
//! (`plugins/sdk-lsp/src/`). What is left here is which binary to run and
//! how that server is configured. The decisions behind both servers are
//! [ADR 0049](../../../docs/adr/0049-typescript-native-server-first.md);
//! vtsls's traces are `docs/architecture/gm-325-typescript-lsp-semantics.md`,
//! the native server's `docs/design/GM-518-tsgo.md`.
//!
//! # Two servers, told apart by their probe
//!
//! - **The native server**: TypeScript 7's `tsc` (npm `typescript@7`, or its
//!   platform package `@typescript/typescript-<os>-<cpu>`), or the older
//!   `tsgo` of `@typescript/native-preview`, run as `--lsp --stdio`. Its
//!   probe prints `Version <major>.…` with a major of 7 or more. Its
//!   `definition` at a call through an import binding names the whole
//!   overload set, so overloads are bound through `signatureHelp`
//!   ([`OverloadDisambiguation::SignatureHelp`]). It reads settings from
//!   the sections `js/ts`, `typescript`, `javascript` and `editor`, and in a
//!   project with no tsconfig it runs automatic type acquisition (an `npm`
//!   run and a cache write) unless section `typescript` switches it off,
//!   which [`prepare`] always does.
//! - **vtsls** (`@vtsls/language-server`): wraps tsserver with its own
//!   bundled TypeScript, so it answers whatever TypeScript the project pins.
//!   Its `definition` names the bound overload, so `overload_disambiguation`
//!   stays at its default. Its probe prints a bare version.
//!
//! A probe that prints `Version` with a major below 7 is a TypeScript
//! compiler with no language server: that candidate is refused and the next
//! one is tried.
//!
//! # Resolution: managed or `PATH`, native first
//!
//! For the manifest's default `command` (`vtsls`): the managed native
//! server, `tsc` on `PATH`, `tsgo` on `PATH`, the managed vtsls, `vtsls` on
//! `PATH`, the first whose probe answers as its kind. A `command` that is a
//! path or another name is the only candidate, and its probe decides which
//! server it is. Never the indexed project's own `node_modules/.bin` and
//! never `npx`, which run with the project as cwd executes the project's
//! own package
//! ([ADR 0032](../../../docs/adr/0032-semantic-tiers-execute-no-project-code.md)).
//! A `PATH` search skips every file under the indexed root, so a project
//! `node_modules/.bin` the daemon's `PATH` happens to hold is never probed
//! or run ([`outside_root`]).
//!
//! Neither server runs the project's own `typescript` or a tsconfig
//! `plugins` package, and neither runs `npm`: vtsls's settings are pinned in
//! `plugins/typescript/plugin.toml`'s `[plugin.semantic.settings.""]`, the
//! native server's in `[plugin.semantic.settings.typescript]` and again by
//! [`prepare`].
//!
//! # Failure
//!
//! A factory that returns `Err` is reported once, at the first
//! `semanticPass`, and every later pass answers an empty, *incomplete* diff
//! without starting anything (`g_mesh_plugin_sdk::semantic::LazyEngine`).
//! Incomplete leaves the semantic tier marked missing, so installing a
//! server and restarting the daemon gets the pass.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use g_mesh_plugin_sdk::SemanticEngine;
use g_mesh_plugin_sdk_lsp::{
    self as lsp, npm_candidates_on_path, Candidate, LspBridge, ManagedNpm, NpmServer, OverloadDisambiguation,
    Resolved, SemanticConfig, ServerProfile, HOST_SCRIPT_EXTENSIONS, PROBE_BUDGET,
};

/// The language id this plugin speaks, for `didOpen` and for log lines.
const LANGUAGE: &str = "typescript";

/// The `languageId` each extension is opened under. tsserver picks a file's
/// script kind from it, not from the file name, so a `.tsx` file opened as
/// `typescript` would be parsed without JSX. `.ts`, `.mts` and `.cts` are
/// `typescript`, the bridge's default.
const LANGUAGE_IDS: [(&str, &str); 5] = [
    (".tsx", "typescriptreact"),
    (".jsx", "javascriptreact"),
    (".js", "javascript"),
    (".mjs", "javascript"),
    (".cjs", "javascript"),
];

/// How long vtsls's first question may take - the SDK's `Budgets::warm_up`.
///
/// With `useSyntaxServer = "never"` the one tsserver answers nothing until it
/// has loaded the projects of the files opened before the first question, and
/// vtsls reports no progress the bridge's readiness could wait on. GM-325
/// measured that load on excalidraw (docs/results/gm-325-ts-semantic-gaps.md,
/// section 3): 12.8-24 s without `node_modules`, 24-33 s with them, at a load
/// average of 4-5; under load 12 the pass timed out four 10 s windows, so the
/// load ran past 30 s there too. 120 s is about 3.6x the slowest measured
/// load, which leaves room for a busier machine or a larger project, and is
/// still small against the whole-project pass's 15-minute floor. It is paid
/// once per server, and only in full by a server that never answers.
const WARM_UP: Duration = Duration::from_secs(120);

/// How the bridge talks to vtsls.
pub const PROFILE: ServerProfile =
    ServerProfile { language_ids: &LANGUAGE_IDS, warm_up: Some(WARM_UP), ..ServerProfile::DEFAULT };

/// How the bridge talks to the native server: the same `languageId` table,
/// and no extra warm-up, because its first answer comes within the ordinary
/// request budget (well under a second on a 315-file project).
pub const PROFILE_NATIVE: ServerProfile =
    ServerProfile { language_ids: &LANGUAGE_IDS, warm_up: None, ..ServerProfile::DEFAULT };

/// The npm package's language-server bin, the manifest's `command`.
const SERVER_BIN: &str = "vtsls";

/// vtsls as an npm package. The server answers `--version` itself, so it is
/// its own probe.
const VTSLS: NpmServer<'static> = NpmServer { bin: SERVER_BIN, twin: same_binary };

/// vtsls as `g-mesh servers install typescript` lays it out; the server
/// answers `--version` itself.
const MANAGED_VTSLS: ManagedNpm<'static> = ManagedNpm {
    server: "vtsls",
    script: "node_modules/@vtsls/language-server/bin/vtsls.js",
    probe_script: "node_modules/@vtsls/language-server/bin/vtsls.js",
};

/// `typescript@7`'s bin on `PATH`: the native server, which answers
/// `--version` itself. A TypeScript 6 or older `tsc` answers too, and is
/// refused by [`classify`].
const TSC: NpmServer<'static> = NpmServer { bin: "tsc", twin: same_binary };

/// `@typescript/native-preview`'s bin on `PATH`.
const TSGO: NpmServer<'static> = NpmServer { bin: "tsgo", twin: same_binary };

/// The bin names whose candidates must probe as the native server.
const NATIVE_BINS: [&str; 2] = ["tsc", "tsgo"];

/// The managed native server's directory under the servers root:
/// `<root>/tsgo/<version>/node_modules/@typescript/typescript-<platform>/lib/tsc[.exe]`.
const MANAGED_NATIVE: &str = "tsgo";

/// The lowest TypeScript major that has a language server (`tsc --lsp`).
const NATIVE_MAJOR: u32 = 7;

/// The native server's argv after its command: the manifest's `args` are
/// vtsls's and are not used.
const NATIVE_ARGS: [&str; 2] = ["--lsp", "--stdio"];

/// The `engine` label of the native server's edges.
const NATIVE_ENGINE: &str = "tsgo";

/// What a failure to find any server calls the thing missing.
const WHAT: &str = "TypeScript language server (TypeScript 7 `tsc` or vtsls)";

/// How to get one, for the failure message.
const REMEDY: &str = "Install one with `g-mesh servers install typescript`, or `npm install -g typescript@7` \
                      so TypeScript 7's `tsc` is on PATH (or `npm install -g @vtsls/language-server` for vtsls); \
                      neither the project's node_modules nor npx is used: ADR 0032. Or point \
                      [plugin.semantic] command in plugins/typescript/plugin.toml at a TypeScript language \
                      server";

/// Which server a candidate turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    /// TypeScript 7's native server (`tsc --lsp`, `tsgo --lsp`).
    Native,
    /// vtsls.
    Vtsls,
}

/// The factory the plugin hands the SDK: [`engine`], built again after a
/// failed start once `g-mesh servers install` changes the managed directory
/// ([`lsp::reresolving`]).
pub fn factory() -> g_mesh_plugin_sdk::SemanticEngineFactory {
    lsp::reresolving(LANGUAGE, engine, Vec::new)
}

/// Builds the semantic engine for `root` - the
/// [`SemanticEngineFactory`](g_mesh_plugin_sdk::SemanticEngineFactory) body,
/// called on the first `semanticPass` and never before.
pub fn engine(root: &Path) -> Result<Box<dyn SemanticEngine>> {
    let mut config = SemanticConfig::from_manifest()
        .context("reading [plugin.semantic] from this plugin's manifest")?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "this plugin's manifest has no [plugin.semantic] section, so there is no language \
                 server to run - see plugins/typescript/plugin.toml"
            )
        })?;
    let server = prepare(&mut config, root)?;
    Ok(Box::new(bridge(root, config, server)))
}

/// The bridge [`engine`] returns: the resolved server under `config`, with
/// [`PROFILE`] for vtsls and [`PROFILE_NATIVE`] for the native server.
/// Constructing it starts nothing.
fn bridge(root: &Path, config: SemanticConfig, server: Server) -> LspBridge {
    let profile = match server {
        Server::Native => PROFILE_NATIVE,
        Server::Vtsls => PROFILE,
    };
    LspBridge::new(LANGUAGE, root, config).with_profile(profile)
}

/// Turns the manifest's `config` into the one the server runs with, and
/// says which server that is: the resolved command, then for vtsls the
/// manifest's own args after any the candidate needs first, and for the
/// native server [`configure_native`]. `root` is the indexed project.
fn prepare(config: &mut SemanticConfig, root: &Path) -> Result<Server> {
    let (resolved, server) = resolve(&config.command, HOST_SCRIPT_EXTENSIONS, root)?;
    let mut args = resolved.prefix_args;
    match server {
        Server::Vtsls => args.extend(config.args.iter().cloned()),
        Server::Native => {
            args.extend(NATIVE_ARGS.iter().map(|arg| arg.to_string()));
            configure_native(config);
        }
    }
    g_mesh_plugin_sdk::log_line!(
        "[{LANGUAGE}] semantic tier: {} ({}, found on {})",
        resolved.command.display(),
        resolved.version,
        resolved.origin
    );
    config.command = resolved.command;
    config.args = args;
    Ok(server)
}

/// The native server's own configuration: its `engine` label, overloads
/// bound through `signatureHelp`, and automatic type acquisition off in
/// section `typescript` whatever the manifest says, because it runs `npm`
/// against the registry and writes a cache outside the project
/// (docs/adr/0033-semantic-tiers-reach-no-network-and-write-nothing.md).
fn configure_native(config: &mut SemanticConfig) {
    config.engine = NATIVE_ENGINE.to_string();
    config.overload_disambiguation = OverloadDisambiguation::SignatureHelp;
    let section = config.settings.entry("typescript".to_string()).or_insert_with(|| serde_json::json!({}));
    match section.as_object_mut() {
        Some(object) => {
            object.insert("disableAutomaticTypeAcquisition".to_string(), serde_json::Value::Bool(true));
        }
        None => *section = serde_json::json!({ "disableAutomaticTypeAcquisition": true }),
    }
}

/// The server to run, the args it needs, the version it answered with, and
/// which server it is.
///
/// `script_extensions` is [`HOST_SCRIPT_EXTENSIONS`] in production; it is a
/// parameter so tests can exercise the Windows spellings from any host.
/// `root` is the indexed project: see [`outside_root`].
fn resolve(command: &Path, script_extensions: &[&str], root: &Path) -> Result<(Resolved, Server)> {
    let search = std::env::var_os("PATH");
    let candidates = candidates(command, script_extensions, lsp::servers_dir().as_deref())
        .into_iter()
        .filter_map(|candidate| outside_root(candidate, root, search.as_deref()))
        .collect();
    resolve_among(candidates, PROBE_BUDGET)
}

/// `candidate`, with a bare command searched for on `PATH` (`search`)
/// replaced by the absolute path of the first file found outside `root`;
/// `None` when no such file exists. Any other candidate is returned as is.
///
/// Invariant (ADR 0032): no file under the indexed project root is probed
/// or run, even when the daemon's `PATH` holds the project's own
/// `node_modules/.bin` (an `npm run` script, direnv, an IDE terminal), whose
/// `tsc` is the project's own `typescript`. So a `PATH` entry is skipped when
/// it, or the file found in it, resolves under `root`, and a relative entry
/// is always skipped: it resolves against whatever directory the server is
/// started in, which can be the project. The command becomes absolute so
/// the spawn cannot search `PATH` again and land in a skipped entry.
fn outside_root(candidate: Candidate, root: &Path, search: Option<&std::ffi::OsStr>) -> Option<Candidate> {
    if !lsp::is_bare(&candidate.command) {
        return Some(candidate);
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut name = candidate.command.clone().into_os_string();
    if candidate.command.extension().is_none() {
        name.push(std::env::consts::EXE_SUFFIX);
    }
    let found = std::env::split_paths(search?).find_map(|dir| {
        if !dir.is_absolute() {
            return None;
        }
        let file = dir.join(&name);
        if !file.is_file() {
            return None;
        }
        let under_root = |path: &Path| path.canonicalize().is_ok_and(|real| real.starts_with(&root));
        (!under_root(&dir) && !under_root(&file)).then_some(file)
    })?;
    let probe = if candidate.probe.0 == candidate.command {
        found.clone()
    } else if lsp::is_bare(&candidate.probe.0) {
        // A bare probe of another name would search `PATH` unchecked.
        return None;
    } else {
        candidate.probe.0
    };
    Some(Candidate { probe: (probe, candidate.probe.1), command: found, ..candidate })
}

/// The first of `candidates` whose probe answers within `budget` and
/// [`classify`]s as a server, refusing a [`NATIVE_BINS`] candidate that does
/// not classify as [`Server::Native`]. When none does, the error reads `no
/// usable <WHAT>: <each probe (origin): reason>. <REMEDY>`, as
/// [`lsp::resolve`]'s does.
fn resolve_among(candidates: Vec<Candidate>, budget: Duration) -> Result<(Resolved, Server)> {
    let mut failures: Vec<String> = Vec::new();
    for candidate in candidates {
        let (probe_command, probe_args) = &candidate.probe;
        let outcome = lsp::probe(probe_command, probe_args, budget).and_then(|version| {
            let server = classify(&version)?;
            if server != Server::Native && expects_native(&candidate) {
                bail!("printed {:?}, not a TypeScript {NATIVE_MAJOR} or later version", version.trim());
            }
            Ok((server, version))
        });
        match outcome {
            Ok((server, version)) => {
                return Ok((
                    Resolved {
                        command: candidate.command,
                        prefix_args: candidate.prefix_args,
                        version,
                        origin: candidate.origin,
                    },
                    server,
                ))
            }
            Err(err) => failures.push(format!("{} ({}): {err:#}", probe_command.display(), candidate.origin)),
        }
    }
    bail!("no usable {WHAT}: {}. {REMEDY}", failures.join("; "))
}

/// Which server printed `version` on `--version`: `Version <major>.…` with
/// a major of [`NATIVE_MAJOR`] or more is the native server, any other
/// `Version …` is a TypeScript compiler with no language server (an error),
/// and anything else is vtsls.
fn classify(version: &str) -> Result<Server> {
    let first = version.trim().lines().next().unwrap_or_default().trim();
    let Some(number) = first.strip_prefix("Version ") else { return Ok(Server::Vtsls) };
    match number.split('.').next().and_then(|major| major.trim().parse::<u32>().ok()) {
        Some(major) if major >= NATIVE_MAJOR => Ok(Server::Native),
        _ => bail!("printed {first:?}: TypeScript before {NATIVE_MAJOR} has no language server"),
    }
}

/// Whether `candidate` runs a `tsc` or `tsgo` binary, which must classify
/// as the native server to be used.
fn expects_native(candidate: &Candidate) -> bool {
    candidate
        .command
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| NATIVE_BINS.contains(&stem))
}

/// The spellings worth probing, in order. A path the manifest names, or a
/// bare name other than [`SERVER_BIN`], is the only one. The default bare
/// name is, in order: the managed native server
/// ([`managed_native_candidates`]), `tsc` and `tsgo` on `PATH`, the managed
/// vtsls ([`lsp::npm_managed_candidates`], run by Node), and `vtsls` on
/// `PATH` ([`npm_candidates_on_path`]). Never the indexed project's own
/// `node_modules/.bin` and never `npx`.
fn candidates(command: &Path, script_extensions: &[&str], servers: Option<&Path>) -> Vec<Candidate> {
    if !lsp::names_default_bin(command, SERVER_BIN) {
        return npm_candidates_on_path(command, &VTSLS, script_extensions);
    }
    let mut candidates = Vec::new();
    if let Some(root) = servers {
        candidates.extend(managed_native_candidates(root, native_platform()));
    }
    for native in [&TSC, &TSGO] {
        candidates.extend(npm_candidates_on_path(Path::new(native.bin), native, script_extensions));
    }
    if let Some(root) = servers {
        candidates.extend(lsp::npm_managed_candidates(root, &MANAGED_VTSLS, lsp::managed_node));
    }
    candidates.extend(npm_candidates_on_path(command, &VTSLS, script_extensions));
    candidates
}

/// The managed native servers under `root` for `platform` (an npm
/// `<os>-<cpu>` pair), newest version first: the platform package's
/// `lib/tsc`, run and probed as itself. None when `platform` is `None` (a
/// host npm publishes no native package for) or nothing is installed.
fn managed_native_candidates(root: &Path, platform: Option<&str>) -> Vec<Candidate> {
    let Some(platform) = platform else { return Vec::new() };
    let file = format!("tsc{}", std::env::consts::EXE_SUFFIX);
    lsp::managed_versions(root, MANAGED_NATIVE)
        .into_iter()
        .map(|version| {
            version
                .join("node_modules")
                .join("@typescript")
                .join(format!("typescript-{platform}"))
                .join("lib")
                .join(&file)
        })
        .filter(|binary| binary.is_file())
        .map(|binary| Candidate {
            probe: (binary.clone(), Vec::new()),
            command: binary,
            prefix_args: Vec::new(),
            origin: lsp::MANAGED_ORIGIN,
        })
        .collect()
}

/// This host's npm `<os>-<cpu>` pair, as `@typescript/typescript-<os>-<cpu>`
/// is named; `None` for a host with no such package.
fn native_platform() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "arm") => "linux-arm",
        ("windows", "x86_64") => "win32-x64",
        ("windows", "aarch64") => "win32-arm64",
        _ => return None,
    })
}

/// A server's probe path: the server itself, which answers `--version`.
fn same_binary(command: &Path) -> PathBuf {
    command.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use g_mesh_plugin_sdk_lsp::{OverloadDisambiguation, ServerReadiness, WINDOWS_SCRIPT_EXTENSIONS};

    const MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml");

    fn manifest() -> toml::Value {
        let text = std::fs::read_to_string(MANIFEST).expect("plugins/typescript/plugin.toml is readable");
        toml::from_str(&text).expect("plugins/typescript/plugin.toml parses")
    }

    /// A bare `vtsls` is `PATH` only - the native `tsc` and `tsgo` first,
    /// then `vtsls` - each spelled bare and then with every script extension:
    /// no project `node_modules/.bin`, no `npx`. Every candidate is probed as
    /// itself, with no args of its own.
    #[test]
    fn a_bare_vtsls_is_path_only_in_every_spelling() {
        let candidates = candidates(Path::new(SERVER_BIN), &WINDOWS_SCRIPT_EXTENSIONS, None);
        let spelled: Vec<(&str, PathBuf)> =
            candidates.iter().map(|candidate| (candidate.origin, candidate.command.clone())).collect();
        assert_eq!(
            spelled,
            vec![
                ("PATH", PathBuf::from("tsc")),
                ("PATH", PathBuf::from("tsc.cmd")),
                ("PATH", PathBuf::from("tsgo")),
                ("PATH", PathBuf::from("tsgo.cmd")),
                ("PATH", PathBuf::from("vtsls")),
                ("PATH", PathBuf::from("vtsls.cmd")),
            ],
            "{candidates:#?}"
        );
        for candidate in &candidates {
            let (probe, probe_args) = &candidate.probe;
            assert!(candidate.prefix_args.is_empty(), "{candidate:#?}");
            assert_eq!(probe, &candidate.command, "each server is its own probe: {candidate:#?}");
            assert!(probe_args.is_empty(), "{candidate:#?}");
        }
    }

    /// Nothing usable says which server is missing, how to install it
    /// (`typescript@7` first), and where to point the plugin instead.
    #[test]
    fn nothing_usable_names_the_servers_and_the_remedy() {
        let err = resolve(Path::new("/nonexistent/vtsls"), HOST_SCRIPT_EXTENSIONS, Path::new("/nonexistent"))
            .expect_err("must not resolve");
        let message = format!("{err:#}");
        assert!(message.contains("no usable TypeScript language server"), "{message}");
        assert!(message.contains("npm install -g typescript@7"), "{message}");
        assert!(message.contains("npm install -g @vtsls/language-server"), "{message}");
        assert!(message.contains("plugins/typescript/plugin.toml"), "{message}");
    }

    /// The shipped manifest's semantic section and capabilities, which this
    /// module reads at run time and nothing reads at build time.
    #[test]
    fn the_shipped_manifest_configures_vtsls() {
        let config = SemanticConfig::from_manifest_at(Path::new(MANIFEST))
            .expect("plugins/typescript/plugin.toml parses")
            .expect("and declares a [plugin.semantic] section");
        assert_eq!(config.command, PathBuf::from(SERVER_BIN), "a bare name, so PATH is tried first");
        assert_eq!(config.args, vec!["--stdio"]);
        assert_eq!(config.engine, "vtsls");
        assert_eq!(config.readiness, ServerReadiness::OnDemand);
        assert!(config.implementation_kinds.is_empty(), "{:?}", config.implementation_kinds);
        assert_eq!(config.overload_disambiguation, OverloadDisambiguation::None);
        assert_eq!(
            config.settings,
            std::collections::BTreeMap::from([
                (
                    String::new(),
                    serde_json::json!({
                        "typescript": {
                            "tsserver": { "useSyntaxServer": "never" },
                            "disableAutomaticTypeAcquisition": true,
                        },
                        "vtsls": { "autoUseWorkspaceTsdk": false },
                    })
                ),
                ("typescript".to_string(), serde_json::json!({ "disableAutomaticTypeAcquisition": true })),
            ]),
            "exactly these settings: no tsdk, plugin path, global plugin or node path may be added"
        );

        let parsed = manifest();
        assert!(
            parsed["plugin"]["semantic"].get("overload_disambiguation").is_none(),
            "left at its default: vtsls names the bound overload"
        );
        let capabilities = &parsed["plugin"]["capabilities"];
        assert_eq!(capabilities["semantic_pass"].as_bool(), Some(true));
        assert_eq!(capabilities["semantic_sweep"].as_bool(), Some(true));
        assert_eq!(capabilities["receiver_calls"].as_str(), Some("resolved"));
        assert_eq!(capabilities["receiver_calls_structural"].as_str(), Some("unresolved"));
    }

    /// Each extension opens under the `languageId` tsserver parses it by;
    /// `.ts`, `.mts` and `.cts` match no pair and take the bridge's language.
    #[test]
    fn each_extension_has_the_language_id_tsserver_parses_it_by() {
        let id = |file: &str| {
            LANGUAGE_IDS
                .iter()
                .find(|(extension, _)| file.ends_with(extension))
                .map_or(LANGUAGE, |(_, id)| id)
        };
        let ids: Vec<(&str, &str)> = ["a.tsx", "a.jsx", "a.js", "a.mjs", "a.cjs", "a.ts", "a.mts", "a.cts"]
            .into_iter()
            .map(|file| (file, id(file)))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("a.tsx", "typescriptreact"),
                ("a.jsx", "javascriptreact"),
                ("a.js", "javascript"),
                ("a.mjs", "javascript"),
                ("a.cjs", "javascript"),
                ("a.ts", "typescript"),
                ("a.mts", "typescript"),
                ("a.cts", "typescript"),
            ]
        );
    }

    /// vtsls's first question gets a two-minute warm-up, and the bridge
    /// `engine` returns carries it, with the extension-to-`languageId` table.
    ///
    /// Control: drop `.with_profile(PROFILE)` from `bridge`.
    #[test]
    fn the_engine_gives_vtsls_a_two_minute_warm_up() {
        assert_eq!(WARM_UP, Duration::from_secs(120));
        let bridge = bridge(&std::env::temp_dir(), SemanticConfig::new("vtsls"), Server::Vtsls);
        let profile = bridge.profile();
        assert_eq!(profile.warm_up, Some(WARM_UP), "{profile:?}");
        assert_eq!(profile.language_ids, &LANGUAGE_IDS, "{profile:?}");
    }
}

#[cfg(test)]
mod managed_tests;
#[cfg(test)]
mod native_tests;
