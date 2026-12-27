//! What a running daemon writes to its log about connections that are not MCP
//! sessions. A liveness probe (`g-mesh status`, `control::lock::is_listening`,
//! or any connection whose first byte is `ipc::PROBE_BYTE`) leaves no line; a
//! client that hangs up before or during `initialize` still leaves a
//! "MCP initialization failed" line; and a real session still initializes,
//! also when its `initialize` arrives in two writes.
//!
//! The daemon is bootstrapped through a real shim with its stderr sent to a
//! file (`shim::DAEMON_LOG_ENV`). A probe gives no signal that the daemon has
//! handled it, so the aborted connections that follow it serve as the
//! barrier: their lines are waited for, and the count of failure lines then
//! has to be exactly theirs.

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::Duration;

use g_mesh::testkit::cli::status::{self, CoreState};
use g_mesh::testkit::control::lock;
use g_mesh::testkit::ipc;
use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::protocol::ndjson_frame::read_ndjson_frame;
use g_mesh::testkit::storage::connection::project_dir;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::ServiceExt;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::common;

use crate::common::Lifeline;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");
const FAILED_INIT: &str = "MCP initialization failed";

struct Project {
    dir: tempfile::TempDir,
    /// Holds the daemon log, outside the project so the watcher never sees it.
    aux: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        Self { dir: tempfile::tempdir().unwrap(), aux: tempfile::tempdir().unwrap() }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn log(&self) -> PathBuf {
        self.aux.path().join("daemon.log")
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(self.log()).unwrap_or_default()
    }

    fn failed_inits(&self) -> usize {
        self.log_text().lines().filter(|line| line.contains(FAILED_INIT)).count()
    }

    /// Waits until the log holds `n` failure lines; the code gives no other
    /// signal that the daemon has handled an aborted connection.
    fn wait_for_failed_inits(&self, n: usize) {
        common::wait_for(
            &format!("{n} \"{FAILED_INIT}\" lines in the daemon log"),
            common::startup_timeout(),
            || self.failed_inits() >= n,
        );
    }

    fn endpoint(&self) -> ipc::Endpoint {
        StateDir::of(self.root()).and_then(|sd| lock::endpoint(&sd)).unwrap()
    }

    /// Opens a raw connection, writes `bytes` and hangs up.
    fn connect_and_send(&self, bytes: &[u8]) {
        let mut stream = ipc::Stream::connect(&self.endpoint()).expect("the daemon must accept connections");
        stream.write_all(bytes).unwrap();
        stream.flush().unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if let Ok(path) = StateDir::of(self.root()).map(|sd| sd.pid_file()) {
            common::kill_pid_file(&path);
        }
        if let Ok(endpoint) = StateDir::of(self.root()).and_then(|sd| lock::endpoint(&sd)) {
            endpoint.clear_stale();
        }
        if let Ok(state) = project_dir(self.root()) {
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

fn initialize_request() -> Vec<u8> {
    let mut body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "g-mesh-liveness-probe-tests", "version": "0" },
        },
    }))
    .unwrap();
    body.push(b'\n');
    body
}

#[tokio::test(flavor = "multi_thread")]
async fn probes_leave_no_log_line_and_aborted_sessions_still_do() {
    let project = Project::new();
    let (root, log) = (project.root().to_path_buf(), project.log());
    let transport = TokioChildProcess::new(Command::new(BIN).configure(|cmd| {
        cmd.lifeline();
        cmd.kill_on_drop(true)
            .arg("mcp-shim")
            .current_dir(&root)
            .env_remove(g_mesh::testkit::shim::PROJECT_DIR_ENV)
            .env(g_mesh::testkit::shim::DAEMON_LOG_ENV, &log)
            .env(g_mesh::testkit::embedding::model::MODEL_DIR_ENV, "/nonexistent-g-mesh-test-model-dir");
    }))
    .expect("failed to spawn the shim");
    let client = ().serve(transport).await.expect("the shim must reach the daemon");
    let pid_file = StateDir::of(project.root()).unwrap().pid_file();
    common::wait_for("the daemon's pid file", common::startup_timeout(), || pid_file.exists());

    // Probes: the `status` command, `status` in process (which reaches
    // `is_listening` only for a live pid, so `Running` proves the probe ran),
    // and a raw connection carrying just the probe byte.
    let output = StdCommand::new(BIN).arg("status").current_dir(project.root()).output().unwrap();
    assert!(output.status.success(), "`g-mesh status` failed: {}", String::from_utf8_lossy(&output.stderr));
    let report = status::collect(project.root(), status::Mode::Light).unwrap();
    assert!(matches!(report.core, CoreState::Running { .. }), "the daemon must read as running");
    project.connect_and_send(&[ipc::PROBE_BYTE]);

    // Aborted sessions, each waited for: one silent, one mid-initialize.
    project.connect_and_send(&[]);
    project.wait_for_failed_inits(1);
    let initialize = initialize_request();
    project.connect_and_send(&initialize[..initialize.len() / 2]);
    project.wait_for_failed_inits(2);

    // A real session whose initialize arrives in two writes.
    let endpoint = project.endpoint();
    let (answer, session): (Value, ipc::Stream) = tokio::time::timeout(
        common::startup_timeout(),
        tokio::task::spawn_blocking(move || {
            let mut stream = ipc::Stream::connect(&endpoint).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            stream.write_all(&initialize[..3]).unwrap();
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(100));
            stream.write_all(&initialize[3..]).unwrap();
            stream.flush().unwrap();
            let frame =
                read_ndjson_frame(&mut reader).unwrap().expect("the daemon hung up instead of answering");
            (serde_json::from_slice(&frame).unwrap(), stream)
        }),
    )
    .await
    .expect("the daemon did not answer initialize")
    .unwrap();
    assert_eq!(answer["result"]["serverInfo"]["name"], "g-mesh", "unexpected initialize answer: {answer}");

    assert_eq!(
        project.failed_inits(),
        2,
        "only the two aborted sessions may log a failed initialization; the probes must not:\n{}",
        project.log_text()
    );
    drop(session);

    client.cancel().await.expect("failed to shut the client down");
}
