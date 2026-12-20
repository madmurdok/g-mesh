//! `scripts/server-pins.sh --check` and `cut-release.sh`'s
//! `check_server_pins`: the npm pins `g-mesh servers install` downloads
//! (`core/src/cli/servers/pins.rs`) must be the versions and integrities the
//! two `package-lock.json` files hold, which the test suite installs with
//! `npm ci`. Offline: `--check` reads three files.
//!
//! Each test copies the script, the two lockfiles and `pins.rs` into a scratch
//! tree (the script finds them relative to itself), edits one of them, and
//! runs the check. The last test runs the check on the real tree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

const LOCKS: [&str; 2] = ["plugins/python/package-lock.json", "plugins/typescript/package-lock.json"];
const PINS: &str = "core/src/cli/servers/pins.rs";

/// A scratch tree with the check's inputs copied from this checkout.
fn scratch() -> tempfile::TempDir {
    let tree = tempfile::tempdir().unwrap();
    for relative in LOCKS.iter().copied().chain([PINS, "scripts/server-pins.sh"]) {
        let target = tree.path().join(relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(repo().join(relative), &target).unwrap_or_else(|err| panic!("{relative}: {err}"));
    }
    tree
}

fn pins_check(tree: &Path) -> Output {
    Command::new("bash")
        .arg(tree.join("scripts/server-pins.sh"))
        .arg("--check")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .expect("failed to run bash")
}

/// `check_server_pins` of `cut-release.sh`, sourced, against `tree`.
fn release_check(tree: &Path) -> Output {
    Command::new("bash")
        .arg("-c")
        .arg(r#"source "$1" && REPO_ROOT="$2" && check_server_pins"#)
        .arg("_")
        .arg(repo().join("scripts/cut-release.sh"))
        .arg(tree)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .expect("failed to run bash")
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn edit(path: &Path, change: impl FnOnce(String) -> String) {
    let before = fs::read_to_string(path).unwrap();
    let after = change(before.clone());
    assert_ne!(before, after, "the edit changed nothing in {}", path.display());
    fs::write(path, after).unwrap();
}

/// The checkout as it is: the pins are the lockfiles'.
#[test]
fn the_checkouts_pins_equal_its_lockfiles() {
    let output = pins_check(&repo());
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("npm pins equal the lockfiles"), "{}", text(&output));
}

#[test]
fn a_copied_tree_passes_and_so_does_the_release_check() {
    let tree = scratch();
    assert!(pins_check(tree.path()).status.success());
    let release = release_check(tree.path());
    assert!(release.status.success(), "{}", text(&release));
    assert!(text(&release).contains("server pins equal the lockfiles"), "{}", text(&release));
}

/// *Control:* make the `--check` branch of the script exit 0 without comparing
/// -> every refusal below passes.
#[test]
fn a_pin_that_names_another_version_than_the_lockfile_is_refused() {
    let tree = scratch();
    edit(&tree.path().join(PINS), |pins| {
        pins.replacen("PYRIGHT_VERSION: &str = \"", "PYRIGHT_VERSION: &str = \"9.", 1)
    });

    let output = pins_check(tree.path());

    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("disagrees with the package-lock.json files"), "{}", text(&output));
}

#[test]
fn a_lockfile_that_moved_on_without_regenerating_the_pins_is_refused() {
    let tree = scratch();
    let lock = tree.path().join(LOCKS[1]);
    edit(&lock, |text| {
        let mut json: serde_json::Value = serde_json::from_str(&text).unwrap();
        json["packages"]["node_modules/@vtsls/language-server"]["version"] = serde_json::json!("9.9.9");
        serde_json::to_string_pretty(&json).unwrap()
    });

    let output = pins_check(tree.path());

    assert!(!output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("disagrees"), "{}", text(&output));
}

#[test]
fn a_changed_integrity_is_refused() {
    let tree = scratch();
    edit(&tree.path().join(PINS), |pins| {
        let at = pins.find("integrity: \"sha512-").unwrap() + "integrity: \"sha512-".len();
        let mut bytes = pins.into_bytes();
        bytes[at] = if bytes[at] == b'A' { b'B' } else { b'A' };
        String::from_utf8(bytes).unwrap()
    });

    let output = pins_check(tree.path());

    assert!(!output.status.success(), "{}", text(&output));
}

#[test]
fn a_pins_file_without_the_npm_section_is_refused() {
    let tree = scratch();
    edit(&tree.path().join(PINS), |pins| pins.replace("// BEGIN npm pins", "// begin npm pins"));

    let output = pins_check(tree.path());

    assert!(!output.status.success());
    assert!(text(&output).contains("no npm pins section"), "{}", text(&output));
}

/// A stale pin stops a release: the release script's check fails, saying
/// which command regenerates the file.
///
/// *Control:* drop the `check_server_pins` call from `main` is out of this
/// test's reach (it sources the function); drop the `||` -> `die` in the
/// function -> this fails.
#[test]
fn the_release_check_refuses_a_stale_pin_and_names_the_fix() {
    let tree = scratch();
    edit(&tree.path().join(PINS), |pins| {
        pins.replacen("PYRIGHT_VERSION: &str = \"", "PYRIGHT_VERSION: &str = \"9.", 1)
    });

    let output = release_check(tree.path());

    assert!(!output.status.success(), "{}", text(&output));
    let text = text(&output);
    assert!(text.contains("disagrees with the package-lock.json files"), "{text}");
    assert!(text.contains("run scripts/server-pins.sh"), "{text}");
}

#[test]
fn an_unknown_argument_is_a_usage_error() {
    let output = Command::new("bash")
        .arg(repo().join("scripts/server-pins.sh"))
        .arg("--nope")
        .output()
        .expect("failed to run bash");
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
}

/// The release script calls the check in the one place that tags: after the
/// merge to `main` is verified and before CI is waited on.
#[test]
fn the_release_script_runs_the_check_before_it_waits_for_ci() {
    let script = fs::read_to_string(repo().join("scripts/cut-release.sh")).unwrap();
    let main = &script[script.find("\nmain() {").expect("main()")..];
    let check = main.find("\n\tcheck_server_pins").expect("main calls check_server_pins");
    let wait = main.find("wait_for_green_full_ci").expect("main waits for CI");
    assert!(check < wait, "the pins are checked before the (long) CI wait");
}
