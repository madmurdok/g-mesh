//! Where a language's server is found, and how that is worded. Probes that
//! depend on this machine's `PATH` or rustup are run against a controlled
//! environment by `core/tests/it/cli_servers.rs`; here, only what a managed
//! directory under a temp root decides, which no `PATH` can change.

use std::cmp::Ordering;

use super::*;

const PINS: Pins =
    Pins { pyright: "1.1.414", vtsls: "0.3.0", ts_native: "7.1.2", rust_analyzer: "2026-12-14" };

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
}

fn managed_node(root: &Path, version: &str) {
    touch(&root.join("node").join(version).join("bin").join(exe("node")));
}

fn pyright_script(root: &Path, version: &str) -> PathBuf {
    let script = root.join("pyright").join(version).join(PYRIGHT_LAYOUT.script);
    touch(&script);
    script
}

fn quick(root: &Path, language: Language, pins: Option<&Pins>) -> Presence {
    presence(root, language, Probe::Quick, pins)
}

// ---------------------------------------------------------------------------
// Version ordering

/// *Control:* compare version names as text -> `22.9.0` sorts after `22.24.0`
/// and the first assertion fails.
#[test]
fn versions_compare_by_number_not_by_text() {
    assert_eq!(compare_versions("22.9.0", "22.24.0"), Ordering::Less);
    assert_eq!(compare_versions("22.24.0", "22.9.0"), Ordering::Greater);
    assert_eq!(compare_versions("1.10.0", "1.9.0"), Ordering::Greater);
    assert_eq!(compare_versions("2026-12-9", "2026-12-14"), Ordering::Less, "dated releases too");
    assert_eq!(compare_versions("1.2", "1.2.1"), Ordering::Less, "a shorter name is older");
    assert_eq!(compare_versions("1.2.3", "1.2.3"), Ordering::Equal);
    assert_eq!(compare_versions("1.2.3", "1.2.x"), Ordering::Less, "a number sorts before text");
}

#[test]
fn installed_versions_are_oldest_first_and_skip_dot_directories_and_files() {
    let server = tempfile::tempdir().unwrap();
    for version in ["22.24.0", "22.9.0", "4.0.0", ".staging-1"] {
        fs::create_dir_all(server.path().join(version)).unwrap();
    }
    fs::write(server.path().join("stray-file"), "").unwrap();

    assert_eq!(installed_versions(server.path()), vec!["4.0.0", "22.9.0", "22.24.0"]);
    assert!(installed_versions(&server.path().join("absent")).is_empty());
}

// ---------------------------------------------------------------------------
// Managed servers

#[test]
fn a_managed_pyright_at_the_pin_is_current() {
    let root = tempfile::tempdir().unwrap();
    let script = pyright_script(root.path(), "1.1.414");
    managed_node(root.path(), "22.24.0");

    let found = quick(root.path(), Language::Python, Some(&PINS));

    assert_eq!(
        found.found,
        Found::Managed { version: "1.1.414".into(), current: Some(true), path: script.clone() }
    );
    assert!(found.usable());
    assert_eq!(
        found.install_line(Some(true)),
        format!("python: plugin ok, semantic tier: pyright 1.1.414 (g-mesh managed, {})", script.display())
    );
}

#[test]
fn a_stale_managed_server_still_counts_and_says_the_pin_is_newer() {
    let root = tempfile::tempdir().unwrap();
    pyright_script(root.path(), "1.0.0");
    managed_node(root.path(), "22.24.0");

    let found = quick(root.path(), Language::Python, Some(&PINS));

    match &found.found {
        Found::Managed { version, current, .. } => {
            assert_eq!(version, "1.0.0");
            assert_eq!(*current, Some(false));
        }
        other => panic!("{other:?}"),
    }
    assert!(found.usable(), "an older version still runs: the plugins take any version directory");
    let line = found.describe();
    assert!(line.contains("the pin is newer: run g-mesh servers install python"), "{line}");
}

/// The pinned directory wins over a newer unpinned one; with no pins given,
/// the newest by number does.
#[test]
fn the_pinned_version_wins_and_without_pins_the_newest_by_number() {
    let root = tempfile::tempdir().unwrap();
    pyright_script(root.path(), "1.9.0");
    pyright_script(root.path(), "1.10.0");
    pyright_script(root.path(), "1.1.414");
    managed_node(root.path(), "22.24.0");

    let pinned = quick(root.path(), Language::Python, Some(&PINS));
    assert!(
        matches!(&pinned.found, Found::Managed { version, current: Some(true), .. } if version == "1.1.414")
    );

    let unpinned = quick(root.path(), Language::Python, None);
    assert!(
        matches!(&unpinned.found, Found::Managed { version, current: None, .. } if version == "1.10.0"),
        "{:?}",
        unpinned.found
    );
}

#[test]
fn a_version_directory_without_the_script_is_not_a_server() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("pyright/9.9.9/node_modules")).unwrap();
    pyright_script(root.path(), "1.1.414");
    managed_node(root.path(), "22.24.0");

    let found = quick(root.path(), Language::Python, None);

    assert!(
        matches!(&found.found, Found::Managed { version, .. } if version == "1.1.414"),
        "{:?}",
        found.found
    );
}

#[test]
fn a_managed_vtsls_and_a_managed_rust_analyzer_are_found_in_their_layouts() {
    let root = tempfile::tempdir().unwrap();
    touch(&root.path().join("vtsls/0.3.0").join(VTSLS_LAYOUT.script));
    managed_node(root.path(), "22.24.0");
    let ra = root.path().join("rust-analyzer/2026-12-14/bin").join(exe("rust-analyzer"));
    touch(&ra);

    let ts = quick(root.path(), Language::Typescript, Some(&PINS));
    assert!(matches!(&ts.found, Found::Managed { current: Some(true), .. }), "{:?}", ts.found);

    // The managed copy is checked before rustup and `PATH`, so this holds
    // whatever this machine has installed.
    for probe in [Probe::Quick, Probe::Full] {
        let rust = presence(root.path(), Language::Rust, probe, Some(&PINS));
        assert_eq!(
            rust.found,
            Found::Managed { version: "2026-12-14".into(), current: Some(true), path: ra.clone() },
            "{probe:?}"
        );
    }
}

#[test]
fn any_managed_node_is_a_node_whatever_its_version() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(any_managed_node(root.path()), None);
    managed_node(root.path(), "22.9.0");
    managed_node(root.path(), "22.24.0");
    let found = any_managed_node(root.path()).unwrap();
    assert!(found.to_string_lossy().contains("22.24.0"), "the newest by number: {}", found.display());
}

// ---------------------------------------------------------------------------
// Wording

fn missing(language: Language, server: &'static str, no_node: bool) -> Presence {
    Presence { language, server, found: Found::Missing { no_node }, version: None }
}

#[test]
fn a_missing_server_names_the_command_that_installs_it() {
    let python = missing(Language::Python, "pyright", false);
    assert!(!python.usable());
    assert_eq!(python.describe(), "MISSING - run g-mesh servers install python");
    assert_eq!(
        python.install_line(Some(true)),
        "python: plugin ok, semantic tier MISSING - run g-mesh servers install python"
    );
    assert_eq!(missing(Language::Typescript, "vtsls", false).fix(), "run g-mesh servers install typescript");
    assert_eq!(missing(Language::Rust, "rust-analyzer", false).fix(), "run g-mesh servers install rust");
}

#[test]
fn a_missing_node_is_named_in_the_missing_line() {
    let line = missing(Language::Python, "pyright", true).describe();
    assert!(line.starts_with("MISSING (no Node 18 or newer for pyright)"), "{line}");
    assert!(line.ends_with("run g-mesh servers install python"), "{line}");
}

#[test]
fn go_is_never_installed_by_g_mesh_and_says_so() {
    let go = missing(Language::Go, "go", false);
    assert_eq!(go.fix(), "install Go (https://go.dev/dl/)");
    assert!(go.install_line(Some(true)).contains("MISSING - install Go"));
}

#[test]
fn the_plugin_part_of_the_line_says_whether_the_plugin_is_there() {
    let python = missing(Language::Python, "pyright", false);
    assert!(python
        .install_line(Some(false))
        .starts_with("python: no plugin (g-mesh plugins install python), "));
    assert!(python.install_line(None).starts_with("python: plugin unknown, "));
}

#[test]
fn a_version_the_server_printed_is_not_said_twice() {
    let found = |version: &str| Presence {
        language: Language::Rust,
        server: "rust-analyzer",
        found: Found::Path { path: PathBuf::from("/bin/rust-analyzer") },
        version: Some(version.to_string()),
    };
    assert_eq!(
        found("rust-analyzer 1.2.3 (abc)").describe(),
        "rust-analyzer 1.2.3 (abc) (PATH, /bin/rust-analyzer)"
    );
    assert_eq!(found("1.2.3").describe(), "rust-analyzer 1.2.3 (PATH, /bin/rust-analyzer)");
}

// ---------------------------------------------------------------------------
// Languages

#[test]
fn manifest_ids_map_to_languages_and_unknown_ones_to_none() {
    assert_eq!(Language::from_id("python"), Some(Language::Python));
    assert_eq!(Language::from_id("javascript"), Some(Language::Typescript));
    assert_eq!(Language::from_id("typescript"), Some(Language::Typescript));
    assert_eq!(Language::from_id("klingon"), None);
    for language in Language::ALL {
        assert_eq!(Language::from_id(language.name()), Some(language));
    }
}

#[test]
fn ids_with_no_known_server_are_never_reported_missing() {
    assert_eq!(missing_quick(["klingon".to_string(), "toylang".to_string()]), (Vec::new(), Vec::new()));
}

// ---------------------------------------------------------------------------
// TypeScript's native server (GM-518)

/// The native server's binary in a managed `tsgo/<version>` directory.
fn native_binary(root: &Path, version: &str) -> PathBuf {
    let binary = root.join("tsgo").join(version).join(ts_native_layout());
    touch(&binary);
    binary
}

/// **GM-518.** A managed native server is found in its layout, labelled
/// `tsgo`, current at the pin and stale below it, and the newest of two
/// versions wins without pins.
///
/// Control: `typescript_presence` skips `managed_version` for `tsgo` (the
/// answer is the vtsls one, which is `missing` or from `PATH`).
#[test]
fn a_managed_native_server_is_found_in_its_layout() {
    if ts_native_platform().is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let binary = native_binary(root.path(), "7.1.2");

    let found = quick(root.path(), Language::Typescript, Some(&PINS));
    assert_eq!(found.server, "tsgo");
    assert_eq!(
        found.found,
        Found::Managed { version: "7.1.2".into(), current: Some(true), path: binary.clone() }
    );

    let stale = tempfile::tempdir().unwrap();
    native_binary(stale.path(), "7.0.0");
    native_binary(stale.path(), "7.0.9");
    let found = quick(stale.path(), Language::Typescript, Some(&PINS));
    assert!(
        matches!(&found.found, Found::Managed { version, current: Some(false), .. } if version == "7.0.9"),
        "{:?}",
        found.found
    );
    let found = quick(stale.path(), Language::Typescript, None);
    assert!(matches!(&found.found, Found::Managed { version, current: None, .. } if version == "7.0.9"));
}

/// **GM-518, order.** With both managed, the native server is the one
/// reported: the plugin tries it first. Neither `PATH` nor the order of
/// creation can change that, because managed copies are checked before `PATH`.
///
/// Control: in `typescript_presence`, return `npm_presence(... VTSLS_LAYOUT ...)`
/// first (move it to the top).
#[test]
fn a_managed_native_server_is_reported_ahead_of_a_managed_vtsls() {
    if ts_native_platform().is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    touch(&root.path().join("vtsls/0.3.0").join(VTSLS_LAYOUT.script));
    managed_node(root.path(), "22.24.0");
    native_binary(root.path(), "7.1.2");

    for probe in [Probe::Quick, Probe::Full] {
        let found = presence(root.path(), Language::Typescript, probe, Some(&PINS));
        assert_eq!(found.server, "tsgo", "{probe:?}: {:?}", found.found);
        assert!(matches!(&found.found, Found::Managed { .. }), "{probe:?}");
    }
}

/// A `tsc --version` line is the native port from major 7 on; the
/// TypeScript 5 and 6 compilers have no language server.
///
/// Control: `is_native_tsc_version` accepts every line.
#[test]
fn only_a_tsc_of_version_7_or_later_counts_as_the_native_server() {
    for (line, expected) in [
        ("Version 7.1.2", true),
        ("Version 7.0.0-dev.20260601.1", true),
        ("Version 10.0.0", true),
        ("7.1.2", true),
        ("Version 6.0.2", false),
        ("Version 5.9.3", false),
        ("Version x", false),
        ("", false),
        ("tsc 7.1.2", false),
    ] {
        assert_eq!(is_native_tsc_version(line), expected, "{line:?}");
    }
}
