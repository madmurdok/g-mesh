//! End-to-end coverage for `meta.lastUsed`: a real daemon process advances it
//! when it starts and again for every request it handles, and every read here
//! is made straight off the project's `index.db` - never by asking the daemon.
//!
//! That last part is the point of the ticket, so it is also the shape of the
//! test: `gc::last_used::read_from_project_dir` is called from this process,
//! against a directory a *different* process owns, including after that
//! process is gone.

use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use g_mesh::testkit::gc::last_used::{self, LastUsed};
use g_mesh::testkit::ipc;
use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::protocol::ndjson_frame::{read_ndjson_frame, write_ndjson_frame};
use g_mesh::testkit::storage::connection::project_dir;
use serde_json::{json, Value};

use crate::common;

use crate::common::wait_until_indexed;
use crate::common::Lifeline;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");
const PROTOCOL_VERSION: &str = "2025-06-18";

/// Comfortably longer than the millisecond resolution `lastUsed` is recorded
/// at, so "the stamp moved" is an observation rather than a race.
const TICK: Duration = Duration::from_millis(20);

/// Temp project root plus teardown of the `~/.g-mesh/projects/<hash>/`
/// directory the daemon creates outside it - same shape as
/// `shim_bootstrap.rs`'s helper.
struct Project {
    dir: tempfile::TempDir,
    plugins: common::FakePlugins,
}

impl Project {
    /// One real source file, so the daemon's cold-start bulk index produces a
    /// graph an outline query can actually be answered from.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("failed to create a temp project root");
        let plugins = common::FakePlugins::new();
        g_mesh::testkit::test_plugin::install_toy_semantic_pass_capable(plugins.root(), "fake", ".fk");
        std::fs::write(dir.path().join("a.fk"), b"fn hello\n")
            .expect("failed to seed the project with a source file");
        Self { dir, plugins }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn state_dir(&self) -> PathBuf {
        project_dir(self.root()).expect("failed to resolve the project state directory")
    }

    fn endpoint(&self) -> ipc::Endpoint {
        StateDir::of(self.root())
            .and_then(|sd| g_mesh::testkit::control::lock::endpoint(&sd))
            .expect("failed to resolve the daemon endpoint")
    }

    fn pid_file(&self) -> PathBuf {
        StateDir::of(self.root()).map(|sd| sd.pid_file()).expect("failed to resolve the pid file path")
    }

    /// The whole point of the ticket: read the project's `lastUsed` from its
    /// state directory alone, with nothing asked of any daemon.
    fn last_used(&self) -> LastUsed {
        last_used::read_from_project_dir(&self.state_dir())
            .expect("failed to read the project's lastUsed")
            .expect("a started daemon must have recorded a lastUsed")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        common::kill_pid_file(&self.pid_file());
        let _ = std::fs::remove_dir_all(self.state_dir());
    }
}

fn spawn_daemon(project: &Project) -> Child {
    Command::new(BIN)
        .lifeline()
        .arg("daemon")
        .arg("--project-root")
        .arg(project.root())
        .env(project.plugins.env().0, project.plugins.env().1)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn the daemon")
}

/// One `initialize` + `tools/call` round trip straight over the daemon
/// endpoint. `tools/call` specifically, not `tools/list`: `lastUsed` is
/// advanced by the tool handlers, which is what "a request was handled"
/// means here.
fn call_a_tool(endpoint: &ipc::Endpoint) {
    let stream =
        ipc::Stream::connect(endpoint).unwrap_or_else(|e| panic!("failed to connect to {endpoint}: {e}"));
    let mut writer = stream.try_clone().expect("failed to clone the daemon connection");
    let mut reader = BufReader::new(stream);

    send(
        &mut writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "g-mesh-last-used-tests", "version": "0" },
            },
        }),
    );
    let initialized = receive(&mut reader);
    assert_eq!(
        initialized["result"]["serverInfo"]["name"], "g-mesh",
        "unexpected initialize response: {initialized}"
    );
    send(&mut writer, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    send(
        &mut writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "get_file_outline", "arguments": { "file_path": "a.fk" } },
        }),
    );
    let called = receive(&mut reader);
    assert!(called["result"].is_object(), "the tool call must have been handled, got: {called}");
}

fn send<W: Write>(writer: &mut W, message: &Value) {
    let body = serde_json::to_vec(message).expect("request is always serializable");
    write_ndjson_frame(writer, &body).unwrap_or_else(|e| panic!("cannot send {message}: {e:#}"));
}

fn receive<R: Read>(reader: &mut BufReader<R>) -> Value {
    let frame = read_ndjson_frame(reader)
        .unwrap_or_else(|e| panic!("cannot read a response: {e:#}"))
        .expect("the daemon closed the connection instead of answering");
    serde_json::from_slice(&frame)
        .unwrap_or_else(|e| panic!("response is not valid JSON ({e}): {}", String::from_utf8_lossy(&frame)))
}

#[test]
fn a_daemon_start_and_every_handled_request_advance_last_used_on_disk() {
    let project = Project::new();
    let mut daemon = spawn_daemon(&project);
    // Waited out in full rather than just to the bind: a call issued while
    // the walk is still running now waits for it rather than answering "still
    // indexing" (GM-394's `mcp::GMeshMcpServer::still_indexing`), and
    // `prepare` calls that wait *before* `mark_used` - see its own doc
    // comment - so a call dispatched here would only advance `lastUsed` once
    // the walk finishes anyway. The daemon's own startup touch already covers
    // the walk itself; this test is about what a *handled* request does, so
    // it has to make one.
    wait_until_indexed(project.root());

    let after_start = project.last_used();
    assert!(
        after_start.idle < Duration::from_secs(30),
        "a daemon that just started must not look idle: {:?}",
        after_start.idle
    );

    thread::sleep(TICK);
    call_a_tool(&project.endpoint());
    let after_first_request = project.last_used();
    assert!(
        after_first_request.timestamp > after_start.timestamp,
        "a handled request must advance lastUsed: {} is not later than {}",
        after_first_request.timestamp,
        after_start.timestamp,
    );

    // Not once per session: a second request on a *new* connection has to
    // move it again.
    thread::sleep(TICK);
    call_a_tool(&project.endpoint());
    let after_second_request = project.last_used();
    assert!(
        after_second_request.timestamp > after_first_request.timestamp,
        "every handled request must advance lastUsed: {} is not later than {}",
        after_second_request.timestamp,
        after_first_request.timestamp,
    );

    assert!(daemon.try_wait().unwrap().is_none(), "the daemon must still be running");
    // Teardown kills by pid via `Project::drop`.
}

#[test]
fn last_used_survives_the_daemon_that_wrote_it() {
    let project = Project::new();
    let mut daemon = spawn_daemon(&project);
    wait_until_indexed(project.root());

    thread::sleep(TICK);
    call_a_tool(&project.endpoint());
    let while_running = project.last_used();

    daemon.kill().expect("failed to kill the daemon");
    daemon.wait().expect("failed to reap the daemon");
    // Killed, not asked to stop: whatever is on disk is all a GC scan will
    // ever have to work from.
    let after_death = project.last_used();

    assert_eq!(
        after_death.timestamp, while_running.timestamp,
        "the recorded stamp must survive the process that wrote it"
    );
    assert!(
        after_death.idle < Duration::from_secs(60),
        "idle is measured from the stamp, not from the read: {:?}",
        after_death.idle
    );
}
