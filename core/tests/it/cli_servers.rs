//! `g-mesh servers`, `g-mesh status` and `g-mesh plugins install` as a person
//! runs them, against a controlled machine: an empty `PATH` (or one with a
//! fake `node` / `rustup` on it), a scratch `HOME`, a scratch managed
//! directory, and a stand-in HTTP proxy that counts connections and answers
//! none. No test reaches the network: a download attempt shows up as a
//! connection to the proxy, and fails.
//!
//! Unix only: the fakes are shell scripts and the prompt tests need a
//! pseudo-terminal.
#![cfg(unix)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

/// A TCP listener that counts the connections made to it and answers none:
/// the HTTP proxy every download of the binary under test is sent through.
struct Proxy {
    port: u16,
    hits: Arc<AtomicUsize>,
}

impl Proxy {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the stand-in proxy");
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        Self { port, hits }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

/// One scratch machine: its home, its managed directory, a `PATH` directory
/// the test fills, and the proxy.
struct Machine {
    _root: tempfile::TempDir,
    home: PathBuf,
    servers: PathBuf,
    bin: PathBuf,
    tmp: PathBuf,
    work: PathBuf,
    proxy: Proxy,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            dir.canonicalize().unwrap()
        };
        let (home, servers, bin, tmp, work) =
            (make("home"), make("servers"), make("bin"), make("tmp"), make("work"));
        Self { _root: root, home, servers, bin, tmp, work, proxy: Proxy::start() }
    }

    /// `g-mesh <args>` with nothing of the caller's environment but what is
    /// set here; `PATH` is this machine's `bin` directory alone.
    fn command(&self, args: &[&str]) -> Command {
        let proxy = format!("http://127.0.0.1:{}", self.proxy.port);
        let mut command = Command::new(BIN);
        command
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", &self.bin)
            .env("TMPDIR", &self.tmp)
            .env("G_MESH_SERVERS_DIR", &self.servers)
            .env("G_MESH_PLUGIN_ROOTS_OVERRIDE", self.home.join("plugin-root"))
            .current_dir(&self.work);
        for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            command.env(name, &proxy);
        }
        command
    }

    fn run(&self, args: &[&str]) -> Out {
        Out::of(self.command(args).stdin(Stdio::null()).output().expect("run g-mesh"))
    }

    /// An executable script named `name` on this machine's `PATH`.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin.join(name);
        write_script(&path, body);
        path
    }
}

fn write_script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Out {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Out {
    fn of(output: std::process::Output) -> Self {
        Self {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// The managed directory

#[test]
fn a_relative_servers_directory_is_refused() {
    let machine = Machine::new();
    let output = Out::of(
        machine
            .command(&["servers", "status", "go"])
            .env("G_MESH_SERVERS_DIR", "relative/servers")
            .stdin(Stdio::null())
            .output()
            .unwrap(),
    );

    assert!(!output.status.success(), "{}", output.all());
    assert!(output.stderr.contains("must be an absolute path"), "{}", output.all());
}

// ---------------------------------------------------------------------------
// Node: always our own

/// A Node on `PATH` does not stop the managed Node from being installed: the
/// daemon is often started with another `PATH`.
///
/// *Control:* in `servers::ensure_node`, accept a `path_node()` >= 18 before
/// installing -> the output says "using ... from PATH" and no download is
/// attempted, so this fails.
#[test]
fn installing_python_downloads_the_managed_node_although_node_is_on_path() {
    let machine = Machine::new();
    machine.script("node", "echo v22.99.0");

    let output = machine.run(&["servers", "install", "python"]);

    let all = output.all();
    // nodejs.org publishes a build for these targets (servers/pins.rs NODE_FILES);
    // only elsewhere does a PATH Node stand in.
    let has_node_build = cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows"))
        && cfg!(any(target_arch = "aarch64", target_arch = "x86_64"));
    if !has_node_build {
        return;
    }
    assert!(!all.contains("publishes no Node build"), "this platform has a pinned Node build: {all}");
    assert!(!output.status.success(), "no network, so the download fails: {all}");
    assert!(output.stdout.contains("node: installing"), "{all}");
    assert!(!all.contains("from PATH"), "the PATH Node is not what gets used: {all}");
    assert!(machine.proxy.hits() >= 1, "a download of the managed Node was attempted: {all}");
    assert!(all.contains("could not download"), "{all}");
    assert!(
        names(&machine.servers.join("node")).is_empty(),
        "a failed download leaves no node directory: {:?}",
        names(&machine.servers.join("node"))
    );
}

// ---------------------------------------------------------------------------
// A wrong digest leaves nothing usable

/// A corrupt rust-analyzer download is rejected: both digests are printed,
/// the command fails, and the managed directory holds nothing to run.
///
/// *Control:* make `servers::obtain` accept any digest -> the install
/// succeeds and a version directory appears.
#[test]
fn a_corrupt_server_file_is_rejected_and_nothing_usable_is_left() {
    let machine = Machine::new();
    let from = tempfile::tempdir().unwrap();

    // No rustup on PATH, so rust-analyzer comes from the pinned release; the
    // empty --from names the file it looks for.
    let first = machine.run(&["servers", "install", "rust", "--from", from.path().to_str().unwrap()]);
    let all = first.all();
    if all.contains("publishes no build") {
        return;
    }
    let file = all
        .split("has no ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("--from names the file it needs: {all}"))
        .to_string();
    assert!(!first.status.success());

    fs::write(from.path().join(&file), b"this is not rust-analyzer").unwrap();
    let second = machine.run(&["servers", "install", "rust", "--from", from.path().to_str().unwrap()]);

    let all = second.all();
    assert!(!second.status.success(), "{all}");
    assert!(all.contains("digest mismatch"), "{all}");
    assert!(all.contains("expected: sha256 ") && all.contains("actual:   sha256 "), "{all}");
    assert!(all.contains("nothing was installed"), "{all}");
    assert_eq!(
        names(&machine.servers.join("rust-analyzer")),
        Vec::<String>::new(),
        "no version directory and no staging directory"
    );
    let status = machine.run(&["servers", "status", "rust"]);
    assert!(status.stdout.contains("rust: "), "{}", status.all());
    assert!(status.stdout.contains("semantic tier MISSING"), "{}", status.all());
}

// ---------------------------------------------------------------------------
// Status

#[test]
fn servers_status_says_when_a_managed_server_has_no_node_to_run_it() {
    let machine = Machine::new();
    let script = machine.servers.join("pyright/1.0.0/node_modules/pyright/langserver.index.js");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(&script, "").unwrap();

    let without = machine.run(&["servers", "status", "python"]);
    assert!(without.status.success(), "{}", without.all());
    assert!(without.stdout.contains("node: missing"), "{}", without.stdout);
    assert!(
        without.stdout.contains("semantic tier MISSING (no Node 18 or newer for pyright)"),
        "{}",
        without.stdout
    );

    let node = machine.servers.join("node/22.24.0/bin/node");
    fs::create_dir_all(node.parent().unwrap()).unwrap();
    fs::write(&node, "").unwrap();
    let with = machine.run(&["servers", "status", "python"]);
    assert!(with.stdout.contains("pyright 1.0.0 (g-mesh managed"), "{}", with.stdout);
    assert!(with.stdout.contains("the pin is newer: run g-mesh servers install python"), "{}", with.stdout);
}

/// `g-mesh status` (the light mode) carries the same facts as text and JSON:
/// each language, where its server is found, and the fix when it is missing.
#[test]
fn g_mesh_status_lists_the_language_servers_in_text_and_json() {
    let machine = Machine::new();
    let script = machine.servers.join("pyright/1.0.0/node_modules/pyright/langserver.index.js");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::write(&script, "").unwrap();
    let node = machine.servers.join("node/22.24.0/bin/node");
    fs::create_dir_all(node.parent().unwrap()).unwrap();
    fs::write(&node, "").unwrap();

    let text = machine.run(&["status"]);
    assert!(text.status.success(), "{}", text.all());
    assert!(
        text.stdout.contains(&format!("language servers: {}", machine.servers.display())),
        "{}",
        text.stdout
    );
    assert!(
        text.stdout.contains("    typescript: MISSING - run g-mesh servers install typescript"),
        "{}",
        text.stdout
    );
    assert!(text.stdout.contains("    python: pyright 1.0.0 (g-mesh managed"), "{}", text.stdout);

    let json = machine.run(&["status", "--json"]);
    assert!(json.status.success(), "{}", json.all());
    let value: serde_json::Value = serde_json::from_str(&json.stdout).expect("--json prints JSON");
    let servers = &value["languageServers"];
    assert_eq!(servers["dir"], machine.servers.display().to_string());
    let row = |language: &str| {
        servers["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["language"] == language)
            .unwrap_or_else(|| panic!("no row for {language}: {servers}"))
            .clone()
    };
    assert_eq!(row("python")["found"], "managed");
    assert_eq!(row("python")["current"], false);
    assert_eq!(row("python")["fix"], "run g-mesh servers install python");
    assert_eq!(row("typescript")["found"], "missing");
    assert!(row("typescript")["path"].is_null());
    assert_eq!(row("typescript")["fix"], "run g-mesh servers install typescript");
    assert_eq!(row("go")["found"], "missing");
    assert_eq!(row("go")["fix"], "install Go (https://go.dev/dl/)");
}

// ---------------------------------------------------------------------------
// TypeScript: which server `servers status` reports (GM-518)

/// The typescript line of `servers status typescript`.
fn typescript_line(machine: &Machine) -> String {
    let out = machine.run(&["servers", "status", "typescript"]);
    assert!(out.status.success(), "{}", out.all());
    out.stdout
        .lines()
        .find(|line| line.trim_start().starts_with("typescript:"))
        .unwrap_or_else(|| panic!("a typescript line: {}", out.all()))
        .to_string()
}

/// **GM-518, the order.** On `PATH` a TypeScript 7 `tsc` is the server the
/// plugin runs ahead of `tsgo` and vtsls, so it is the one reported; a
/// TypeScript 5 `tsc` is passed over, as the plugin passes it over. With
/// both `tsc` 7 and `tsgo`, the `tsc` is the one named.
///
/// Controls: in `typescript_presence`, move the `tsc` block after the `tsgo`
/// one (the third case names `tsgo`); drop the `is_native_tsc_version` test
/// (the second case names `tsc`).
#[test]
fn servers_status_reports_a_tsc_7_before_tsgo_and_vtsls_and_skips_an_older_tsc() {
    let machine = Machine::new();
    let vtsls = machine.script("vtsls", "echo 0.3.0");
    let tsc = machine.script("tsc", "echo 'Version 7.1.2'");

    let line = typescript_line(&machine);
    assert!(line.contains(&format!("(PATH, {})", tsc.display())), "tsc 7 before vtsls: {line}");
    assert!(line.contains("tsgo Version 7.1.2"), "{line}");

    machine.script("tsc", "echo 'Version 5.9.3'");
    let line = typescript_line(&machine);
    assert!(line.contains(&format!("(PATH, {})", vtsls.display())), "tsc 5 is passed over: {line}");

    machine.script("tsc", "echo 'Version 7.1.2'");
    let tsgo = machine.script("tsgo", "echo 'Version 7.0.0-dev'");
    let line = typescript_line(&machine);
    assert!(line.contains(&format!("(PATH, {})", tsc.display())), "tsc ahead of tsgo: {line}");
    fs::remove_file(&tsc).unwrap();
    let line = typescript_line(&machine);
    assert!(line.contains(&format!("(PATH, {})", tsgo.display())), "tsgo ahead of vtsls: {line}");
}

/// A managed native server is reported ahead of a `tsc` 7 and a `vtsls` on
/// `PATH`, and the quick probe (`g-mesh status`, the MCP instructions) starts
/// no process, so it does not count a `tsc` on `PATH` at all.
///
/// Controls: in `typescript_presence`, check `PATH` before the managed
/// directory (the first assertion names the `tsc`); drop the
/// `probe == Probe::Full` condition on the `tsc` block (the quick row is
/// not `missing`).
#[test]
fn a_managed_native_server_comes_first_and_the_quick_probe_ignores_a_tsc() {
    let machine = Machine::new();
    machine.script("tsc", "echo 'Version 7.1.2'");
    machine.script("vtsls", "echo 0.3.0");

    let json = machine.run(&["status", "--json"]);
    assert!(json.status.success(), "{}", json.all());
    let value: serde_json::Value = serde_json::from_str(&json.stdout).expect("--json prints JSON");
    let typescript = |value: &serde_json::Value| {
        value["languageServers"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["language"] == "typescript")
            .unwrap()
            .clone()
    };
    assert_eq!(typescript(&value)["found"], "path", "only the plain `vtsls` is found without running it");
    fs::remove_file(machine.bin.join("vtsls")).unwrap();
    let json = machine.run(&["status", "--json"]);
    let value: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(typescript(&value)["found"], "missing", "a `tsc` is not run by the quick probe: {value}");

    let Some(platform) = g_mesh::testkit::language_servers::ts_native_platform() else { return };
    let exe = if cfg!(windows) { "tsc.exe" } else { "tsc" };
    let version = g_mesh::testkit::cli::PINS.ts_native;
    let binary = machine
        .servers
        .join("tsgo")
        .join(version)
        .join(format!("node_modules/@typescript/typescript-{platform}/lib/{exe}"));
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, "").unwrap();
    let line = typescript_line(&machine);
    assert!(line.contains(&format!("tsgo {version} (g-mesh managed, {})", binary.display())), "{line}");
}

// ---------------------------------------------------------------------------
// rustup: the plugin's toolchain, not the working directory's

const FAKE_RUSTUP: &str = r#"
echo "$(pwd -P)|$*" >> "$FAKE_LOG"
case "$1" in
--version) echo "rustup 1.0.0" ;;
default)
	[ -n "$FAKE_NO_DEFAULT" ] && exit 1
	if [ -f "$PWD/rust-toolchain.toml" ]; then echo "nightly-override (default)"; else echo "stable-test (default)"; fi ;;
which)
	[ -n "$FAKE_RA" ] && echo "$FAKE_RA" || exit 1 ;;
component) exit 0 ;;
esac
"#;

fn log_lines(log: &Path) -> Vec<String> {
    fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect()
}

/// rust-analyzer is looked up in the toolchain the Rust plugin would run
/// (`rustup default` asked from the temp directory), though the working
/// directory has a `rust-toolchain.toml` that names another.
///
/// *Control:* run `rustup default` in the current directory (drop
/// `current_dir(temp_dir)` in `rustup_command`) -> the log shows
/// `nightly-override`.
#[test]
fn rust_analyzer_is_asked_of_the_plugins_toolchain_not_the_working_directorys() {
    let machine = Machine::new();
    let log = machine.home.join("rustup.log");
    machine.script("rustup", FAKE_RUSTUP);
    let ra = machine.home.join("fake-ra");
    write_script(&ra, "echo rust-analyzer 9.9.9");
    fs::write(machine.work.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"nightly\"\n").unwrap();

    let output = Out::of(
        machine
            .command(&["servers", "status", "rust"])
            .env("FAKE_LOG", &log)
            .env("FAKE_RA", &ra)
            .stdin(Stdio::null())
            .output()
            .unwrap(),
    );

    assert!(output.status.success(), "{}", output.all());
    let lines = log_lines(&log);
    let temp = machine.tmp.display().to_string();
    assert!(
        lines.iter().any(|line| line == &format!("{temp}|default")),
        "`rustup default` is asked from the temp directory, not the project: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.ends_with("|which --toolchain stable-test rust-analyzer")),
        "and the component is looked for in that toolchain: {lines:?}"
    );
    assert!(!lines.iter().any(|line| line.contains("nightly-override")), "{lines:?}");
    assert!(output.stdout.contains("rust-analyzer 9.9.9 (rustup, "), "{}", output.stdout);
}

/// The install side: `rustup component add` names the same toolchain, and
/// with rustup but no default toolchain the pinned download is used.
#[test]
fn installing_rust_adds_the_component_to_that_toolchain_or_downloads_without_one() {
    let machine = Machine::new();
    let log = machine.home.join("rustup.log");
    machine.script("rustup", FAKE_RUSTUP);
    fs::write(machine.work.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"nightly\"\n").unwrap();

    let with_toolchain = Out::of(
        machine
            .command(&["servers", "install", "rust"])
            .env("FAKE_LOG", &log)
            .stdin(Stdio::null())
            .output()
            .unwrap(),
    );

    assert!(
        with_toolchain
            .stdout
            .contains("running `rustup component add --toolchain stable-test rust-analyzer rust-src`"),
        "{}",
        with_toolchain.all()
    );
    assert!(
        log_lines(&log)
            .iter()
            .any(|line| line.ends_with("|component add --toolchain stable-test rust-analyzer rust-src")),
        "{:?}",
        log_lines(&log)
    );
    assert_eq!(machine.proxy.hits(), 0, "the rustup route downloads nothing itself");

    let from = tempfile::tempdir().unwrap();
    let without = Out::of(
        machine
            .command(&["servers", "install", "rust", "--from", from.path().to_str().unwrap()])
            .env("FAKE_LOG", &log)
            .env("FAKE_NO_DEFAULT", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap(),
    );
    if !without.all().contains("publishes no build") {
        assert!(
            without.stdout.contains("rust-analyzer: no rustup toolchain; installing release"),
            "{}",
            without.all()
        );
    }
}

/// The light probe (`g-mesh status`, the MCP instructions) finds rust-analyzer
/// by file checks in the plugin's toolchain only, `toolchains/<name>` or
/// `<name>-<host>`, with rustup's own settings or `RUSTUP_TOOLCHAIN`.
#[test]
fn the_quick_probe_reads_the_plugins_toolchain_directory_and_no_other() {
    let machine = Machine::new();
    let rustup_home = machine.home.join("rustup-home");
    for toolchain in ["stable-x86_64-test", "nightly-x86_64-test"] {
        let binary = rustup_home.join("toolchains").join(toolchain).join("bin/rust-analyzer");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(binary, "").unwrap();
    }
    fs::write(rustup_home.join("settings.toml"), "default_toolchain = \"stable\"\nversion = \"12\"\n")
        .unwrap();
    let status = |envs: &[(&str, &str)]| -> serde_json::Value {
        let mut command = machine.command(&["status", "--json"]);
        command.env("RUSTUP_HOME", &rustup_home).stdin(Stdio::null());
        for (name, value) in envs {
            command.env(name, value);
        }
        let output = Out::of(command.output().unwrap());
        assert!(output.status.success(), "{}", output.all());
        let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
        value["languageServers"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["language"] == "rust")
            .unwrap()
            .clone()
    };

    let stable = status(&[]);
    assert_eq!(stable["found"], "rustup", "{stable}");
    assert!(stable["path"].as_str().unwrap().contains("toolchains/stable-x86_64-test/"), "{stable}");

    let nightly = status(&[("RUSTUP_TOOLCHAIN", "nightly")]);
    assert!(nightly["path"].as_str().unwrap().contains("toolchains/nightly-x86_64-test/"), "{nightly}");

    // A default toolchain without the component is a missing server, even
    // though another toolchain has one.
    fs::create_dir_all(rustup_home.join("toolchains/beta-x86_64-test/bin")).unwrap();
    let beta = status(&[("RUSTUP_TOOLCHAIN", "beta")]);
    assert_eq!(beta["found"], "missing", "{beta}");
    assert_eq!(beta["fix"], "run g-mesh servers install rust");
}

// ---------------------------------------------------------------------------
// plugins install: --with-server, --no-server, and the prompt

fn python_plugin_dir(machine: &Machine) -> PathBuf {
    let dir = machine.home.join("src").join("python");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("plugin.toml"),
        format!(
            "[plugin]\nlanguage = \"python\"\nprotocol_version = {}\nplugin_version = \"1.0.0\"\n\n\
             [plugin.spawn]\ncommand = \"node\"\n\n[plugin.languages]\nextensions = [\".py\"]\n",
            g_mesh::testkit::protocol::types::CURRENT_PROTOCOL_VERSION
        ),
    )
    .unwrap();
    dir
}

const MISSING_LINE: &str = "python: plugin ok, semantic tier MISSING - run g-mesh servers install python";

fn plugin_installed(machine: &Machine) -> bool {
    machine.home.join("plugin-root/python/plugin.toml").is_file()
}

#[test]
fn no_server_never_installs_one_and_says_what_is_missing() {
    let machine = Machine::new();
    let plugin = python_plugin_dir(&machine);

    let output = machine.run(&["plugins", "install", "--from", plugin.to_str().unwrap(), "--no-server"]);

    assert!(output.status.success(), "{}", output.all());
    assert!(output.stdout.contains(MISSING_LINE), "{}", output.stdout);
    assert_eq!(machine.proxy.hits(), 0, "nothing was downloaded");
    assert!(plugin_installed(&machine));
}

/// Without a terminal and without a flag nothing is asked and nothing is
/// installed. (Piped stdin at end of input stands for a script.)
#[test]
fn without_a_terminal_no_prompt_is_shown_and_no_server_is_installed() {
    let machine = Machine::new();
    let plugin = python_plugin_dir(&machine);

    let output = machine.run(&["plugins", "install", "--from", plugin.to_str().unwrap()]);

    assert!(output.status.success(), "{}", output.all());
    assert!(!output.stdout.contains("[Y/n]"), "{}", output.stdout);
    assert!(output.stdout.contains(MISSING_LINE), "{}", output.stdout);
    assert_eq!(machine.proxy.hits(), 0);
}

/// *Control:* ignore `with_server` in the `ServerChoice` match -> nothing is
/// attempted and the proxy sees no connection.
#[test]
fn with_server_installs_the_server_and_a_failed_install_fails_the_command_not_the_plugin() {
    let machine = Machine::new();
    let plugin = python_plugin_dir(&machine);

    let output = machine.run(&["plugins", "install", "--from", plugin.to_str().unwrap(), "--with-server"]);

    assert!(!output.status.success(), "no network: {}", output.all());
    assert!(machine.proxy.hits() >= 1, "a download was attempted: {}", output.all());
    assert!(
        output.stderr.contains("the python plugin is installed, but its language server is not"),
        "{}",
        output.all()
    );
    assert!(plugin_installed(&machine), "the plugin stays installed");
    assert!(
        output.stdout.lines().any(|line| line.starts_with("python: plugin ok")),
        "the line is printed anyway"
    );
}

#[test]
fn the_two_flags_conflict() {
    let machine = Machine::new();
    let plugin = python_plugin_dir(&machine);
    let output = machine.run(&[
        "plugins",
        "install",
        "--from",
        plugin.to_str().unwrap(),
        "--with-server",
        "--no-server",
    ]);
    assert_eq!(output.status.code(), Some(2), "{}", output.all());
    assert!(!plugin_installed(&machine));
}

#[test]
fn a_language_with_no_server_of_ours_prints_no_server_line() {
    let machine = Machine::new();
    let dir = machine.home.join("src").join("toylang");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("plugin.toml"),
        format!(
            "[plugin]\nlanguage = \"toylang\"\nprotocol_version = {}\nplugin_version = \"1.0.0\"\n\n\
             [plugin.spawn]\ncommand = \"node\"\n\n[plugin.languages]\nextensions = [\".toy\"]\n",
            g_mesh::testkit::protocol::types::CURRENT_PROTOCOL_VERSION
        ),
    )
    .unwrap();

    let output = machine.run(&["plugins", "install", "--from", dir.to_str().unwrap(), "--with-server"]);

    assert!(output.status.success(), "{}", output.all());
    assert!(!output.stdout.contains("semantic tier"), "{}", output.stdout);
    assert_eq!(machine.proxy.hits(), 0);
}

// The prompt: asked only with a terminal on stdin and on stdout.

/// A pseudo-terminal pair as owned descriptors.
fn pty() -> (OwnedFd, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: both out-pointers are valid, the other arguments may be null.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
    // SAFETY: openpty returned two fresh descriptors that nothing else owns.
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

/// What a `plugins install` run with the given terminals printed.
struct Ran {
    status: ExitStatus,
    /// Everything on stdout (the terminal's copy when stdout is one).
    stdout: String,
    stderr: String,
}

/// Runs `plugins install --from <python plugin>` with a terminal on stdin
/// and/or stdout, and types `answer` once the prompt has appeared (when it
/// is expected). Bounded: a hang is killed after a minute.
fn plugins_install(machine: &Machine, stdin_tty: bool, stdout_tty: bool, answer: &[u8]) -> Ran {
    let plugin = python_plugin_dir(machine);
    let mut command = machine.command(&["plugins", "install", "--from", plugin.to_str().unwrap()]);

    let (master, slave) = pty();
    let master_for_reads = master.try_clone().unwrap();
    let typed = Arc::new(Mutex::new(Vec::<u8>::new()));
    if stdin_tty {
        command.stdin(Stdio::from(slave.try_clone().unwrap()));
    } else {
        command.stdin(Stdio::null());
    }
    if stdout_tty {
        command.stdout(Stdio::from(slave.try_clone().unwrap()));
    } else {
        command.stdout(Stdio::piped());
    }
    command.stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn g-mesh");
    // The command holds copies of the terminal's slave side; while any copy
    // is open, reading the master side never reaches the end.
    drop(command);
    drop(slave);

    let screen = Arc::clone(&typed);
    let reader = std::thread::spawn(move || {
        let mut file = File::from(master_for_reads);
        let mut buffer = [0u8; 4096];
        while let Ok(n) = file.read(&mut buffer) {
            if n == 0 {
                break;
            }
            screen.lock().unwrap().extend_from_slice(&buffer[..n]);
        }
    });

    if stdin_tty && stdout_tty {
        let started = Instant::now();
        while !String::from_utf8_lossy(&typed.lock().unwrap()).contains("[Y/n]") {
            if child.try_wait().unwrap().is_some() || started.elapsed() > Duration::from_secs(30) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        File::from(master.try_clone().unwrap()).write_all(answer).unwrap();
    }

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            panic!("g-mesh plugins install did not exit; the prompt hung");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut piped_out = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut piped_out);
    }
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    drop(master);
    let _ = reader.join();
    let terminal = String::from_utf8_lossy(&typed.lock().unwrap()).replace('\r', "");
    Ran { status, stdout: if stdout_tty { terminal } else { piped_out }, stderr }
}

/// *Control:* ask when only stdin is a terminal (drop the `is_terminal` check
/// of stdout in `plugin_install::install`) -> `d` below shows a prompt in a
/// piped stdout; treat end of input as yes -> `b` installs.
#[test]
fn the_prompt_needs_a_terminal_on_stdin_and_on_stdout_and_end_of_input_is_no() {
    // a. both terminals, "n": asked, declined.
    let machine = Machine::new();
    let a = plugins_install(&machine, true, true, b"n\n");
    assert!(a.status.success(), "{}{}", a.stdout, a.stderr);
    assert!(a.stdout.contains("[Y/n]"), "asked: {}", a.stdout);
    assert!(a.stdout.contains(MISSING_LINE), "{}", a.stdout);
    assert_eq!(machine.proxy.hits(), 0, "declined means nothing downloaded");

    // b. both terminals, Ctrl-D at the start of a line: end of input is "no".
    let machine = Machine::new();
    let b = plugins_install(&machine, true, true, b"\x04");
    assert!(b.status.success(), "{}{}", b.stdout, b.stderr);
    assert!(b.stdout.contains("[Y/n]"), "{}", b.stdout);
    assert!(b.stdout.contains(MISSING_LINE), "{}", b.stdout);
    assert_eq!(machine.proxy.hits(), 0, "end of input is no");

    // c. both terminals, "y" and an empty line: yes, the install is attempted.
    for answer in [&b"y\n"[..], &b"\n"[..]] {
        let machine = Machine::new();
        let c = plugins_install(&machine, true, true, answer);
        assert!(!c.status.success(), "no network: {}{}", c.stdout, c.stderr);
        assert!(machine.proxy.hits() >= 1, "{answer:?} installs: {}{}", c.stdout, c.stderr);
        assert!(c.stderr.contains("its language server is not"), "{}", c.stderr);
    }

    // d. a terminal on stdin only: stdout is a pipe, so nothing is asked.
    let machine = Machine::new();
    let d = plugins_install(&machine, true, false, b"y\n");
    assert!(d.status.success(), "{}{}", d.stdout, d.stderr);
    assert!(!d.stdout.contains("[Y/n]"), "{}", d.stdout);
    assert_eq!(machine.proxy.hits(), 0);

    // e. a terminal on stdout only: stdin is not one, so nothing is asked.
    let machine = Machine::new();
    let e = plugins_install(&machine, false, true, b"y\n");
    assert!(e.status.success(), "{}{}", e.stdout, e.stderr);
    assert!(!e.stdout.contains("[Y/n]"), "{}", e.stdout);
    assert_eq!(machine.proxy.hits(), 0);
}
