//! `scripts/test-plugin-spawns.sh observe` wraps the binary of every plugin
//! `build-targets.sh --plugins` lists and writes each map row's plugins in
//! that list's order, cargo plugins first.
//!
//! The script runs for real in a scratch checkout with a stand-in `cargo`
//! whose `nextest run` starts the plugin binaries as one core test would, so
//! no build is paid for. Bash and python3 only, so Unix only.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The plugin list of build-targets.sh as it stands in `PLUGINS=( ... )`.
const PLUGIN_LIST: &str =
    "PLUGINS=(\n\ttypescript:cargo:bundled\n\tgo:go:bundled\n\trust:cargo:bundled\n\tpython:cargo:bundled\n\tgdscript:cargo:optional\n)\n";

/// The bundled plugins with an optional, cargo-built plugin `foo`.
const WITH_FOO: &str =
    "PLUGINS=(\n\ttypescript:cargo:bundled\n\tgo:go:bundled\n\trust:cargo:bundled\n\tpython:cargo:bundled\n\tfoo:cargo:optional\n)\n";

/// What every stand-in plugin binary holds.
const PLUGIN_STAND_IN: &str = "#!/bin/sh\nexit 0\n";

fn repo_root() -> PathBuf {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).to_path_buf()
}

fn write_executable(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn describe(output: &Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A scratch checkout: the real observer and section scripts, build-targets.sh
/// listing `plugin_list`, a core `it` binary of modules `alpha` and `beta`,
/// stand-in binaries for the typescript, foo and go plugins, and a stand-in
/// `cargo` whose `nextest run` starts each of them as test `alpha::spawns`.
fn observer_root(plugin_list: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for script in [
        "scripts/test-plugin-spawns.sh",
        "scripts/test-sections.sh",
        "scripts/prune-stale-objects.sh",
        "scripts/lib/runnable.sh",
    ] {
        write_executable(&root.join(script), &fs::read_to_string(repo_root().join(script)).unwrap());
    }
    let build_targets = fs::read_to_string(repo_root().join("scripts/build-targets.sh")).unwrap();
    assert_eq!(
        build_targets.matches(PLUGIN_LIST).count(),
        1,
        "build-targets.sh no longer holds {PLUGIN_LIST:?}"
    );
    write_executable(
        &root.join("scripts/build-targets.sh"),
        &build_targets.replace(PLUGIN_LIST, plugin_list),
    );
    fs::create_dir_all(root.join("core/tests/it")).unwrap();
    fs::write(root.join("core/tests/it/main.rs"), "mod alpha;\nmod beta;\n").unwrap();
    for binary in plugin_binaries(root) {
        write_executable(&binary, PLUGIN_STAND_IN);
    }
    write_executable(
        &root.join("bin/cargo"),
        r#"#!/bin/bash
case "$1 $2" in
"nextest run")
	for p in typescript foo; do
		NEXTEST_BINARY_ID=g-mesh::it NEXTEST_TEST_NAME=alpha::spawns "$CARGO_TARGET_DIR/debug/g-mesh-plugin-$p"
	done
	NEXTEST_BINARY_ID=g-mesh::it NEXTEST_TEST_NAME=alpha::spawns "$PWD/plugins/go/g-mesh-plugin-go"
	;;
*) echo '{}' ;;
esac
"#,
    );
    dir
}

fn plugin_binaries(root: &Path) -> [PathBuf; 3] {
    [
        root.join("target/debug/g-mesh-plugin-typescript"),
        root.join("target/debug/g-mesh-plugin-foo"),
        root.join("plugins/go/g-mesh-plugin-go"),
    ]
}

fn observe_write(root: &Path) -> Output {
    Command::new("bash")
        .arg(root.join("scripts/test-plugin-spawns.sh"))
        .args(["observe", "--write"])
        .current_dir(root)
        .env("PATH", format!("{}:{}", root.join("bin").display(), std::env::var("PATH").unwrap_or_default()))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("failed to run bash")
}

/// The plugins the written map lists for `key`.
fn map_row(root: &Path, key: &str) -> Vec<String> {
    let map = fs::read_to_string(root.join("scripts/test-plugin-spawns.txt")).unwrap();
    let row = map
        .lines()
        .find(|line| line.split_whitespace().next() == Some(key))
        .unwrap_or_else(|| panic!("no row {key} in the written map:\n{map}"));
    row.split_whitespace().skip(1).map(str::to_owned).collect()
}

/// A plugin added to build-targets.sh's list is wrapped and observed, and a
/// row lists its plugins in that list's order: cargo plugins, then go ones.
///
/// Control: restore the literal `ORDER = ["typescript", "rust", "python", "go"]`
/// - `foo` drops out of the row and this fails.
#[test]
fn a_plugin_added_to_the_list_is_observed_and_rows_follow_the_list_order() {
    let root = observer_root(WITH_FOO);
    let output = observe_write(root.path());
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(map_row(root.path(), "it:alpha"), ["typescript", "foo", "go"], "{}", describe(&output));
    assert_eq!(map_row(root.path(), "it:beta"), ["none"], "{}", describe(&output));
    for binary in plugin_binaries(root.path()) {
        assert_eq!(
            fs::read_to_string(&binary).unwrap(),
            PLUGIN_STAND_IN,
            "{} not restored",
            binary.display()
        );
    }
}

fn observer(root: &Path, args: &[&str]) -> Output {
    Command::new("bash")
        .arg(root.join("scripts/test-plugin-spawns.sh"))
        .args(args)
        .current_dir(root)
        .env("PATH", format!("{}:{}", root.join("bin").display(), std::env::var("PATH").unwrap_or_default()))
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("failed to run bash")
}

const MAP_FILE: &str = "scripts/test-plugin-spawns.txt";

/// `observe --write` keeps the leading comment block of an existing map as
/// written, and writes the built-in header only when the map is created.
///
/// Control: restore the unconditional built-in header in the observer's
/// `if write:` block - the custom line is lost and this fails.
#[test]
fn write_keeps_the_maps_header_and_a_new_map_gets_the_built_in_one() {
    let root = observer_root(WITH_FOO);
    let map = root.path().join(MAP_FILE);

    let output = observe_write(root.path());
    assert!(output.status.success(), "{}", describe(&output));
    let created = fs::read_to_string(&map).unwrap();
    assert!(created.contains("# plugins/; `none` marks one that only reads plugin.toml)."), "{created}");

    fs::write(&map, "# A custom first line.\n# And a second one.\nit:alpha typescript\n").unwrap();
    let output = observe_write(root.path());
    assert!(output.status.success(), "{}", describe(&output));
    let rewritten = fs::read_to_string(&map).unwrap();
    assert!(rewritten.starts_with("# A custom first line.\n# And a second one.\nit:alpha "), "{rewritten}");
    assert!(!rewritten.contains("Core test modules"), "{rewritten}");
    assert_eq!(map_row(root.path(), "it:alpha"), ["typescript", "foo", "go"], "{rewritten}");
}

/// `check` exits 1 on a row that lacks an observed plugin, prints the row as
/// `observe --write` would write it, and never writes; it exits 0 on a map
/// that lists every spawn (a wider row is only a warning), and refuses
/// `--write`.
///
/// Control: let `check` exit 0 on a missing spawn, drop its diff print, or
/// make it write the map - this fails.
#[test]
fn check_fails_on_a_stale_row_prints_the_fix_and_never_writes() {
    let root = observer_root(WITH_FOO);
    let map = root.path().join(MAP_FILE);

    let stale = "# header\nit:alpha                                                typescript\nit:beta                                                 none\n";
    fs::write(&map, stale).unwrap();
    let output = observer(root.path(), &["check"]);
    let text = describe(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("it:alpha spawns foo"), "{text}");
    assert!(text.contains("it:alpha spawns go"), "{text}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let removed = stdout.lines().find(|l| l.starts_with("-it:alpha")).unwrap_or_else(|| panic!("{text}"));
    let added = stdout.lines().find(|l| l.starts_with("+it:alpha")).unwrap_or_else(|| panic!("{text}"));
    assert!(removed.ends_with("typescript"), "{text}");
    assert!(added.ends_with("typescript foo go"), "{text}");
    assert!(!stdout.contains("it:beta"), "{text}");
    assert_eq!(fs::read_to_string(&map).unwrap(), stale, "check wrote the map");

    let full = "# header\nit:alpha typescript foo go rust\nit:beta none\n";
    fs::write(&map, full).unwrap();
    let output = observer(root.path(), &["check"]);
    assert!(output.status.success(), "{}", describe(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("lists rust"), "{}", describe(&output));
    assert_eq!(fs::read_to_string(&map).unwrap(), full, "check wrote the map");

    let output = observer(root.path(), &["check", "--write"]);
    assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
    assert_eq!(fs::read_to_string(&map).unwrap(), full, "check --write wrote the map");
}
