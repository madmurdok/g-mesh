//! `g-mesh map` against a real, fully-indexed project - the acceptance test
//! for task #181. Driven as a subprocess with the project as its cwd, the
//! same way `cli_status.rs` and `cli_reindex.rs` are, so what is asserted is
//! the text a human (or an agent's shell tool) actually reads.
//!
//! Covers every acceptance criterion from the task:
//! - `g-mesh map` on an indexed project prints a rendered text map to stdout.
//! - `--format json` prints the structured rendering instead.
//! - `--write` updates the `AGENTS.md` repo-map block and does not print the
//!   full map to stdout.
//! - Running against an unindexed/still-building project exits non-zero with
//!   the standard still-building message.
//! - `--tokens` changes the resulting map's size/content.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use g_mesh::daemon;
use g_mesh::mcp::STILL_INDEXING;
use g_mesh::storage::connection::project_dir;

mod common;
use common::wait_until_indexed;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");
// Generous next to a plugin spawn's ordinary sub-second cost - a deadlock
// guard, not a timing assertion. Wider than `cli_status.rs`/`cli_reindex.rs`'s
// own 10s on purpose: this file's two daemon-spawning tests run concurrently
// with every other integration test binary cargo builds alongside it, and
// the wait needs slack for that contention, not just for the plugin itself.
const TIMEOUT: Duration = Duration::from_secs(30);

/// One file calling into another - enough for `map::rank` to produce a
/// non-empty ranked graph (the callee earns redistributed rank; see
/// `map::rank`'s own module doc on why the caller itself would not).
const FILES: [(&str, &str); 2] = [
    (
        "src/index.ts",
        r#"import { connect } from "./db/connection.js";

export function start(): number {
  return connect();
}
"#,
    ),
    ("src/db/connection.ts", "export function connect(): number {\n  return 1;\n}\n"),
];

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self { dir: tempfile::tempdir().expect("failed to create a temp project root") };
        for (rel, contents) in FILES {
            let path = project.root().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).expect("failed to create a fixture directory");
            std::fs::write(&path, contents).expect("failed to write a fixture file");
        }
        project
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn pid_file(&self) -> PathBuf {
        daemon::pid_path(self.root()).expect("failed to resolve the pid file path")
    }

    fn plugin_pid_file(&self) -> PathBuf {
        daemon::plugin_pid_path(self.root()).expect("failed to resolve the plugin pid file path")
    }

    /// Bootstraps a detached daemon through the shim and returns once its
    /// cold-start walk has finished, so `map` has a real, fully-resolved
    /// index to rank - the same shortcut `cli_reindex.rs` uses.
    fn bootstrap_daemon(&self) {
        let mut shim = Command::new(BIN)
            .arg("mcp-shim")
            .current_dir(self.root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("failed to spawn the shim");
        wait_for("the daemon to spawn its plugin", || self.plugin_pid_file().exists());
        wait_until_indexed(self.root());
        let _ = shim.kill();
        let _ = shim.wait();
    }

    fn map(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .arg("map")
            .args(args)
            .current_dir(self.root())
            .output()
            .expect("failed to run `g-mesh map`")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        for path in [self.pid_file(), self.plugin_pid_file()] {
            if let Ok(pid) = std::fs::read_to_string(&path) {
                let _ =
                    Command::new("kill").arg("-9").arg(pid.trim()).stderr(Stdio::null()).status();
            }
        }
        if let Ok(state) = project_dir(self.root()) {
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "`g-mesh map {what}` failed with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `g-mesh map` on an indexed project prints a rendered text map to stdout.
#[test]
fn map_on_an_indexed_project_prints_a_rendered_text_map() {
    let project = Project::new();
    project.bootstrap_daemon();

    let output = project.map(&[]);

    assert_success(&output, "");
    let stdout = String::from_utf8(output.stdout).expect("map output is not valid UTF-8");
    assert!(stdout.contains("## Repo map (g-mesh,"), "{stdout}");
    assert!(stdout.contains("orientation aid, not an answer"), "{stdout}");
    // `connect` is the edge's destination and earns redistributed rank;
    // `connection.ts` is the file it lives in.
    assert!(stdout.contains("connection.ts"), "{stdout}");
    assert!(stdout.contains("connect"), "{stdout}");
}

/// Running against an unindexed/still-building project exits non-zero with
/// the standard still-building message the MCP tools already use.
///
/// Deliberately the only other test in this file that does not share
/// [`indexed_project_map_covers_json_write_and_the_tokens_budget`]'s
/// bootstrapped daemon: this one needs a project nothing has ever indexed.
#[test]
fn map_against_an_unindexed_project_exits_non_zero_with_the_still_indexing_message() {
    let project = Project::new();
    // Deliberately no `bootstrap_daemon()` call: nothing has ever indexed
    // this project.

    let output = project.map(&[]);

    assert!(!output.status.success(), "`g-mesh map` must fail against an unindexed project");
    let stderr = String::from_utf8(output.stderr).expect("map stderr is not valid UTF-8");
    assert!(
        stderr.contains(STILL_INDEXING),
        "expected the shared still-indexing message in stderr, got:\n{stderr}"
    );
}

/// `--format json`, `--write`, and `--tokens` against one shared
/// bootstrapped project, rather than one daemon spawn per assertion: the
/// bundled JS/TS plugin's cold-start walk is real process/IO work, and this
/// file already pays for it once in
/// [`map_on_an_indexed_project_prints_a_rendered_text_map`] above - a
/// second, third and fourth concurrent bootstrap bought nothing but flakier
/// wall-clock timeouts under load, which is exactly what `bootstrap_daemon`'s
/// own `wait_for` budget is not sized to absorb four-of.
#[test]
fn indexed_project_map_covers_json_write_and_the_tokens_budget() {
    let project = Project::new();
    project.bootstrap_daemon();

    // --format json prints the structured rendering instead of text.
    let json_output = project.map(&["--format", "json"]);
    assert_success(&json_output, "--format json");
    let json_stdout = String::from_utf8(json_output.stdout).expect("map output is not valid UTF-8");
    let value: serde_json::Value = serde_json::from_str(json_stdout.trim())
        .unwrap_or_else(|e| panic!("`g-mesh map --format json` did not print valid JSON ({e}):\n{json_stdout}"));
    assert!(value["disclaimer"].as_str().unwrap().contains("orientation aid"), "{json_stdout}");
    assert!(
        value["files"].as_array().unwrap().iter().any(|f| f["path"] == "src/db/connection.ts"),
        "{json_stdout}"
    );
    assert!(
        !json_stdout.contains("## Repo map"),
        "json output must not also contain the text rendering:\n{json_stdout}"
    );

    // --write updates the AGENTS.md repo-map block and does not print the
    // full map to stdout.
    // `ensure_repo_map_block` never creates `AGENTS.md` on its own - seed it
    // the same way `g-mesh init --agent agents-md` would.
    let init = Command::new(BIN)
        .arg("init")
        .arg("--agent")
        .arg("agents-md")
        .current_dir(project.root())
        .output()
        .expect("failed to run `g-mesh init`");
    assert!(
        init.status.success(),
        "`g-mesh init --agent agents-md` failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let write_output = project.map(&["--write"]);
    assert_success(&write_output, "--write");
    let write_stdout = String::from_utf8(write_output.stdout).expect("map output is not valid UTF-8");
    assert!(write_stdout.contains("written to AGENTS.md"), "{write_stdout}");
    assert!(
        !write_stdout.contains("## Repo map"),
        "--write must not also print the full map to stdout:\n{write_stdout}"
    );
    assert!(
        !write_stdout.contains("connection.ts"),
        "--write must not leak file/symbol lines to stdout:\n{write_stdout}"
    );

    let agents_md = std::fs::read_to_string(project.root().join("AGENTS.md")).expect("AGENTS.md must exist");
    assert!(agents_md.contains("<!-- g-mesh:repo-map:begin -->"), "{agents_md}");
    assert!(agents_md.contains("<!-- g-mesh:repo-map:end -->"), "{agents_md}");
    assert!(agents_md.contains("connection.ts"), "{agents_md}");
    // The unrelated routing-snippet block `init` wrote must survive
    // untouched, per `agent_instructions::ensure_repo_map_block`'s contract.
    assert!(agents_md.contains("<!-- g-mesh:agents-md:begin -->"), "{agents_md}");

    // --tokens changes the resulting map's size/content: a near-zero budget
    // must select strictly less than the default budget does.
    let default_output = project.map(&[]);
    assert_success(&default_output, "");
    let default_stdout = String::from_utf8(default_output.stdout).unwrap();

    let tiny_output = project.map(&["--tokens", "1"]);
    assert_success(&tiny_output, "--tokens 1");
    let tiny_stdout = String::from_utf8(tiny_output.stdout).unwrap();

    assert!(
        tiny_stdout.len() < default_stdout.len(),
        "a 1-token budget must render a strictly smaller map than the default:\ntiny:\n{tiny_stdout}\ndefault:\n{default_stdout}"
    );
    assert!(tiny_stdout.contains("more files omitted (budget)"), "{tiny_stdout}");
}
