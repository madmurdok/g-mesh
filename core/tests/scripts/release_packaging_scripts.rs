//! The release packaging scripts ship the JS/TS plugin as the cargo
//! binary built from `plugins/typescript`, beside a manifest copied from
//! `plugins/typescript/plugin.toml`, and refuse a staged archive without it.
//!
//! Each script runs for real, as a copy in a scratch repo root (or, for
//! `release-smoke.sh`, in place against a scratch stage), with `cargo`,
//! `rustc`, `rustup`, the other bundlers and the staged `g-mesh` replaced by
//! small shell stand-ins. No release build is paid for: what is under test is
//! the scripts' staging and checking, not the binaries they stage. Bash only,
//! so Unix only: the release is packaged from a Unix shell.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use g_mesh::testkit::plugin_manifest::read_manifest;

const HOST: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-msvc";
/// The spawn command `plugins/typescript/plugin.toml` declares for a checkout;
/// `bundle-plugin.sh` rewrites exactly this line.
const DEV_COMMAND: &str = r#"command = "${G_MESH_BIN_DIR}/g-mesh-plugin-typescript""#;

fn repo_root() -> PathBuf {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).to_path_buf()
}

fn write_executable(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn copy_from_repo(root: &Path, relative: &str) {
    let target = root.join(relative);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::copy(repo_root().join(relative), &target)
        .unwrap_or_else(|err| panic!("failed to copy {relative}: {err}"));
}

/// `rustc`, `rustup` and `cargo` stand-ins. `rustc -vV` reports `HOST`;
/// `cargo build --profile P --target T` copies `$FAKE_CARGO_PAYLOAD` to
/// `$FAKE_REPO_ROOT/target/T/<P's dir>/$FAKE_CARGO_OUTPUT`, where both scripts
/// look for what they built.
fn fake_toolchain(bin: &Path) {
    write_executable(&bin.join("rustc"), &format!("#!/bin/sh\necho 'host: {HOST}'\n"));
    write_executable(&bin.join("rustup"), "#!/bin/sh\nexit 0\n");
    write_executable(
        &bin.join("cargo"),
        r#"#!/bin/bash
set -eu
profile=""
target=""
while [ $# -gt 0 ]; do
	case "$1" in
	--profile) profile="$2"; shift 2 ;;
	--target) target="$2"; shift 2 ;;
	*) shift ;;
	esac
done
[ "$profile" = dev ] && profile=debug
out="$FAKE_REPO_ROOT/target/$target/$profile"
mkdir -p "$out"
cp "$FAKE_CARGO_PAYLOAD" "$out/$FAKE_CARGO_OUTPUT"
chmod +x "$out/$FAKE_CARGO_OUTPUT"
"#,
    );
}

fn path_with(bin: &Path) -> String {
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())
}

fn describe(output: &Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

// ---------------------------------------------------------------------------
// scripts/bundle-plugin.sh
// ---------------------------------------------------------------------------

/// A scratch repo root holding a copy of `bundle-plugin.sh` and of the real
/// `plugins/typescript/plugin.toml`, passed through `edit_manifest`.
struct BundleRoot {
    root: tempfile::TempDir,
}

impl BundleRoot {
    fn new(edit_manifest: impl FnOnce(String) -> String) -> Self {
        let root = tempfile::tempdir().expect("failed to create a scratch repo root");
        copy_from_repo(root.path(), "scripts/bundle-plugin.sh");
        // Sourced by the script (GM-613).
        copy_from_repo(root.path(), "scripts/lib/runnable.sh");
        let manifest = fs::read_to_string(repo_root().join("plugins/typescript/plugin.toml")).unwrap();
        let target = root.path().join("plugins/typescript/plugin.toml");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, edit_manifest(manifest)).unwrap();
        fake_toolchain(&root.path().join("fake-bin"));
        // The staged plugin's handshake, as far as the host smoke test reads it.
        write_executable(
            &root.path().join("payload/g-mesh-plugin-typescript"),
            "#!/bin/sh\necho '{\"language\":\"typescript\"}'\n",
        );
        BundleRoot { root }
    }

    fn dest(&self) -> PathBuf {
        self.root.path().join("dist/plugins")
    }

    fn stage(&self) -> PathBuf {
        self.dest().join("typescript")
    }

    fn run(&self, target: &str) -> Output {
        let exe = exe_for(target);
        Command::new("bash")
            .arg(self.root.path().join("scripts/bundle-plugin.sh"))
            .arg(target)
            .arg(self.dest())
            .env("PATH", path_with(&self.root.path().join("fake-bin")))
            .env("CARGO_PROFILE", "release")
            // A skipped smoke check is logged, not fatal, whatever the caller's
            // environment says.
            .env_remove("G_MESH_REQUIRE_SMOKE")
            .env("FAKE_REPO_ROOT", self.root.path())
            .env("FAKE_CARGO_PAYLOAD", self.root.path().join("payload/g-mesh-plugin-typescript"))
            .env("FAKE_CARGO_OUTPUT", exe)
            .output()
            .expect("failed to run bash")
    }
}

fn exe_for(target: &str) -> &'static str {
    if target.contains("-windows-") {
        "g-mesh-plugin-typescript.exe"
    } else {
        "g-mesh-plugin-typescript"
    }
}

fn entries_of(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("failed to list {}: {err}", dir.display()))
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// Asserts the staged manifest is the repo's, byte for byte, below a header of
/// comment lines, with only the spawn command rewritten to `./<exe>`.
fn assert_staged_manifest_is_the_repo_one_with_only_the_command_rewritten(stage: &Path, exe: &str) {
    let source = fs::read_to_string(repo_root().join("plugins/typescript/plugin.toml")).unwrap();
    assert_eq!(
        source.matches(DEV_COMMAND).count(),
        1,
        "the repo manifest names the dev command exactly once"
    );
    let expected = source.replace(DEV_COMMAND, &format!(r#"command = "./{exe}""#));
    let staged = fs::read_to_string(stage.join("plugin.toml")).unwrap();
    let header = staged.strip_suffix(expected.as_str()).unwrap_or_else(|| {
        panic!("the staged manifest is not the repo's with only the command rewritten:\n{staged}")
    });
    assert!(
        header.lines().all(|line| line.starts_with('#')),
        "only comment lines may precede the copied manifest:\n{header}"
    );
}

/// Behaviour 6: the installed manifest is `plugins/typescript/plugin.toml`
/// with only `[plugin.spawn] command` changed, naming the binary staged beside
/// it.
///
/// Control: keep `${G_MESH_BIN_DIR}` in the sed replacement - the script's own
/// post-check dies and this fails.
#[test]
fn the_staged_typescript_manifest_is_the_repo_manifest_with_only_the_command_rewritten() {
    let bundle = BundleRoot::new(|manifest| manifest);
    let output = bundle.run(HOST);
    assert!(output.status.success(), "{}", describe(&output));
    assert!(stdout_of(&output).contains("handshake ok"), "{}", describe(&output));
    assert_staged_manifest_is_the_repo_one_with_only_the_command_rewritten(
        &bundle.stage(),
        "g-mesh-plugin-typescript",
    );
}

/// Read through `read_manifest` from the staged directory, a release install
/// refuses, strips and links TypeScript exactly as a checkout does, and
/// reports the same `plugin_version`.
///
/// Control: make the script drop `[plugin.reexports]` from its copy
/// (`sed ... | sed '/^\[plugin.reexports\]/,$d'`) - this fails.
#[test]
fn the_staged_typescript_manifest_declares_the_repo_manifests_query_shapes_and_reexport_rules() {
    let bundle = BundleRoot::new(|manifest| manifest);
    let output = bundle.run(HOST);
    assert!(output.status.success(), "{}", describe(&output));

    let staged = read_manifest(&bundle.stage()).expect("the staged manifest must satisfy read_manifest");
    let repo = read_manifest(&repo_root().join("plugins/typescript")).unwrap();
    assert_eq!(staged.non_symbol_queries, repo.non_symbol_queries);
    assert_eq!(staged.symbol_query_prefixes, repo.symbol_query_prefixes);
    assert_eq!(staged.symbol_query_prefixes.strip, vec!["@".to_string()]);
    assert_eq!(staged.reexports, repo.reexports);
    assert!(staged.reexports.named_shadows_glob);
    assert_eq!(staged.plugin_version, repo.plugin_version);
    assert_eq!(staged.command, bundle.stage().join("g-mesh-plugin-typescript"));
}

/// Behaviour 5: the stage holds the manifest and the cargo binary, nothing
/// else, even when an earlier bundle left other files in the same place.
///
/// Control: drop `rm -rf "$stage"` - the seeded leftovers survive and this
/// fails.
#[test]
fn the_typescript_stage_holds_only_the_manifest_and_the_binary() {
    let bundle = BundleRoot::new(|manifest| manifest);
    let stale = bundle.stage();
    fs::create_dir_all(stale.join("node_modules/some-package")).unwrap();
    fs::write(stale.join("LICENSE-nodejs"), "stale").unwrap();
    fs::write(stale.join("sea-prep.blob"), "stale").unwrap();

    let output = bundle.run(HOST);
    assert!(output.status.success(), "{}", describe(&output));
    assert_eq!(
        entries_of(&bundle.stage()),
        BTreeSet::from(["plugin.toml".to_string(), "g-mesh-plugin-typescript".to_string()])
    );
}

/// Behaviour 8 (and 6 for Windows): a supported target other than the host is
/// bundled, not refused for being foreign, and its manifest names the `.exe`.
///
/// Control: re-add `[ "$target" = "$host" ] || die ...` after the supported
/// target check - this fails.
#[test]
fn a_supported_non_host_target_is_bundled_with_its_exe_named_in_the_manifest() {
    let bundle = BundleRoot::new(|manifest| manifest);
    let output = bundle.run(WINDOWS);
    assert!(output.status.success(), "{}", describe(&output));
    assert!(stdout_of(&output).contains("smoke test skipped"), "{}", describe(&output));
    assert_eq!(
        entries_of(&bundle.stage()),
        BTreeSet::from(["plugin.toml".to_string(), "g-mesh-plugin-typescript.exe".to_string()])
    );
    assert_staged_manifest_is_the_repo_one_with_only_the_command_rewritten(
        &bundle.stage(),
        "g-mesh-plugin-typescript.exe",
    );
}

/// Behaviour 8, other half: an unsupported target is refused before building.
///
/// Control: drop the `SUPPORTED_TARGETS` check - the stand-in cargo builds
/// anything and this fails.
#[test]
fn an_unsupported_target_is_refused() {
    let bundle = BundleRoot::new(|manifest| manifest);
    let output = bundle.run("riscv64gc-unknown-linux-gnu");
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("unsupported target: riscv64gc-unknown-linux-gnu"),
        "{}",
        describe(&output)
    );
    assert!(!bundle.stage().exists(), "nothing may be staged for an unsupported target");
}

/// Behaviour 7: if `plugins/typescript/plugin.toml` stops spelling the dev
/// command the way the script rewrites it, bundling stops and says so instead
/// of shipping the dev command.
///
/// Control: drop the `grep -qF "$marker"` guard - the script then dies later
/// with "failed to rewrite the command line", not this message, and this fails.
#[test]
fn a_repo_manifest_without_the_rewritten_command_line_stops_the_bundle() {
    let bundle = BundleRoot::new(|manifest| {
        let edited =
            manifest.replace(DEV_COMMAND, r#"command   =   "${G_MESH_BIN_DIR}/g-mesh-plugin-typescript""#);
        assert_ne!(edited, manifest, "the fixture must actually respell the command");
        edited
    });
    let output = bundle.run(HOST);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(stderr_of(&output).contains("no longer contains"), "{}", describe(&output));
}

// ---------------------------------------------------------------------------
// scripts/bundle-cargo-plugin.sh
// ---------------------------------------------------------------------------

/// The languages `bundle-cargo-plugin.sh` bundles.
const CARGO_BUNDLED: [&str; 2] = ["rust", "python"];

/// A scratch repo root holding `bundle-cargo-plugin.sh`, the libraries it
/// sources and the real `plugins/<language>/plugin.toml` of every language it
/// bundles. The stand-in plugin binary answers the handshake as `language`.
struct CargoBundleRoot {
    root: tempfile::TempDir,
    language: &'static str,
}

impl CargoBundleRoot {
    fn new(language: &'static str) -> Self {
        let root = tempfile::tempdir().expect("failed to create a scratch repo root");
        for script in
            ["scripts/bundle-cargo-plugin.sh", "scripts/lib/runnable.sh", "scripts/lib/bundle-tail.sh"]
        {
            copy_from_repo(root.path(), script);
        }
        for bundled in CARGO_BUNDLED {
            copy_from_repo(root.path(), &format!("plugins/{bundled}/plugin.toml"));
        }
        fake_toolchain(&root.path().join("fake-bin"));
        write_executable(
            &root.path().join("payload/plugin"),
            &format!("#!/bin/sh\necho '{{\"language\":\"{language}\"}}'\n"),
        );
        CargoBundleRoot { root, language }
    }

    fn dest(&self) -> PathBuf {
        self.root.path().join("dist/plugins")
    }

    fn stage(&self) -> PathBuf {
        self.dest().join(self.language)
    }

    fn exe(&self, target: &str) -> String {
        let ext = if target.contains("-windows-") { ".exe" } else { "" };
        format!("g-mesh-plugin-{}{ext}", self.language)
    }

    /// Runs the script as `bundle-cargo-plugin.sh <language_arg> <target> <dest>`;
    /// the stand-in cargo builds `self.exe(target)`.
    fn run(&self, language_arg: &str, target: &str) -> Output {
        Command::new("bash")
            .arg(self.root.path().join("scripts/bundle-cargo-plugin.sh"))
            .arg(language_arg)
            .arg(target)
            .arg(self.dest())
            .env("PATH", path_with(&self.root.path().join("fake-bin")))
            .env("CARGO_PROFILE", "release")
            .env_remove("G_MESH_REQUIRE_SMOKE")
            .env("FAKE_REPO_ROOT", self.root.path())
            .env("FAKE_CARGO_PAYLOAD", self.root.path().join("payload/plugin"))
            .env("FAKE_CARGO_OUTPUT", self.exe(target))
            .output()
            .expect("failed to run bash")
    }
}

/// Asserts `stage/plugin.toml` is `plugins/<language>/plugin.toml`, byte for
/// byte, below a header of comment lines, with only its dev spawn command
/// rewritten to `./<exe>`.
fn assert_staged_cargo_manifest(language: &str, stage: &Path, exe: &str) {
    let dev_command = format!(r#"command = "${{G_MESH_BIN_DIR}}/g-mesh-plugin-{language}""#);
    let source = fs::read_to_string(repo_root().join(format!("plugins/{language}/plugin.toml"))).unwrap();
    assert_eq!(
        source.matches(&dev_command).count(),
        1,
        "{language}: the repo manifest names the dev command once"
    );
    let expected = source.replace(&dev_command, &format!(r#"command = "./{exe}""#));
    let staged = fs::read_to_string(stage.join("plugin.toml")).unwrap();
    let header = staged.strip_suffix(expected.as_str()).unwrap_or_else(|| {
        panic!("{language}: the staged manifest is not the repo's with only the command rewritten:\n{staged}")
    });
    assert!(
        header.lines().all(|line| line.starts_with('#')),
        "{language}: only comment lines may precede the copied manifest:\n{header}"
    );
}

/// Each cargo-built plugin is staged on the host as its binary and its repo
/// manifest with the command rewritten, after a handshake in its own language.
///
/// Control: drop `"$LANGUAGE"` from the script's marker - the rewrite then
/// leaves the language name after `./g-mesh-plugin-<language>` and this fails.
#[test]
fn the_cargo_bundle_stages_each_language_with_its_manifest_rewritten() {
    for language in CARGO_BUNDLED {
        let bundle = CargoBundleRoot::new(language);
        let output = bundle.run(language, HOST);
        assert!(output.status.success(), "{language}\n{}", describe(&output));
        assert!(stdout_of(&output).contains("handshake ok"), "{language}\n{}", describe(&output));
        let exe = bundle.exe(HOST);
        assert_eq!(entries_of(&bundle.stage()), BTreeSet::from(["plugin.toml".to_string(), exe.clone()]));
        assert_staged_cargo_manifest(language, &bundle.stage(), &exe);
    }
}

/// A handshake that names another language stops the bundle: the smoke test
/// checks the language bundled, not any plugin's.
///
/// Control: replace `$language` with `rust` in the tail's handshake pattern -
/// the python run passes and this fails.
#[test]
fn the_cargo_bundle_refuses_a_binary_answering_as_another_language() {
    let bundle = CargoBundleRoot::new("python");
    write_executable(
        &bundle.root.path().join("payload/plugin"),
        "#!/bin/sh\necho '{\"language\":\"rust\"}'\n",
    );
    let output = bundle.run("python", HOST);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("the staged Python plugin did not produce a handshake"),
        "{}",
        describe(&output)
    );
}

/// For a Windows target the staged binary, and the command the manifest
/// names, is `g-mesh-plugin-<language>.exe`.
///
/// Control: drop the `*-windows-*` branch of `exe_name_for` - the script looks
/// for the binary without `.exe` and this fails.
#[test]
fn the_cargo_bundle_names_the_exe_for_a_windows_target() {
    for language in CARGO_BUNDLED {
        let bundle = CargoBundleRoot::new(language);
        let output = bundle.run(language, WINDOWS);
        assert!(output.status.success(), "{language}\n{}", describe(&output));
        assert!(stdout_of(&output).contains("smoke test skipped"), "{language}\n{}", describe(&output));
        let exe = format!("g-mesh-plugin-{language}.exe");
        assert_eq!(entries_of(&bundle.stage()), BTreeSet::from(["plugin.toml".to_string(), exe.clone()]));
        assert_staged_cargo_manifest(language, &bundle.stage(), &exe);
    }
}

/// A language the script does not bundle, or none, is a usage error before
/// anything is built or staged.
///
/// Control: add `typescript` to the script's language `case` - the stand-in
/// cargo builds it and this fails.
#[test]
fn the_cargo_bundle_refuses_a_language_it_does_not_bundle() {
    for language_arg in ["go", "typescript", "ruby", ""] {
        let bundle = CargoBundleRoot::new("rust");
        let output = bundle.run(language_arg, HOST);
        assert_eq!(output.status.code(), Some(1), "{language_arg:?}\n{}", describe(&output));
        assert!(
            stderr_of(&output).contains("usage: bundle-cargo-plugin.sh <rust|python|gdscript>"),
            "{language_arg:?}\n{}",
            describe(&output)
        );
        assert!(!bundle.dest().exists(), "{language_arg:?}: something was staged");
        assert!(!bundle.root.path().join("target").exists(), "{language_arg:?}: cargo built something");
    }
}

// ---------------------------------------------------------------------------
// scripts/build-targets.sh
// ---------------------------------------------------------------------------

/// A scratch repo root holding a copy of `build-targets.sh`, stand-in
/// bundlers, and a stand-in `g-mesh` whose `plugins list` prints
/// `$FAKE_PLUGINS_LIST`. The TypeScript bundler stages `plugin.toml`, and its
/// binary only when `$FAKE_STAGE_TS_BINARY` is 1; the other bundlers stage
/// both.
fn build_targets_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("failed to create a scratch repo root");
    let path = root.path();
    copy_from_repo(path, "scripts/build-targets.sh");
    // Sourced by the script (GM-613); the stand-in bundlers below do not.
    copy_from_repo(path, "scripts/lib/runnable.sh");
    write_executable(
        &path.join("scripts/bundle-plugin.sh"),
        r#"#!/bin/bash
set -eu
mkdir -p "$2/typescript"
echo 'language = "typescript"' >"$2/typescript/plugin.toml"
if [ "${FAKE_STAGE_TS_BINARY:-}" = 1 ]; then
	touch "$2/typescript/g-mesh-plugin-typescript"
fi
"#,
    );
    write_executable(
        &path.join("scripts/bundle-go-plugin.sh"),
        "#!/bin/sh\nmkdir -p \"$2/go\"\n\
         printf 'language = \"go\"\\ncommand = \"./g-mesh-plugin-go\"\\n' >\"$2/go/plugin.toml\"\n\
         echo go >\"$2/go/g-mesh-plugin-go\"\n",
    );
    // bundle-cargo-plugin.sh takes the language first: <language> <target> <dest>.
    write_executable(
        &path.join("scripts/bundle-cargo-plugin.sh"),
        "#!/bin/sh\nlanguage=\"$1\"\nmkdir -p \"$3/$language\"\n\
         printf 'language = \"%s\"\\ncommand = \"./g-mesh-plugin-%s\"\\n' \"$language\" \"$language\" >\"$3/$language/plugin.toml\"\n\
         echo \"$language\" >\"$3/$language/g-mesh-plugin-$language\"\n",
    );
    for file in ["LICENSE", "LICENSE-MIT", "LICENSE-APACHE", "README.md"] {
        fs::write(path.join(file), "").unwrap();
    }
    fs::create_dir_all(path.join("core")).unwrap();
    fake_toolchain(&path.join("fake-bin"));
    write_executable(
        &path.join("payload/g-mesh"),
        r#"#!/bin/sh
case "$1" in
--version) echo "g-mesh 9.9.9" ;;
plugins) printf '%b' "$FAKE_PLUGINS_LIST" ;;
esac
"#,
    );
    root
}

const ALL_PLUGINS_LISTED: &str =
    "typescript  4.0.0  bundled\\ngo  4.0.0  bundled\\nrust  4.0.0  bundled\\npython  4.0.0  bundled\\n";

fn run_build_targets(root: &Path, stage_ts_binary: bool, plugins_list: &str) -> Output {
    Command::new("bash")
        .arg(root.join("scripts/build-targets.sh"))
        .arg(HOST)
        .env("PATH", path_with(&root.join("fake-bin")))
        .env("CARGO_PROFILE", "release")
        .env("G_MESH_VERSION", "9.9.9")
        .env("DIST_DIR", root.join("dist"))
        .env_remove("G_MESH_SKIP_PLUGIN_BUNDLE")
        .env_remove("G_MESH_REQUIRE_SMOKE")
        .env("FAKE_REPO_ROOT", root)
        .env("FAKE_CARGO_PAYLOAD", root.join("payload/g-mesh"))
        .env("FAKE_CARGO_OUTPUT", "g-mesh")
        .env("FAKE_STAGE_TS_BINARY", if stage_ts_binary { "1" } else { "0" })
        .env("FAKE_PLUGINS_LIST", plugins_list)
        .output()
        .expect("failed to run bash")
}

/// The setup control for the two tests below: with the binary staged and every
/// plugin listed, the build passes its smoke test.
#[test]
fn build_targets_passes_a_stage_with_the_typescript_binary_and_every_plugin_listed() {
    let root = build_targets_root();
    let output = run_build_targets(root.path(), true, ALL_PLUGINS_LISTED);
    assert!(output.status.success(), "{}", describe(&output));
    assert!(stdout_of(&output).contains("artifact:"), "{}", describe(&output));
}

/// Behaviour 1: `plugins list` reads manifests only, so a stage with
/// `typescript/plugin.toml` and no binary still lists `typescript`; the build
/// must fail on the missing binary itself.
///
/// Control: drop the `[ -f "$stage_dir/plugins/typescript/$ts_exe" ]` term -
/// the build passes and this fails.
#[test]
fn build_targets_fails_when_the_staged_typescript_binary_is_missing() {
    let root = build_targets_root();
    let output = run_build_targets(root.path(), false, ALL_PLUGINS_LISTED);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("its binary plugins/typescript/g-mesh-plugin-typescript is missing"),
        "{}",
        describe(&output)
    );
}

/// Behaviour 2: a `typescript` row that is a manifest error, not a version, is
/// not a discovered plugin.
///
/// Control: put the pattern back to `grep -q "typescript"` - the build passes
/// and this fails.
#[test]
fn build_targets_fails_when_plugins_list_reports_the_typescript_manifest_as_an_error() {
    let root = build_targets_root();
    let listed = ALL_PLUGINS_LISTED
        .replace("typescript  4.0.0  bundled", "typescript  error: failed to parse plugin.toml");
    let output = run_build_targets(root.path(), true, &listed);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("does not discover the typescript plugin staged beside it"),
        "{}",
        describe(&output)
    );
}

/// Behaviour 3: each language counts only as a loaded row starting with its
/// name. A `dir=` path on another plugin's row may contain a language's name
/// (`.../go/...`), and must not stand in for that language's own row.
///
/// Control: put the go pattern back to `grep -q "go"` - the build passes and
/// this fails.
#[test]
fn build_targets_fails_when_go_appears_only_inside_another_plugins_dir_path() {
    let root = build_targets_root();
    let listed = "typescript  4.0.0  bundled  dir=/x/go/plugins/typescript\\n\
                  rust  4.0.0  bundled  dir=/x/go/plugins/rust\\n\
                  python  4.0.0  bundled  dir=/x/go/plugins/python\\n";
    let output = run_build_targets(root.path(), true, listed);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("does not discover the go plugin staged beside it"),
        "{}",
        describe(&output)
    );
}

// ---------------------------------------------------------------------------
// scripts/release-smoke.sh
// ---------------------------------------------------------------------------

/// A staged artifact whose `g-mesh` stand-in reports a non-empty index for
/// any `reindex`, so the script passes unless a staged-files check stops it.
/// `ts_plugin` names the TypeScript binary to stage, if any.
fn smoke_stage(bin_name: &str, ts_plugin: Option<&str>) -> tempfile::TempDir {
    let stage = tempfile::tempdir().expect("failed to create a scratch stage");
    write_executable(&stage.path().join(bin_name), "#!/bin/sh\necho 'index: 5 nodes, 3 edges'\n");
    if let Some(name) = ts_plugin {
        write_executable(&stage.path().join("plugins/typescript").join(name), "#!/bin/sh\n");
    }
    stage
}

fn run_release_smoke(stage: &Path, target: &str) -> Output {
    Command::new("bash")
        .arg(repo_root().join("scripts/release-smoke.sh"))
        .arg(stage)
        .arg(target)
        .output()
        .expect("failed to run bash")
}

/// Behaviour 3: a stage without the TypeScript binary is refused before the
/// reindex, naming the missing file. Without this check the script still fails,
/// later and for another reason (`reindex` exits 2), so the message and the
/// absence of the reindex are what tell the two apart.
///
/// Control: drop `$ts_plugin_bin` from the staged-files loop - the stand-in
/// reindex runs and passes, and this fails.
#[test]
fn release_smoke_refuses_a_stage_without_the_typescript_binary_before_reindexing() {
    let stage = smoke_stage("g-mesh", None);
    let output = run_release_smoke(stage.path(), HOST);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("staged binary not found:")
            && stderr_of(&output)
                .contains("/plugins/typescript/g-mesh-plugin-typescript (did the packaging step"),
        "{}",
        describe(&output)
    );
    assert!(!stdout_of(&output).contains("reindexing"), "no reindex may run: {}", describe(&output));
}

/// Behaviour 4: on Windows the required binary is the `.exe`; a stage with an
/// extensionless one is refused.
///
/// Control: hardcode `g-mesh-plugin-typescript` (no suffix) - this stage then
/// passes and this fails.
#[test]
fn release_smoke_requires_the_exe_on_windows() {
    let stage = smoke_stage("g-mesh.exe", Some("g-mesh-plugin-typescript"));
    let output = run_release_smoke(stage.path(), WINDOWS);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output)
            .contains("/plugins/typescript/g-mesh-plugin-typescript.exe (did the packaging step"),
        "{}",
        describe(&output)
    );
    assert!(!stdout_of(&output).contains("reindexing"), "no reindex may run: {}", describe(&output));
}

/// Behaviour 4, other half: a Windows stage holding the `.exe` passes.
///
/// Control: hardcode `g-mesh-plugin-typescript` (no suffix) - this stage is
/// refused and this fails.
#[test]
fn release_smoke_accepts_a_windows_stage_holding_the_exe() {
    let stage = smoke_stage("g-mesh.exe", Some("g-mesh-plugin-typescript.exe"));
    let output = run_release_smoke(stage.path(), WINDOWS);
    assert!(output.status.success(), "{}", describe(&output));
    assert!(stdout_of(&output).contains("PASS"), "{}", describe(&output));
}

/// The setup control for the refusal above: the same stage with the binary
/// passes, so the refusal is about the binary and not the harness.
#[test]
fn release_smoke_accepts_a_stage_holding_the_typescript_binary() {
    let stage = smoke_stage("g-mesh", Some("g-mesh-plugin-typescript"));
    let output = run_release_smoke(stage.path(), HOST);
    assert!(output.status.success(), "{}", describe(&output));
    assert!(stdout_of(&output).contains("PASS"), "{}", describe(&output));
}

// ---------------------------------------------------------------------------
// Per-plugin release assets: names, layout, prepare-release-assets.sh, and the
// plugin-asset leg of release-smoke.sh
// ---------------------------------------------------------------------------

/// The version every scratch release below is named after.
const FAKE_VERSION: &str = "9.9.9";

/// One line per output line of the repo's `build-targets.sh` with `args`, for
/// version `FAKE_VERSION`. The query flags need no toolchain.
fn build_targets_query(args: &[&str]) -> Vec<String> {
    let output = Command::new("bash")
        .arg(repo_root().join("scripts/build-targets.sh"))
        .args(args)
        .env("G_MESH_VERSION", FAKE_VERSION)
        .output()
        .expect("failed to run bash");
    assert!(output.status.success(), "{}", describe(&output));
    stdout_of(&output).lines().map(str::to_owned).collect()
}

fn plugin_asset_name(lang: &str, target: &str) -> String {
    format!("g-mesh-plugin-{lang}-v{FAKE_VERSION}-{target}.tar.gz")
}

fn main_stem(target: &str) -> String {
    format!("g-mesh-v{FAKE_VERSION}-{target}")
}

fn main_archive_name(target: &str) -> String {
    let ext = if target.contains("-windows-") { "zip" } else { "tar.gz" };
    format!("{}.{ext}", main_stem(target))
}

/// Runs `script` under bash with `args` as `$1...`, and requires it to pass.
fn bash_ok(script: &str, args: &[&Path]) {
    let output = Command::new("bash")
        .arg("-c")
        .arg(script)
        .arg("bash")
        .args(args)
        .env("COPYFILE_DISABLE", "1")
        .output()
        .expect("failed to run bash");
    assert!(output.status.success(), "{}", describe(&output));
}

/// Writes `<dir>/<name>.sha256` as `<hex>  <name>`, the format the release
/// scripts write and check.
fn write_sha256(dir: &Path, name: &str) {
    bash_ok(
        r#"cd "$1" && n="$(basename "$2")" && { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$n"; else shasum -a 256 "$n"; fi; } >"$n.sha256""#,
        &[dir, Path::new(name)],
    );
}

/// Packs `<base>/<entry>` into the gzipped tarball `archive`, with `entry` as
/// its one top-level entry.
fn tar_gz(archive: &Path, base: &Path, entry: &str) {
    bash_ok(r#"rm -f "$1" && tar -czf "$1" -C "$2" "$3""#, &[archive, base, Path::new(entry)]);
}

fn untar_gz(archive: &Path, into: &Path) {
    fs::create_dir_all(into).unwrap();
    bash_ok(r#"tar -xzf "$1" -C "$2""#, &[archive, into]);
}

fn tar_entries(archive: &Path) -> Vec<String> {
    let output = Command::new("tar").arg("-tzf").arg(archive).output().expect("failed to run tar");
    assert!(output.status.success(), "{}", describe(&output));
    stdout_of(&output).lines().map(|line| line.trim_start_matches("./").to_owned()).collect()
}

/// Writes `<dir>/<lang>/plugin.toml` and the binary its `command` names, as a
/// staged plugin for `target` looks.
fn write_fake_plugin(dir: &Path, lang: &str, target: &str) {
    let ext = if target.contains("-windows-") { ".exe" } else { "" };
    let plugin_dir = dir.join(lang);
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("plugin.toml"),
        format!("language = \"{lang}\"\ncommand = \"./g-mesh-plugin-{lang}{ext}\"\n"),
    )
    .unwrap();
    write_executable(
        &plugin_dir.join(format!("g-mesh-plugin-{lang}{ext}")),
        &format!("bin {lang} {target}\n"),
    );
}

/// A `dist/` holding a complete fake release for `FAKE_VERSION`: for every
/// `--list` target, the main archive (stand-in binaries, the real layout) and
/// one asset per `--plugins` language, each with its `.sha256`. A `--bundled`
/// language's asset is packed from the main archive's stage, an optional
/// one's from a stage the main archive does not carry. Needs `zip` for the
/// Windows archive.
fn fake_release_dist() -> tempfile::TempDir {
    fake_release_dist_for(&build_targets_query(&["--list"]))
}

/// `fake_release_dist` holding only the assets of `targets`.
fn fake_release_dist_for(targets: &[String]) -> tempfile::TempDir {
    let dist = tempfile::tempdir().expect("failed to create a scratch dist");
    let work = tempfile::tempdir().expect("failed to create a scratch stage root");
    let plugins = build_targets_query(&["--plugins"]);
    let bundled = build_targets_query(&["--bundled"]);
    for target in targets.iter().cloned() {
        let stem = main_stem(&target);
        let stage = work.path().join(&stem);
        let optional_stage = work.path().join("optional").join(&stem);
        let core = if target.contains("-windows-") { "g-mesh.exe" } else { "g-mesh" };
        write_executable(&stage.join(core), "core\n");
        for lang in &plugins {
            let plugins_dir =
                if bundled.contains(lang) { stage.join("plugins") } else { optional_stage.join("plugins") };
            write_fake_plugin(&plugins_dir, lang, &target);
            let asset = plugin_asset_name(lang, &target);
            tar_gz(&dist.path().join(&asset), &plugins_dir, lang);
            write_sha256(dist.path(), &asset);
        }
        let archive = main_archive_name(&target);
        if target.contains("-windows-") {
            bash_ok(
                r#"cd "$1" && zip -qr "$2" "$3""#,
                &[work.path(), &dist.path().join(&archive), Path::new(&stem)],
            );
        } else {
            tar_gz(&dist.path().join(&archive), work.path(), &stem);
        }
        write_sha256(dist.path(), &archive);
    }
    dist
}

/// Replaces the plugin asset for `lang`/`target` in `dist` with one packed
/// from its own unpacked `<lang>/` after `edit`, and rewrites its `.sha256`,
/// so only the content check can tell it apart.
fn repack_plugin_asset(dist: &Path, lang: &str, target: &str, edit: impl FnOnce(&Path)) {
    let asset = plugin_asset_name(lang, target);
    let scratch = tempfile::tempdir().unwrap();
    untar_gz(&dist.join(&asset), scratch.path());
    edit(&scratch.path().join(lang));
    tar_gz(&dist.join(&asset), scratch.path(), lang);
    write_sha256(dist, &asset);
}

fn run_prepare(dist: &Path) -> Output {
    prepare_command(dist).output().expect("failed to run bash")
}

/// `run_prepare` with `G_MESH_RELEASE_TARGETS` set to `targets`.
fn run_prepare_for(dist: &Path, targets: &str) -> Output {
    prepare_command(dist).env("G_MESH_RELEASE_TARGETS", targets).output().expect("failed to run bash")
}

fn prepare_command(dist: &Path) -> Command {
    let mut command = Command::new("bash");
    command
        .arg(repo_root().join("scripts/prepare-release-assets.sh"))
        .arg(dist)
        .env("G_MESH_VERSION", FAKE_VERSION)
        .env("COPYFILE_DISABLE", "1")
        .env_remove("G_MESH_RELEASE_TARGETS");
    command
}

/// The targets of `--list` that are not macOS, as release.yml's
/// `RELEASE_SKIP_MACOS` leaves them.
fn non_macos_targets() -> Vec<String> {
    build_targets_query(&["--list"]).into_iter().filter(|t| !t.ends_with("-apple-darwin")).collect()
}

fn assert_prepare_refuses(dist: &Path, message: &str) {
    let output = run_prepare(dist);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(stderr_of(&output).contains(message), "expected {message:?} in:\n{}", describe(&output));
    assert!(!stdout_of(&output).contains("are complete"), "{}", describe(&output));
}

/// Behaviour 10: per target, the main archive and its checksum come first
/// (consumers index them positionally), then one asset/checksum pair per
/// plugin in `--plugins` order; the full list is the per-target lists in
/// `--list` order.
///
/// Control: print the plugin pairs before the main pair in `--asset-names` -
/// this fails.
#[test]
fn asset_names_list_the_main_pair_then_one_pair_per_plugin_in_plugins_order() {
    let plugins = build_targets_query(&["--plugins"]);
    let mut expected_all = Vec::new();
    for target in build_targets_query(&["--list"]) {
        let main = main_archive_name(&target);
        let mut expected = vec![main.clone(), format!("{main}.sha256")];
        for lang in &plugins {
            let asset = plugin_asset_name(lang, &target);
            expected.push(asset.clone());
            expected.push(format!("{asset}.sha256"));
        }
        assert_eq!(build_targets_query(&["--asset-names", &target]), expected, "--asset-names {target}");
        expected_all.extend(expected);
    }
    assert_eq!(expected_all.len(), 48, "4 targets x (1 + 5 plugins) x 2");
    assert_eq!(build_targets_query(&["--asset-names"]), expected_all);
}

/// Behaviour 10, other half: a Windows plugin asset is a `.tar.gz` beside the
/// `.zip` main archive.
///
/// Control: build `plugin_asset_name_for` from `archive_ext_for` - the Windows
/// asset becomes `.zip` and this fails.
#[test]
fn a_windows_plugin_asset_is_a_tar_gz_beside_a_zip_main_archive() {
    let names = build_targets_query(&["--asset-names", WINDOWS]);
    assert_eq!(names[0], format!("g-mesh-v{FAKE_VERSION}-{WINDOWS}.zip"));
    assert_eq!(names[2], format!("g-mesh-plugin-typescript-v{FAKE_VERSION}-{WINDOWS}.tar.gz"));
}

/// Behaviour 11: every language core catalogues (and prints an install
/// command for) is published as an asset, and nothing else is; the main
/// archive bundles every one of them but the optional `gdscript`, in
/// `--plugins` order.
///
/// Control: drop `python` from `PLUGINS` - this fails; mark python
/// `optional` - this fails on `--bundled`.
#[test]
fn bundled_plugins_are_the_catalogue_languages() {
    let published = build_targets_query(&["--plugins"]);
    let published_set: BTreeSet<String> = published.iter().cloned().collect();
    assert_eq!(published_set.len(), published.len(), "duplicate language in --plugins: {published:?}");
    let catalogue: BTreeSet<String> =
        g_mesh::testkit::languages::CATALOGUE.iter().map(|entry| entry.language.to_owned()).collect();
    assert_eq!(published_set, catalogue);
    let bundled = build_targets_query(&["--bundled"]);
    let expected: Vec<String> = published.iter().filter(|lang| *lang != "gdscript").cloned().collect();
    assert_eq!(bundled, expected, "--bundled is every --plugins language but gdscript");
}

/// `--plugins cargo` and `--plugins go` split `--plugins` into its two build
/// kinds, each in `--plugins` order: every cargo plugin is a crate under
/// `plugins/<language>`, every go one a Go module there.
///
/// Control: make `plugins_of_kind` ignore its kind - `--plugins cargo` then
/// prints every plugin and this fails.
#[test]
fn plugins_of_a_kind_split_the_plugin_list_by_how_each_is_built() {
    let all = build_targets_query(&["--plugins"]);
    let cargo = build_targets_query(&["--plugins", "cargo"]);
    let go = build_targets_query(&["--plugins", "go"]);
    assert!(!cargo.is_empty() && !go.is_empty(), "cargo {cargo:?}, go {go:?}");
    let in_list_order =
        |kind: &[String]| all.iter().filter(|lang| kind.contains(lang)).cloned().collect::<Vec<_>>();
    assert_eq!(in_list_order(&cargo), cargo, "--plugins cargo is not in --plugins order");
    assert_eq!(in_list_order(&go), go, "--plugins go is not in --plugins order");
    let mut union: Vec<String> = cargo.iter().chain(&go).cloned().collect();
    union.sort();
    let mut sorted_all = all.clone();
    sorted_all.sort();
    assert_eq!(union, sorted_all, "cargo {cargo:?} and go {go:?} do not partition {all:?}");
    for lang in &cargo {
        assert!(repo_root().join(format!("plugins/{lang}/Cargo.toml")).is_file(), "cargo plugin {lang}");
    }
    for lang in &go {
        assert!(repo_root().join(format!("plugins/{lang}/go.mod")).is_file(), "go plugin {lang}");
    }
}

/// An optional plugin is still a plugin of its build kind: `--plugins cargo`
/// lists `gdscript`, which `--bundled` does not, because the build kind is the
/// second field of a `PLUGINS` entry and the delivery the third.
///
/// Control: make `plugins_of_kind` read the last field as the kind - `--plugins
/// cargo` then lists nothing and this fails.
#[test]
fn an_optional_plugin_is_listed_by_its_build_kind_but_not_as_bundled() {
    assert!(build_targets_query(&["--plugins", "cargo"]).contains(&"gdscript".to_string()));
    assert!(!build_targets_query(&["--plugins", "go"]).contains(&"gdscript".to_string()));
    assert!(!build_targets_query(&["--bundled"]).contains(&"gdscript".to_string()));
    assert!(build_targets_query(&["--bundled"]).contains(&"python".to_string()));
}

/// A `PLUGINS` entry without a delivery is refused at load, for every flag,
/// naming the entry.
///
/// Control: drop the `*)` arm of the delivery `case` - the entry is accepted
/// as not bundled and this fails.
#[test]
fn a_plugins_entry_without_a_delivery_is_refused() {
    let root = build_targets_root();
    let script = root.path().join("scripts/build-targets.sh");
    let text = fs::read_to_string(&script).unwrap();
    assert!(text.contains("\tgdscript:cargo:optional\n"), "the PLUGINS entry this test edits moved");
    fs::write(&script, text.replace("\tgdscript:cargo:optional\n", "\tgdscript:cargo\n")).unwrap();
    let output = Command::new("bash").arg(&script).arg("--bundled").output().expect("failed to run bash");
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("PLUGINS entry 'gdscript:cargo' has no delivery"),
        "{}",
        describe(&output)
    );
    assert_eq!(stdout_of(&output), "", "{}", describe(&output));
}

/// A kind that is neither `cargo` nor `go` is refused, printing no language.
///
/// Control: drop the kind `case` in `plugins_of_kind` - an unknown kind prints
/// nothing and exits 0, and this fails.
#[test]
fn plugins_of_an_unknown_kind_are_refused() {
    let output = Command::new("bash")
        .arg(repo_root().join("scripts/build-targets.sh"))
        .args(["--plugins", "node"])
        .output()
        .expect("failed to run bash");
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(stderr_of(&output).contains("unknown plugin kind 'node'"), "{}", describe(&output));
    assert_eq!(stdout_of(&output), "", "{}", describe(&output));
}

/// Behaviour 12: `build_one` writes one asset per published language whose
/// only top-level entry is `<lang>/`, holding exactly the staged
/// `plugins/<lang>/` files byte for byte (the main stage for a bundled
/// language, `<stage>.optional` for an optional one), with a `.sha256`
/// naming it.
///
/// Control: tar `-C "$stage_dir" "plugins/$lang"` in `make_plugin_asset` - the
/// entries start with `plugins/` and this fails.
#[test]
fn build_targets_packs_each_plugin_asset_as_its_staged_language_directory() {
    let root = build_targets_root();
    let output = run_build_targets(root.path(), true, ALL_PLUGINS_LISTED);
    assert!(output.status.success(), "{}", describe(&output));
    let dist = root.path().join("dist");
    let bundled = build_targets_query(&["--bundled"]);
    for lang in build_targets_query(&["--plugins"]) {
        let stem =
            if bundled.contains(&lang) { main_stem(HOST) } else { format!("{}.optional", main_stem(HOST)) };
        let stage = dist.join(stem).join("plugins");
        let asset = plugin_asset_name(&lang, HOST);
        let path = dist.join(&asset);
        let entries = tar_entries(&path);
        let top: BTreeSet<&str> = entries.iter().map(|entry| entry.split('/').next().unwrap()).collect();
        assert_eq!(top, BTreeSet::from([lang.as_str()]), "{asset} entries: {entries:?}");

        let unpacked = tempfile::tempdir().unwrap();
        untar_gz(&path, unpacked.path());
        let staged = entries_of(&stage.join(&lang));
        assert!(staged.contains("plugin.toml"), "{lang} stage: {staged:?}");
        assert_eq!(entries_of(&unpacked.path().join(&lang)), staged, "{asset}");
        for file in &staged {
            assert_eq!(
                fs::read(unpacked.path().join(&lang).join(file)).unwrap(),
                fs::read(stage.join(&lang).join(file)).unwrap(),
                "{asset}: {lang}/{file}"
            );
        }
        let sha = fs::read_to_string(dist.join(format!("{asset}.sha256"))).unwrap();
        assert!(sha.trim_end().ends_with(&format!("  {asset}")), "{asset}.sha256: {sha:?}");
    }
}

/// The setup control for every refusal below: the untouched fake release is
/// blessed, with the archive count logged and every plugin asset in
/// `SHA256SUMS`.
///
/// Control: delete the archive-count assert and its log line - this fails on
/// the log line.
#[test]
fn prepare_release_assets_blesses_a_complete_release_with_plugin_assets() {
    let dist = fake_release_dist();
    let output = run_prepare(dist.path());
    assert!(output.status.success(), "{}", describe(&output));
    assert!(
        stdout_of(&output).contains("4 target(s) x (1 + 5 plugin(s)) = 24 archives"),
        "{}",
        describe(&output)
    );
    let sums = fs::read_to_string(dist.path().join("SHA256SUMS")).unwrap();
    assert_eq!(sums.lines().count(), 24, "{sums}");
    for target in build_targets_query(&["--list"]) {
        for lang in build_targets_query(&["--plugins"]) {
            let asset = plugin_asset_name(&lang, &target);
            assert!(
                sums.lines().any(|line| line.ends_with(&format!("  {asset}"))),
                "{asset} not in:\n{sums}"
            );
        }
    }
}

/// `G_MESH_RELEASE_TARGETS` narrows the release: a dist holding only the
/// named targets is blessed, counted and summed for those targets alone.
///
/// Control: ignore `G_MESH_RELEASE_TARGETS` (always use `--list`) - the macOS
/// assets are missing and this fails.
#[test]
fn prepare_release_assets_blesses_a_release_of_only_the_named_targets() {
    let targets = non_macos_targets();
    assert_eq!(targets.len(), 2, "{targets:?}");
    let plugins = build_targets_query(&["--plugins"]);
    let dist = fake_release_dist_for(&targets);
    let output = run_prepare_for(dist.path(), &targets.join(" "));
    assert!(output.status.success(), "{}", describe(&output));
    let archives = targets.len() * (1 + plugins.len());
    assert!(
        stdout_of(&output).contains(&format!(
            "{} target(s) x (1 + {} plugin(s)) = {archives} archives",
            targets.len(),
            plugins.len()
        )),
        "{}",
        describe(&output)
    );
    let sums = fs::read_to_string(dist.path().join("SHA256SUMS")).unwrap();
    assert_eq!(sums.lines().count(), archives, "{sums}");
    assert!(!sums.contains("-apple-darwin"), "{sums}");
}

/// Without `G_MESH_RELEASE_TARGETS` a release is every target: the same
/// two-target dist is refused.
///
/// Control: default `G_MESH_RELEASE_TARGETS` to the non-macOS targets - this
/// dist is blessed and this fails.
#[test]
fn prepare_release_assets_refuses_a_release_missing_a_target_by_default() {
    let dist = fake_release_dist_for(&non_macos_targets());
    assert_prepare_refuses(dist.path(), "missing release asset: g-mesh-v");
}

/// A target left out by `G_MESH_RELEASE_TARGETS` is not part of the release:
/// its assets in the directory are refused.
///
/// Control: replace the unexpected-file `die` with `true` - this release is
/// blessed and this fails.
#[test]
fn prepare_release_assets_refuses_assets_of_a_target_left_out() {
    let dist = fake_release_dist();
    let output = run_prepare_for(dist.path(), &non_macos_targets().join(" "));
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(stderr_of(&output).contains("unexpected file in"), "{}", describe(&output));
    assert!(stderr_of(&output).contains("-apple-darwin"), "{}", describe(&output));
}

/// A name in `G_MESH_RELEASE_TARGETS` that `--list` does not know is refused
/// before any file is looked at.
///
/// Control: drop the membership check - the release fails later on a missing
/// asset with another message, and this fails.
#[test]
fn prepare_release_assets_refuses_an_unknown_release_target() {
    let dist = fake_release_dist();
    let output = run_prepare_for(dist.path(), "x86_64-unknown-linux-gnu riscv64-unknown-linux-gnu");
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        stderr_of(&output).contains("G_MESH_RELEASE_TARGETS names 'riscv64-unknown-linux-gnu'"),
        "{}",
        describe(&output)
    );
}

/// Behaviour 13: a missing plugin asset is refused by name.
///
/// Control: drop the plugin pairs from `--asset-names` - the missing asset is
/// not expected, the count check refuses with another message, and this fails.
#[test]
fn prepare_release_assets_refuses_a_missing_plugin_asset() {
    let dist = fake_release_dist();
    let asset = plugin_asset_name("go", HOST);
    fs::remove_file(dist.path().join(&asset)).unwrap();
    fs::remove_file(dist.path().join(format!("{asset}.sha256"))).unwrap();
    assert_prepare_refuses(dist.path(), &format!("missing release asset: {asset}"));
}

/// Behaviour 13: a plugin asset for a language that is not bundled is not part
/// of the release.
///
/// Control: replace the unexpected-file `die` with `true` - this release is
/// blessed and this fails.
#[test]
fn prepare_release_assets_refuses_an_extra_plugin_asset() {
    let dist = fake_release_dist();
    let extra = plugin_asset_name("java", HOST);
    let stage = tempfile::tempdir().unwrap();
    write_fake_plugin(stage.path(), "java", HOST);
    tar_gz(&dist.path().join(&extra), stage.path(), "java");
    write_sha256(dist.path(), &extra);
    assert_prepare_refuses(dist.path(), &format!("unexpected file in {}: {extra}", dist.path().display()));
}

/// Behaviour 14: a plugin asset holding a third file is refused for its
/// layout, even though the main archive differs from it too.
///
/// Control: delete the `-eq 2` check - the identity check refuses with
/// "hold different files" instead and this fails.
#[test]
fn prepare_release_assets_refuses_a_plugin_asset_with_an_extra_file() {
    let dist = fake_release_dist();
    repack_plugin_asset(dist.path(), "rust", HOST, |dir| {
        fs::write(dir.join("notes.txt"), "extra\n").unwrap()
    });
    assert_prepare_refuses(dist.path(), &format!("{} holds 3 file(s)", plugin_asset_name("rust", HOST)));
}

/// Behaviour 14: every entry of a plugin asset sits under `<lang>/`.
///
/// Control: delete the `*) die "... has an entry outside ..."` case - the
/// asset is then refused as holding 0 files and this fails.
#[test]
fn prepare_release_assets_refuses_a_plugin_asset_packed_under_plugins() {
    let dist = fake_release_dist();
    let asset = plugin_asset_name("go", HOST);
    let scratch = tempfile::tempdir().unwrap();
    write_fake_plugin(&scratch.path().join("plugins"), "go", HOST);
    tar_gz(&dist.path().join(&asset), scratch.path(), "plugins");
    write_sha256(dist.path(), &asset);
    assert_prepare_refuses(dist.path(), &format!("{asset} has an entry outside go/"));
}

/// Behaviour 15: an asset's manifest must declare its own language.
///
/// Control: delete the `language = "<lang>"` grep - the identity check
/// refuses with "differs from" instead and this fails.
#[test]
fn prepare_release_assets_refuses_a_plugin_asset_declaring_another_language() {
    let dist = fake_release_dist();
    repack_plugin_asset(dist.path(), "python", HOST, |dir| {
        let manifest = fs::read_to_string(dir.join("plugin.toml")).unwrap();
        fs::write(dir.join("plugin.toml"), manifest.replace("\"python\"", "\"java\"")).unwrap();
    });
    assert_prepare_refuses(
        dist.path(),
        &format!(
            "{}'s plugin.toml does not declare language = \"python\"",
            plugin_asset_name("python", HOST)
        ),
    );
}

/// Behaviour 15: an asset's manifest `command` must name the binary beside it.
///
/// Control: delete the `command` check - the identity check refuses with
/// "differs from" instead and this fails.
#[test]
fn prepare_release_assets_refuses_a_plugin_asset_whose_command_names_no_binary() {
    let dist = fake_release_dist();
    repack_plugin_asset(dist.path(), "go", HOST, |dir| {
        let manifest = fs::read_to_string(dir.join("plugin.toml")).unwrap();
        fs::write(dir.join("plugin.toml"), manifest.replace("./g-mesh-plugin-go", "./g-mesh-plugin-gone"))
            .unwrap();
    });
    assert_prepare_refuses(
        dist.path(),
        &format!("{}'s plugin.toml command names 'g-mesh-plugin-gone'", plugin_asset_name("go", HOST)),
    );
}

/// Behaviour 16: a plugin binary whose bytes differ from the main archive's
/// copy is refused, here for the Windows target, whose main archive is a zip.
///
/// Control: skip the per-file sha256 comparison loop - this release is blessed
/// and this fails.
#[test]
fn prepare_release_assets_refuses_a_tampered_plugin_asset_on_windows() {
    let dist = fake_release_dist();
    repack_plugin_asset(dist.path(), "typescript", WINDOWS, |dir| {
        fs::write(dir.join("g-mesh-plugin-typescript.exe"), "tampered\n").unwrap();
    });
    assert_prepare_refuses(
        dist.path(),
        &format!(
            "{}'s typescript/g-mesh-plugin-typescript.exe differs from plugins/typescript/g-mesh-plugin-typescript.exe in {}",
            plugin_asset_name("typescript", WINDOWS),
            main_archive_name(WINDOWS)
        ),
    );
}

/// Behaviour 16: the asset and the main archive's `plugins/<lang>/` must hold
/// the same files, here with a file only the main archive carries (the asset
/// itself is well-formed).
///
/// Control: replace the file-set comparison with `true` - the per-file loop
/// over the main archive's files finds the asset lacks one and refuses with
/// another message, and this fails.
#[test]
fn prepare_release_assets_refuses_a_plugin_asset_not_identical_to_the_main_archives_copy() {
    let dist = fake_release_dist();
    let archive = main_archive_name(HOST);
    let scratch = tempfile::tempdir().unwrap();
    untar_gz(&dist.path().join(&archive), scratch.path());
    fs::write(scratch.path().join(main_stem(HOST)).join("plugins/rust/README"), "main only\n").unwrap();
    tar_gz(&dist.path().join(&archive), scratch.path(), &main_stem(HOST));
    write_sha256(dist.path(), &archive);
    assert_prepare_refuses(
        dist.path(),
        &format!("{} and plugins/rust/ in {archive} hold different files", plugin_asset_name("rust", HOST)),
    );
}

/// An optional plugin ships only as its own asset: a main archive that also
/// carries `plugins/gdscript/` is refused, naming the asset.
///
/// Control: replace the `die` on an existing `plugins/$lang` of an optional
/// plugin with `true` - the release is blessed and this fails.
#[test]
fn prepare_release_assets_refuses_an_optional_plugin_in_the_main_archive() {
    let dist = fake_release_dist();
    let archive = main_archive_name(HOST);
    let scratch = tempfile::tempdir().unwrap();
    untar_gz(&dist.path().join(&archive), scratch.path());
    write_fake_plugin(&scratch.path().join(main_stem(HOST)).join("plugins"), "gdscript", HOST);
    tar_gz(&dist.path().join(&archive), scratch.path(), &main_stem(HOST));
    write_sha256(dist.path(), &archive);
    assert_prepare_refuses(
        dist.path(),
        &format!(
            "{archive} carries plugins/gdscript/, but gdscript is an optional plugin shipped only as {}",
            plugin_asset_name("gdscript", HOST)
        ),
    );
}

/// A stage holding every `--bundled` plugin, whose `g-mesh` stand-in passes
/// the bundled leg's checks. While `$G_MESH_PLUGIN_ROOTS_OVERRIDE` is set, its
/// reindex prints the real binary's "<lang> has no plugin installed" line for
/// each published language with a fixture directory in the project and no
/// `<lang>/plugin.toml` under the override, and still exits 0.
fn asset_smoke_stage() -> tempfile::TempDir {
    let stage = tempfile::tempdir().expect("failed to create a scratch stage");
    let langs = build_targets_query(&["--plugins"]).join(" ");
    write_executable(
        &stage.path().join("g-mesh"),
        &format!(
            r#"#!/bin/sh
if [ -n "${{G_MESH_PLUGIN_ROOTS_OVERRIDE:-}}" ]; then
	for lang in {langs}; do
		[ -d "$lang" ] || continue
		[ -f "$G_MESH_PLUGIN_ROOTS_OVERRIDE/$lang/plugin.toml" ] ||
			echo "g-mesh: $lang has no plugin installed - 1 file(s) not indexed; install it with \`g-mesh plugins install $lang\`" >&2
	done
fi
echo 'index: 5 nodes, 3 edges'
"#
        ),
    );
    for lang in build_targets_query(&["--bundled"]) {
        write_fake_plugin(&stage.path().join("plugins"), &lang, HOST);
    }
    stage
}

/// An asset dir holding a well-formed plugin asset for every bundled language
/// for `HOST`.
fn host_plugin_assets() -> tempfile::TempDir {
    let assets = tempfile::tempdir().expect("failed to create a scratch asset dir");
    let stage = tempfile::tempdir().unwrap();
    for lang in build_targets_query(&["--plugins"]) {
        write_fake_plugin(stage.path(), &lang, HOST);
        tar_gz(&assets.path().join(plugin_asset_name(&lang, HOST)), stage.path(), &lang);
    }
    assets
}

fn run_release_smoke_with_assets(stage: &Path, assets: &Path) -> Output {
    Command::new("bash")
        .arg(repo_root().join("scripts/release-smoke.sh"))
        .arg(stage)
        .arg(HOST)
        .arg(assets)
        .env("G_MESH_VERSION", FAKE_VERSION)
        .env_remove("G_MESH_PLUGIN_ROOTS_OVERRIDE")
        .output()
        .expect("failed to run bash")
}

/// The setup control for the two refusals below: with every asset present
/// and well-formed, the plugin-asset leg passes.
///
/// Control: delete the `tar -xzf` that unpacks each asset - the stand-in
/// reports every language as having no plugin installed and this fails.
#[test]
fn release_smoke_passes_the_plugin_asset_leg_with_every_asset() {
    let stage = asset_smoke_stage();
    let assets = host_plugin_assets();
    let output = run_release_smoke_with_assets(stage.path(), assets.path());
    assert!(output.status.success(), "{}", describe(&output));
    assert!(stdout_of(&output).contains("PASS (plugin-assets)"), "{}", describe(&output));
}

/// Behaviour 17: one missing plugin asset fails the leg by name, before the
/// asset leg reindexes.
///
/// Control: delete the `[ -f "$asset_dir/$asset" ]` check - `tar` fails
/// instead, with "could not unpack", and this fails.
#[test]
fn release_smoke_fails_the_plugin_asset_leg_when_one_asset_is_missing() {
    let stage = asset_smoke_stage();
    let assets = host_plugin_assets();
    let missing = assets.path().join(plugin_asset_name("rust", HOST));
    fs::remove_file(&missing).unwrap();
    let output = run_release_smoke_with_assets(stage.path(), assets.path());
    assert!(!output.status.success(), "{}", describe(&output));
    let refusal = format!("/{} ", plugin_asset_name("rust", HOST));
    assert!(
        stderr_of(&output)
            .lines()
            .any(|line| line.contains("plugin asset not found: ") && format!("{line} ").contains(&refusal)),
        "{}",
        describe(&output)
    );
    assert!(!stdout_of(&output).contains("PASS (plugin-assets)"), "{}", describe(&output));
}

/// Whether `line` matches actions/setup-go@v7's problem matcher (owner "go"),
/// `^\s*(.+\.go):(?:(\d+):(\d+):)? (.*)`, from
/// `gh api repos/actions/setup-go/contents/matchers.json?ref=v7`. The crate has
/// no `regex` dev-dependency, so this is the same check as plain string logic:
/// `.+` needs at least one character before `.go` (leading whitespace counts,
/// as `\s*` can give it back), and `.go:` must be followed by a space or by
/// `<digits>:<digits>:` and then a space.
fn matches_setup_go_problem_matcher(line: &str) -> bool {
    line.match_indices(".go:").any(|(at, found)| {
        let rest = &line[at + found.len()..];
        if at == 0 {
            return false;
        }
        if rest.starts_with(' ') {
            return true;
        }
        let mut parts = rest.splitn(3, ':');
        let (Some(row), Some(col), Some(tail)) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        digits(row) && digits(col) && tail.starts_with(' ')
    })
}

/// The matcher stand-in agrees with the real regex on the lines at stake.
#[test]
fn the_setup_go_matcher_stand_in_flags_the_old_count_line_and_not_the_new_one() {
    assert!(matches_setup_go_problem_matcher("  .go: 3 node(s)"));
    assert!(matches_setup_go_problem_matcher("==> release-smoke:   .go: 3 node(s)"));
    assert!(matches_setup_go_problem_matcher("main.go:12:3: undefined: x"));
    assert!(matches_setup_go_problem_matcher("  main.go: 3"));
    assert!(!matches_setup_go_problem_matcher("==> release-smoke:   [.go] 3 node(s)"));
    assert!(!matches_setup_go_problem_matcher("main.go:12: no column"));
    assert!(!matches_setup_go_problem_matcher(".go: at line start has no `.+` prefix"));
}

/// GM-627: the per-language count lines the smoke script prints must not read
/// as `go` compiler errors to actions/setup-go's problem matcher, which
/// annotated a passing release job with a false error for `.go: N node(s)`.
/// The per-language branch needs `sqlite3` and an `index.db`, so both are
/// stand-ins here (a `sqlite3` first on `PATH` answering 3, a `g-mesh` that
/// creates `$G_MESH_HOME/projects/p/index.db`), which also makes this run the
/// same on a machine without `sqlite3`.
///
/// Control: put the old `  .$ext: $count node(s)` format back in
/// `scripts/release-smoke.sh` - the matcher flags the `.go:` line and this
/// fails.
#[test]
fn release_smoke_count_lines_do_not_match_the_setup_go_problem_matcher() {
    let stage = tempfile::tempdir().expect("failed to create a scratch stage");
    write_executable(
        &stage.path().join("g-mesh"),
        r#"#!/bin/sh
mkdir -p "$G_MESH_HOME/projects/p"
: > "$G_MESH_HOME/projects/p/index.db"
echo 'index: 5 nodes, 3 edges'
"#,
    );
    write_executable(&stage.path().join("plugins/typescript/g-mesh-plugin-typescript"), "#!/bin/sh\n");
    let fake_bin = tempfile::tempdir().expect("failed to create a scratch bin dir");
    write_executable(&fake_bin.path().join("sqlite3"), "#!/bin/sh\necho 3\n");
    let path = format!("{}:{}", fake_bin.path().display(), std::env::var("PATH").unwrap_or_default());
    let output = Command::new("bash")
        .arg(repo_root().join("scripts/release-smoke.sh"))
        .arg(stage.path())
        .arg(HOST)
        .env("G_MESH_VERSION", FAKE_VERSION)
        .env("PATH", path)
        .env_remove("G_MESH_PLUGIN_ROOTS_OVERRIDE")
        .output()
        .expect("failed to run bash");
    assert!(output.status.success(), "{}", describe(&output));

    let (out, err) = (stdout_of(&output), stderr_of(&output));
    // Not vacuous: the per-language branch really printed its count lines.
    // Format-neutral, so a regressed format fails at the matcher check below.
    assert!(
        out.lines().any(|line| line.contains("go") && line.contains("3 node(s)")),
        "{}",
        describe(&output)
    );
    for line in out.lines().chain(err.lines()) {
        assert!(
            !matches_setup_go_problem_matcher(line),
            "setup-go matcher would annotate: {line:?}\n{}",
            describe(&output)
        );
    }
}

fn assert_asset_leg_reports_no_plugin_installed(output: &Output, lang: &str) {
    assert!(!output.status.success(), "{}", describe(output));
    assert!(
        stderr_of(output).contains("reports a language with no plugin installed (plugin-assets plugins)"),
        "{}",
        describe(output)
    );
    let stdout = stdout_of(output);
    assert!(stdout.contains(&format!("{lang} has no plugin installed")), "{}", describe(output));
    assert!(!stdout.contains("PASS (plugin-assets)"), "{}", describe(output));
}

/// Behaviour 17: an asset that unpacks to some other directory leaves its
/// language undiscovered, and the leg fails on reindex's "has no plugin
/// installed" line.
///
/// Control: delete the `has no plugin installed` grep in `smoke_reindex` -
/// the stand-in reindex exits 0 and this fails.
#[test]
fn release_smoke_fails_the_plugin_asset_leg_when_an_asset_is_not_discovered() {
    let stage = asset_smoke_stage();
    let assets = host_plugin_assets();
    let scratch = tempfile::tempdir().unwrap();
    write_fake_plugin(scratch.path(), "rust-misnamed", HOST);
    tar_gz(&assets.path().join(plugin_asset_name("rust", HOST)), scratch.path(), "rust-misnamed");
    let output = run_release_smoke_with_assets(stage.path(), assets.path());
    assert_asset_leg_reports_no_plugin_installed(&output, "rust");
}

/// Behaviour 17: an asset that unpacks to its language directory but holds
/// no manifest leaves that language undiscovered, and the leg fails.
///
/// Control: delete the `has no plugin installed` grep in `smoke_reindex` -
/// the stand-in reindex exits 0 and this fails.
#[test]
fn release_smoke_fails_the_plugin_asset_leg_when_an_asset_holds_no_manifest() {
    let stage = asset_smoke_stage();
    let assets = host_plugin_assets();
    let scratch = tempfile::tempdir().unwrap();
    fs::create_dir_all(scratch.path().join("rust")).unwrap();
    fs::write(scratch.path().join("rust/README"), "no manifest\n").unwrap();
    tar_gz(&assets.path().join(plugin_asset_name("rust", HOST)), scratch.path(), "rust");
    let output = run_release_smoke_with_assets(stage.path(), assets.path());
    assert_asset_leg_reports_no_plugin_installed(&output, "rust");
}

// ---------------------------------------------------------------------------
// .github/workflows/release.yml
// ---------------------------------------------------------------------------

/// Behaviour 9: release runners no longer install Node, record a Node version,
/// or report a "Node runtime inside" column - no artifact embeds one.
///
/// Control: re-add an `actions/setup-node` step - this fails.
#[test]
fn the_release_workflow_sets_up_and_reports_no_node_runtime() {
    let workflow = fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    for forbidden in ["actions/setup-node", "echo \"node=", "Node runtime inside"] {
        assert!(!workflow.contains(forbidden), "release.yml still contains {forbidden:?}");
    }
}

fn release_workflow() -> String {
    fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap()
}

/// The text of job `name` in `workflow`: from its `  name:` key to the next
/// line at the jobs' own indentation (another job, or a comment above one).
fn job_block<'a>(workflow: &'a str, name: &str) -> &'a str {
    let header = format!("\n  {name}:\n");
    let start = workflow.find(&header).unwrap_or_else(|| panic!("release.yml has no job {name:?}")) + 1;
    let body_start = start + header.len() - 1;
    let end = workflow[body_start..]
        .match_indices('\n')
        .map(|(i, _)| body_start + i + 1)
        .find(|&line| {
            let rest = &workflow[line..];
            rest.starts_with("  ") && !rest[2..].starts_with([' ', '\n'])
        })
        .unwrap_or(workflow.len());
    &workflow[start..end]
}

/// The text of the step named `name` in `job`: from its `- name:` line to the
/// next step or the end of the job.
fn step_block<'a>(job: &'a str, name: &str) -> &'a str {
    let header = format!("      - name: {name}\n");
    let start = job.find(&header).unwrap_or_else(|| panic!("job has no step {name:?}"));
    let body_start = start + header.len();
    let end = job[body_start..].find("\n      - ").map_or(job.len(), |i| body_start + i + 1);
    &job[start..end]
}

const PUBLISH_STEP: &str = "Create, verify and publish the Release";
const UNDRAFT: &str = r#"gh release edit "$tag" --draft=false --latest"#;

fn position(haystack: &str, needle: &str) -> usize {
    haystack.find(needle).unwrap_or_else(|| panic!("{needle:?} not found in:\n{haystack}"))
}

/// `publish` runs only on a version tag, and only when
/// every `build` leg succeeded (every row `release-targets` gave it).
///
/// Control: drop `&& startsWith(github.ref, 'refs/tags/v')` - this fails.
#[test]
fn the_publish_job_runs_only_for_a_version_tag_once_every_build_succeeded() {
    let workflow = release_workflow();
    let job = job_block(&workflow, "publish");
    assert!(job.contains("\n    needs: [build, release-targets]\n"), "publish no longer needs build:\n{job}");
    assert!(
        job.contains(
            "\n    if: ${{ !cancelled() && needs.build.result == 'success' && startsWith(github.ref, 'refs/tags/v') }}\n"
        ),
        "publish lost its tag/build gate:\n{job}"
    );
}

/// A new Release is created as a draft, so it is never
/// public while its assets are still uploading.
///
/// Control: remove `--draft` from `gh release create` - this fails.
#[test]
fn the_publish_step_creates_a_new_release_as_a_draft() {
    let workflow = release_workflow();
    let step = step_block(job_block(&workflow, "publish"), PUBLISH_STEP);
    let create = &step[position(step, r#"gh release create "$tag""#)..];
    let create = &create[..position(create, "\n          fi\n")];
    assert!(create.contains("--draft"), "gh release create no longer passes --draft:\n{create}");
}

/// After create/upload the step undrafts the
/// Release and marks it latest, but only after the uploaded asset count
/// matched the upload list; a mismatch exits before the undraft.
///
/// Controls: drop `--latest`, or move the undraft above the count check, or
/// compare the count to anything but `${#assets[@]}` - each fails this.
#[test]
fn the_publish_step_publishes_only_after_the_uploaded_count_matches_the_list() {
    let workflow = release_workflow();
    let step = step_block(job_block(&workflow, "publish"), PUBLISH_STEP);
    let create = position(step, r#"gh release create "$tag""#);
    let count = position(step, r#"uploaded="$(gh release view "$tag" --json assets --jq '.assets|length')""#);
    let check = position(step, r#"if [ "$uploaded" != "${#assets[@]}" ]; then"#);
    let bail = check + position(&step[check..], "exit 1");
    let undraft = position(step, UNDRAFT);
    assert!(
        create < count && count < check && check < bail && bail < undraft,
        "expected create < count < check < exit 1 < undraft, got {create} {count} {check} {bail} {undraft}:\n{step}"
    );
    assert_eq!(step.matches("gh release edit").count(), 1, "one undraft only:\n{step}");
}

/// Only a draft is undrafted, so a re-run leaves a
/// Release that is already public (and its latest flag) alone.
///
/// Control: unwrap the undraft from its `isDraft` guard - this fails.
#[test]
fn the_publish_step_undrafts_only_a_release_that_is_still_a_draft() {
    let workflow = release_workflow();
    let step = step_block(job_block(&workflow, "publish"), PUBLISH_STEP);
    let lookup = r#"draft="$(gh release view "$tag" --json isDraft --jq .isDraft)""#;
    let guard = r#"if [ "$draft" = "true" ]; then"#;
    let expected = format!("{lookup}\n          {guard}\n            {UNDRAFT}\n          fi\n");
    assert!(step.contains(&expected), "the undraft is not guarded by isDraft == true:\n{step}");
}

/// `cut-release.sh` no longer asks the user to publish a
/// draft; both of its endings point at the published release of the tag.
///
/// Control: restore "Review and publish the draft release" - this fails.
#[test]
fn cut_release_points_at_the_published_release_instead_of_a_draft() {
    let script = fs::read_to_string(repo_root().join("scripts/cut-release.sh")).unwrap();
    assert!(
        !script.to_lowercase().contains("publish the draft"),
        "cut-release.sh still asks to publish a draft"
    );
    assert_eq!(
        script.matches("Check the published release: https://github.com/$slug/releases/tag/$tag\"").count(),
        2,
        "both endings of cut-release.sh must point at the published release"
    );
}

/// `install-latest` runs after `publish` (or on a manual
/// run), and both PowerShell legs fail when releases/latest is not the tag
/// this run published.
///
/// Controls: set `needs: build`, or delete the tag assertion from one leg -
/// each fails this.
#[test]
fn install_latest_runs_after_publish_and_asserts_latest_is_the_tag() {
    let workflow = release_workflow();
    let job = job_block(&workflow, "install-latest");
    assert!(job.contains("\n    needs: publish\n"), "install-latest no longer needs publish:\n{job}");
    assert!(
        job.contains(
            "\n    if: ${{ !cancelled() && (github.event_name == 'workflow_dispatch' || needs.publish.result == 'success') }}\n"
        ),
        "install-latest lost its dispatch-or-publish gate:\n{job}"
    );
    for name in [
        "README one-liner under PowerShell 7 (pwsh)",
        "README one-liner under Windows PowerShell 5.1 (powershell)",
    ] {
        let step = step_block(job, name);
        let read = position(step, "releases/latest");
        let assert = position(
            step,
            "if ($env:GITHUB_REF_TYPE -eq 'tag' -and $latest -ne $env:GITHUB_REF_NAME.TrimStart('v')) {",
        );
        let throw = assert + position(&step[assert..], "throw \"releases/latest is $latest");
        assert!(read < assert && assert < throw, "{name} does not assert latest == the tag:\n{step}");
    }
}

/// The plugin languages a line names as list items: whole words, outside a
/// `#` comment and outside double-quoted text (messages, which may name them
/// in prose).
fn plugin_languages_listed_on(line: &str, languages: &[String]) -> Vec<String> {
    let code = line.split(" #").next().unwrap_or("");
    if code.trim_start().starts_with('#') {
        return Vec::new();
    }
    let unquoted: String = code.split('"').step_by(2).collect::<Vec<_>>().join(" ");
    let words: BTreeSet<&str> =
        unquoted.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).collect();
    languages.iter().filter(|lang| words.contains(lang.as_str())).cloned().collect()
}

/// release.yml reads the plugin list from `build-targets.sh --plugins`: no
/// line of it lists two or more plugin languages itself.
///
/// Control: restore `foreach ($lang in @('typescript', 'go', 'rust', 'python', 'gdscript'))`
/// in the install-latest job - this fails.
#[test]
fn the_release_workflow_lists_no_plugin_languages_of_its_own() {
    let languages = build_targets_query(&["--plugins"]);
    let probe = "foreach ($lang in @('typescript', 'go', 'rust', 'python', 'gdscript')) {";
    assert_eq!(
        plugin_languages_listed_on(probe, &languages).len(),
        languages.len(),
        "the probe must be seen"
    );
    let workflow = release_workflow();
    let listing: Vec<String> = workflow
        .lines()
        .enumerate()
        .filter(|(_, line)| plugin_languages_listed_on(line, &languages).len() >= 2)
        .map(|(i, line)| format!("{}: {line}", i + 1))
        .collect();
    assert!(listing.is_empty(), "release.yml lists plugin languages itself:\n{}", listing.join("\n"));
}
