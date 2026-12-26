//! Choosing between TypeScript 7's native server and vtsls: what a version
//! line means, which candidate wins, what the native server is started with,
//! and which `PATH` entries are never searched. Built on fake servers that
//! only answer `--version`, under a scratch directory; no real server is
//! needed and the process environment is never touched.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "g-mesh-typescript-native-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

/// An executable `dir/name` that prints `version` and exits; its own
/// invocation is appended to `dir/name.ran`.
#[cfg(unix)]
fn fake(dir: &Path, name: &str, version: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let ran = dir.join(format!("{name}.ran"));
    std::fs::write(&path, format!("#!/bin/sh\necho ran >> '{}'\necho '{version}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn candidate(command: &Path) -> Candidate {
    Candidate {
        probe: (command.to_path_buf(), Vec::new()),
        command: command.to_path_buf(),
        prefix_args: Vec::new(),
        origin: "PATH",
    }
}

fn kind(result: &Result<Server>) -> &'static str {
    match result {
        Ok(Server::Native) => "native",
        Ok(Server::Vtsls) => "vtsls",
        Err(_) => "refused",
    }
}

/// **GM-518, classification.** `Version N.…` with N at least 7 is the native
/// server; an older `Version` is refused (a compiler with no language
/// server); anything else is vtsls; only the first line counts.
///
/// Control: `classify` accepts every `Version …` as native (`Version 5.9.3`
/// is no longer refused).
#[test]
fn a_version_line_is_classified_by_its_major() {
    for (output, expected) in [
        ("Version 7.0.1", "native"),
        ("Version 7.1.2\n", "native"),
        ("Version 7.0.0-dev.20260601.1", "native"),
        ("Version 10.0.0", "native"),
        ("Version 7.0.0\nVersion 5.9.3", "native"),
        ("Version 5.9.3", "refused"),
        ("Version 6.0.0", "refused"),
        ("Version x", "refused"),
        ("0.3.0", "vtsls"),
        ("0.3.0\nVersion 5.9.3", "vtsls"),
        ("", "vtsls"),
    ] {
        assert_eq!(kind(&classify(output)), expected, "{output:?}");
    }
    let refusal = format!("{:#}", classify("Version 5.9.3").unwrap_err());
    assert!(refusal.contains("TypeScript before 7 has no language server"), "{refusal}");
}

/// **GM-518, fall-through.** A TypeScript 5 `tsc` answers `--version` and is
/// refused; the next candidate (vtsls) is the one that runs. A TypeScript 7
/// `tsc` ahead of it is used.
///
/// Control: as above, `classify` accepting `Version 5.9.3` makes the `tsc`
/// win here.
#[cfg(unix)]
#[test]
fn a_typescript_5_tsc_is_refused_and_the_next_candidate_answers() {
    let scratch = Scratch::new();
    let tsc5 = fake(&scratch.0.join("old"), "tsc", "Version 5.9.3");
    let vtsls = fake(&scratch.0.join("v"), "vtsls", "0.3.0");

    let (resolved, server) =
        resolve_among(vec![candidate(&tsc5), candidate(&vtsls)], PROBE_BUDGET).expect("vtsls answers");
    assert_eq!(server, Server::Vtsls);
    assert_eq!(resolved.command, vtsls);
    assert!(scratch.0.join("old/tsc.ran").exists(), "the TypeScript 5 tsc was probed, then passed over");

    let tsc7 = fake(&scratch.0.join("new"), "tsc", "Version 7.0.1");
    let (resolved, server) =
        resolve_among(vec![candidate(&tsc7), candidate(&vtsls)], PROBE_BUDGET).expect("tsc 7 answers");
    assert_eq!((server, resolved.command), (Server::Native, tsc7));
    let probes = std::fs::read_to_string(scratch.0.join("v/vtsls.ran")).unwrap().lines().count();
    assert_eq!(probes, 1, "vtsls was probed by the first resolution only, never behind a working tsc 7");
}

/// A `tsc` or `tsgo` that does not print a TypeScript 7 version is refused
/// even when it prints something that looks like vtsls; with nothing else
/// the error names the servers, what each said, and the remedy.
#[cfg(unix)]
#[test]
fn a_tsgo_that_prints_no_typescript_7_version_is_refused_with_the_remedy() {
    let scratch = Scratch::new();
    let tsgo = fake(&scratch.0, "tsgo", "0.3.0");
    let tsc5 = fake(&scratch.0.join("old"), "tsc", "Version 5.9.3");

    let error = resolve_among(vec![candidate(&tsc5), candidate(&tsgo)], PROBE_BUDGET).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.starts_with("no usable TypeScript language server"), "{message}");
    assert!(message.contains("not a TypeScript 7 or later version"), "{message}");
    assert!(message.contains("TypeScript before 7 has no language server"), "{message}");
    assert!(message.contains("npm install -g typescript@7"), "{message}");
}

/// **GM-518, `prepare`, native.** TypeScript 7's `tsc` becomes the server,
/// started as `--lsp --stdio` (the manifest's `--stdio` is vtsls's and is
/// dropped), labelled `tsgo`, binding overloads through `signatureHelp`,
/// with automatic type acquisition off in section `typescript`.
///
/// Control: in `prepare`, leave `config.overload_disambiguation` as the
/// manifest has it (the `configure_native` call removed).
#[cfg(unix)]
#[test]
fn a_native_server_is_started_with_lsp_stdio_and_its_own_configuration() {
    let scratch = Scratch::new();
    let tsc = fake(&scratch.0.join("bin"), "tsc", "Version 7.0.1");
    let mut config = SemanticConfig::new(&tsc);
    config.args = vec!["--stdio".to_string()];
    config.engine = "vtsls".to_string();

    let server = prepare(&mut config, &scratch.0.join("project")).expect("the native server resolves");

    assert_eq!(server, Server::Native);
    assert_eq!(config.command, tsc);
    assert_eq!(config.args, vec!["--lsp", "--stdio"]);
    assert_eq!(config.engine, "tsgo");
    assert_eq!(config.overload_disambiguation, OverloadDisambiguation::SignatureHelp);
    assert_eq!(config.settings["typescript"], serde_json::json!({ "disableAutomaticTypeAcquisition": true }));
}

/// **GM-518, `prepare`, vtsls.** A vtsls resolves with the manifest's own
/// args, engine, disambiguation and settings, none of them touched.
#[cfg(unix)]
#[test]
fn a_vtsls_keeps_the_manifest_configuration() {
    let scratch = Scratch::new();
    let vtsls = fake(&scratch.0.join("bin"), "vtsls", "0.3.0");
    let mut config = SemanticConfig::new(&vtsls);
    config.args = vec!["--stdio".to_string()];
    config.engine = "vtsls".to_string();

    let server = prepare(&mut config, &scratch.0.join("project")).expect("vtsls resolves");

    assert_eq!(server, Server::Vtsls);
    assert_eq!(config.args, vec!["--stdio"]);
    assert_eq!(config.engine, "vtsls");
    assert_eq!(config.overload_disambiguation, OverloadDisambiguation::None);
    assert!(!config.settings.contains_key("typescript"), "{:?}", config.settings);
}

/// **GM-518, ATA off.** The `typescript` settings section carries
/// `disableAutomaticTypeAcquisition = true` whatever the manifest holds
/// there: nothing, other keys (kept), a value that is not an object
/// (replaced), or `false`.
///
/// Control: drop the `settings.entry("typescript")` insertion in
/// `configure_native` (and the `typescript` section of `plugin.toml`).
#[test]
fn the_native_server_gets_automatic_type_acquisition_off_whatever_the_manifest_holds() {
    let on = serde_json::json!(true);
    for (case, held, expected) in [
        ("missing", None, serde_json::json!({ "disableAutomaticTypeAcquisition": true })),
        (
            "other keys",
            Some(serde_json::json!({ "tsserver": { "log": "off" } })),
            serde_json::json!({ "tsserver": { "log": "off" }, "disableAutomaticTypeAcquisition": true }),
        ),
        (
            "not an object",
            Some(serde_json::json!("on")),
            serde_json::json!({ "disableAutomaticTypeAcquisition": true }),
        ),
        (
            "set to false",
            Some(serde_json::json!({ "disableAutomaticTypeAcquisition": false })),
            serde_json::json!({ "disableAutomaticTypeAcquisition": true }),
        ),
    ] {
        let mut config = SemanticConfig::new("tsc");
        if let Some(held) = held {
            config.settings.insert("typescript".to_string(), held);
        }
        configure_native(&mut config);
        assert_eq!(config.settings["typescript"], expected, "{case}");
        assert_eq!(config.settings["typescript"]["disableAutomaticTypeAcquisition"], on, "{case}");
        assert_eq!(config.engine, "tsgo", "{case}");
        assert_eq!(config.overload_disambiguation, OverloadDisambiguation::SignatureHelp, "{case}");
    }
}

/// The native server runs with no extra warm-up; vtsls keeps its two
/// minutes (`tests::the_engine_gives_vtsls_a_two_minute_warm_up`).
///
/// Control: `bridge` hands `PROFILE` to the native server too.
#[test]
fn the_native_server_gets_no_warm_up() {
    let bridge = bridge(&std::env::temp_dir(), SemanticConfig::new("tsc"), Server::Native);
    let profile = bridge.profile();
    assert_eq!(profile.warm_up, None, "{profile:?}");
    assert_eq!(profile.language_ids, &LANGUAGE_IDS, "{profile:?}");
}

/// A host's package, laid out as `g-mesh servers install typescript` lays it
/// out.
fn managed_native(root: &Path, version: &str, platform: &str) -> PathBuf {
    let binary = root
        .join("tsgo")
        .join(version)
        .join("node_modules/@typescript")
        .join(format!("typescript-{platform}"))
        .join("lib")
        .join(format!("tsc{}", std::env::consts::EXE_SUFFIX));
    touch(&binary);
    binary
}

/// **GM-518, the managed native candidate.** Found in the install layout for
/// this platform only, newest version first, run and probed as itself with no
/// prefix args; a directory with no `lib/tsc`, another platform's package, a
/// dot-named staging directory and a host with no package give nothing.
///
/// Control: `managed_native_candidates` ignores `platform` in the path (a
/// fixed `typescript-darwin-arm64`), or sorts oldest first.
#[test]
fn the_managed_native_server_is_found_in_the_install_layout_newest_first() {
    let root = Scratch::new();
    let old = managed_native(&root.0, "7.0.0", "linux-x64");
    let new = managed_native(&root.0, "7.10.0", "linux-x64");
    managed_native(&root.0, "7.20.0", "darwin-arm64");
    std::fs::create_dir_all(root.0.join("tsgo/7.30.0/node_modules")).unwrap();
    managed_native(&root.0, ".staging-1", "linux-x64");

    let found = managed_native_candidates(&root.0, Some("linux-x64"));

    assert_eq!(
        found.iter().map(|candidate| candidate.command.clone()).collect::<Vec<_>>(),
        vec![new.clone(), old]
    );
    assert!(found
        .iter()
        .all(|candidate| candidate.prefix_args.is_empty() && candidate.origin == lsp::MANAGED_ORIGIN));
    assert!(found.iter().all(|candidate| candidate.probe == (candidate.command.clone(), Vec::new())));
    assert!(managed_native_candidates(&root.0, Some("win32-arm64")).is_empty());
    assert!(managed_native_candidates(&root.0, None).is_empty());
    assert!(managed_native_candidates(&root.0.join("nowhere"), Some("linux-x64")).is_empty());
}

/// **GM-518, candidate order.** For the default name: the managed native
/// server, `tsc` on `PATH`, `tsgo` on `PATH`, the managed vtsls, `vtsls` on
/// `PATH`. A managed native server is only expected on a host with a native
/// package.
///
/// Control: move the `managed_native_candidates` extension after the `PATH`
/// loop (managed native no longer first).
#[cfg(unix)]
#[test]
fn the_default_candidates_come_in_the_documented_order() {
    let Some(platform) = native_platform() else { return };
    let root = Scratch::new();
    managed_native(&root.0, "7.0.0", platform);
    touch(&root.0.join("vtsls/1.0.0/node_modules/@vtsls/language-server/bin/vtsls.js"));
    touch(&root.0.join("node/22.24.0/bin/node"));

    let mut order: Vec<&str> = Vec::new();
    for candidate in candidates(Path::new(SERVER_BIN), &[], Some(&root.0)) {
        let stem =
            candidate.command.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default().to_string();
        let label = match (stem.as_str(), candidate.origin == lsp::MANAGED_ORIGIN) {
            ("tsc", true) => "managed native",
            ("tsc", false) => "tsc",
            ("tsgo", _) => "tsgo",
            ("node", true) => "managed vtsls",
            ("vtsls", _) => "vtsls",
            other => panic!("an unexpected candidate {other:?}"),
        };
        if order.last() != Some(&label) {
            order.push(label);
        }
    }
    assert_eq!(order, vec!["managed native", "tsc", "tsgo", "managed vtsls", "vtsls"]);
}

/// A bare `PATH` candidate named `name`.
fn bare(name: &str) -> Candidate {
    candidate(Path::new(name))
}

fn search(dirs: &[&Path]) -> std::ffi::OsString {
    std::env::join_paths(dirs).unwrap()
}

/// **GM-518, `outside_root`.** A `PATH` entry under the indexed root is never
/// searched: a `tsc` found only there leaves no candidate.
///
/// Control: `outside_root` returns `Some(candidate)` unchanged.
#[cfg(unix)]
#[test]
fn a_tsc_found_only_under_the_indexed_root_is_not_a_candidate() {
    let scratch = Scratch::new();
    let root = scratch.0.join("project");
    let project_bin = root.join("node_modules/.bin");
    fake(&project_bin, "tsc", "Version 7.0.1");

    let found = outside_root(bare("tsc"), &root, Some(&search(&[&project_bin])));

    assert!(found.is_none(), "{found:?}");
    assert!(!project_bin.join("tsc.ran").exists());
}

/// A later `PATH` entry outside the root still wins, as an absolute path the
/// spawn cannot re-search; the probe is that file too.
///
/// Control: `outside_root` stops at the first existing file (drop the
/// `under_root` test).
#[cfg(unix)]
#[test]
fn a_later_path_entry_outside_the_root_still_wins_as_an_absolute_command() {
    let scratch = Scratch::new();
    let root = scratch.0.join("project");
    let project_bin = root.join("node_modules/.bin");
    fake(&project_bin, "tsc", "Version 5.9.3");
    let outside = scratch.0.join("global");
    let global = fake(&outside, "tsc", "Version 7.0.1");

    let found =
        outside_root(bare("tsc"), &root, Some(&search(&[&project_bin, &outside]))).expect("the global one");

    assert_eq!(found.command, global);
    assert_eq!(found.probe, (global, Vec::new()));
}

/// A file reached through a directory outside the root whose symlink target
/// lies under the root is skipped; so is a root given through a symlink.
///
/// Control: test only the directory with `under_root`, not the file.
#[cfg(unix)]
#[test]
fn a_symlink_into_the_root_is_skipped() {
    let scratch = Scratch::new();
    let root = scratch.0.join("project");
    let real = fake(&root.join("node_modules/.bin"), "tsc", "Version 7.0.1");
    let outside = scratch.0.join("global");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&real, outside.join("tsc")).unwrap();

    assert!(outside_root(bare("tsc"), &root, Some(&search(&[&outside]))).is_none());

    let alias = scratch.0.join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert!(outside_root(bare("tsc"), &alias, Some(&search(&[&root.join("node_modules/.bin")]))).is_none());
}

/// A relative `PATH` entry resolves against whatever directory the server
/// is started in, so it is never searched: `Cargo.toml` exists in `.`, the
/// directory this test runs in.
///
/// Control: drop the `dir.is_absolute()` test in `outside_root`.
#[test]
fn a_relative_path_entry_is_never_searched() {
    let scratch = Scratch::new();
    assert!(Path::new("Cargo.toml").is_file(), "sanity: tests run in the package directory");
    let found = outside_root(bare("Cargo.toml"), &scratch.0, Some(std::ffi::OsStr::new(".")));
    assert!(found.is_none(), "{found:?}");
    assert!(outside_root(bare("tsc"), &scratch.0, None).is_none(), "no PATH, no candidate");
}

/// A candidate that is not a bare name - the managed directory's, or a path
/// the manifest names - is returned as it is, under the root or not.
///
/// Control: `outside_root` applies the search to every candidate.
#[test]
fn a_candidate_that_is_a_path_is_left_alone() {
    let scratch = Scratch::new();
    let inside = candidate(&scratch.0.join("project/tsc"));
    assert_eq!(outside_root(inside.clone(), &scratch.0.join("project"), None), Some(inside));
}
