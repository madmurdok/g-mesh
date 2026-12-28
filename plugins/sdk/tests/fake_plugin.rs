//! The behaviours of `g-mesh-fake-plugin` that core's own tests rely on but
//! cannot observe: core waits on them, so a fake that dropped one would leave
//! those tests passing for the wrong reason. Each test drives the binary
//! directly over its stdin/stdout.

use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use g_mesh_plugin_sdk::framing::{read_frame, write_message};
use serde_json::{json, Value};

const FAKE: &str = env!("CARGO_BIN_EXE_g-mesh-fake-plugin");

/// How long anything the fake is expected to do may take, on a loaded machine.
const PATIENCE: Duration = Duration::from_secs(20);

/// How long the fake is given to do something it must not do. A wrong fake
/// does it in milliseconds; a right one never does. The window only means
/// that once the fake is demonstrably running - see [`Fake::assert_quiet`].
const QUIET: Duration = Duration::from_millis(500);

/// A fresh fixture directory under cargo's per-target scratch space, unique to
/// this test and this run.
fn fixture_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("fake-plugin-{name}-{}-{}", std::process::id(), unique()))
        .join(name);
    fs::create_dir_all(&dir).expect("failed to create the fixture directory");
    dir
}

fn unique() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}

fn write_options(dir: &Path, options: Value) {
    fs::write(dir.join("fake-plugin.json"), options.to_string()).expect("failed to write fake-plugin.json");
}

struct Fake {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Value>,
}

impl Fake {
    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(FAKE)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|err| panic!("failed to spawn {FAKE}: {err}"));
        let stdin = child.stdin.take();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, frames) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(Some(body)) = read_frame(&mut stdout) {
                let value: Value = serde_json::from_slice(&body).expect("the fake wrote a non-JSON frame");
                if tx.send(value).is_err() {
                    return;
                }
            }
        });
        Self { child, stdin, frames }
    }

    fn fixture(language: &str, dir: &Path) -> Self {
        Self::spawn(&["--language", language, "--dir", dir.to_str().unwrap()])
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin already closed");
        write_message(stdin, &message).expect("failed to write to the fake");
        stdin.flush().unwrap();
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin already closed");
        stdin.write_all(bytes).expect("failed to write to the fake");
        stdin.flush().unwrap();
    }

    fn next_frame(&self, what: &str) -> Value {
        self.frames.recv_timeout(PATIENCE).unwrap_or_else(|_| panic!("no frame within {PATIENCE:?}: {what}"))
    }

    /// Blocks until the fixture persona has logged its own pid to
    /// `spawns.log`, the first thing it does - before its options, before any
    /// gate. Only from there is [`Self::assert_quiet`]'s window a statement
    /// about the fake: macOS's first exec of a freshly linked binary can take
    /// longer than [`QUIET`] on its own, so a window opened at spawn could
    /// close before an ungated fake had even started (GM-351 verify, F3).
    fn wait_until_started(&self, dir: &Path) {
        let pid = self.child.id().to_string();
        let log = dir.join("state/spawns.log");
        let deadline = Instant::now() + PATIENCE;
        while !fs::read_to_string(&log).is_ok_and(|text| text.lines().any(|line| line == pid)) {
            assert!(
                Instant::now() < deadline,
                "the fake did not log pid {pid} to {} within {PATIENCE:?}",
                log.display()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Asserts no frame arrives within [`QUIET`]. The caller must first show
    /// the process is up - [`Self::wait_until_started`], or a frame it already
    /// received - or a slow exec alone can make this pass.
    fn assert_quiet(&self, what: &str) {
        if let Ok(frame) = self.frames.recv_timeout(QUIET) {
            panic!("{what}, but the fake wrote {frame}");
        }
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn wait_for_exit(&mut self, what: &str) -> ExitStatus {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait failed") {
                return status;
            }
            assert!(Instant::now() < deadline, "the fake did not exit within {PATIENCE:?}: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn request(id: u64, method: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": { "filePath": "src/a.src" } })
}

#[test]
fn a_gated_fixture_withholds_its_handshake_until_the_gate_file_exists() {
    let dir = fixture_dir("gated");
    write_options(&dir, json!({ "gated": true }));
    let fake = Fake::fixture("gated", &dir);

    fake.wait_until_started(&dir);
    fake.assert_quiet("the handshake must wait for handshake.allow");
    fs::write(dir.join("handshake.allow"), "").unwrap();
    let handshake = fake.next_frame("the handshake once the gate is open");
    assert_eq!(handshake["language"], "gated");
}

/// Core closing stdin on a plugin whose handshake it is still waiting for
/// must end that plugin, gate or no gate.
#[test]
fn a_gated_fixture_still_exits_0_when_stdin_closes_before_its_gate_opens() {
    let dir = fixture_dir("gated");
    write_options(&dir, json!({ "gated": true }));
    let mut fake = Fake::fixture("gated", &dir);

    fake.close_stdin();
    let status = fake.wait_for_exit("stdin closed while gated");
    assert_eq!(status.code(), Some(0));
    assert!(!dir.join("handshake.allow").exists());
}

#[test]
fn a_held_semantic_pass_does_not_hold_up_the_frames_after_it() {
    let dir = fixture_dir("held");
    fs::write(dir.join("semantic-pass.gated"), "").unwrap();
    let mut fake = Fake::fixture("held", &dir);
    fake.next_frame("the handshake");

    fake.send(request(1, "semanticPass"));
    fake.send(request(2, "fileChanged"));
    let first = fake.next_frame("the fileChanged answer while the pass is held");
    assert_eq!(first["id"], 2, "the held pass must not be answered first: {first}");
    fake.assert_quiet("the pass must stay held while semantic-pass.allow is absent");

    fs::write(dir.join("semantic-pass.allow"), "").unwrap();
    let released = fake.next_frame("the pass answer once its gate opens");
    assert_eq!(released["id"], 1);
}

#[test]
fn a_fixture_told_to_exit_without_a_handshake_says_nothing_and_exits_1() {
    let dir = fixture_dir("broken");
    write_options(&dir, json!({ "exitWithoutHandshakeAfterMs": 50 }));
    let mut fake = Fake::fixture("broken", &dir);

    let status = fake.wait_for_exit("exitWithoutHandshakeAfterMs");
    assert_eq!(status.code(), Some(1));
    // The process is gone, so its stdout reaches EOF and the reader hangs up:
    // waiting for that disconnect drains everything it wrote, with no window.
    match fake.frames.recv_timeout(PATIENCE) {
        Err(RecvTimeoutError::Disconnected) => {}
        Ok(frame) => panic!("nothing may be written, not even a handshake, but the fake wrote {frame}"),
        Err(RecvTimeoutError::Timeout) => {
            panic!("the fake's stdout did not close within {PATIENCE:?} of its exit")
        }
    }
}

#[test]
fn a_fixture_exits_0_when_stdin_closes() {
    let dir = fixture_dir("eof");
    let mut fake = Fake::fixture("eof", &dir);
    fake.next_frame("the handshake");

    fake.close_stdin();
    assert_eq!(fake.wait_for_exit("stdin closed").code(), Some(0));
}

#[test]
fn a_fixture_exits_1_on_a_frame_that_is_not_json() {
    let dir = fixture_dir("garbage");
    let mut fake = Fake::fixture("garbage", &dir);
    fake.next_frame("the handshake");

    fake.send_raw(b"Content-Length: 9\r\n\r\nnot json!");
    assert_eq!(fake.wait_for_exit("a non-JSON body").code(), Some(1));
}

/// Resident set size in kilobytes, from `ps`.
#[cfg(unix)]
fn rss_kb(pid: u32) -> u64 {
    let output =
        Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().expect("failed to run ps");
    String::from_utf8_lossy(&output.stdout).trim().parse().expect("ps printed no rss")
}

/// The memory-limit tests in core sample a fixed number through a seam, so
/// only this test sees the buffer itself. 50MB sits far from both sides: the
/// fake idles at a few MB and the buffer is 200MB.
#[cfg(unix)]
#[test]
fn a_memory_hungry_fixture_holds_a_large_buffer_and_a_plain_one_does_not() {
    const THRESHOLD_KB: u64 = 50 * 1024;

    let hungry_dir = fixture_dir("hungry");
    write_options(&hungry_dir, json!({ "memoryHungry": true }));
    let hungry = Fake::fixture("hungry", &hungry_dir);
    hungry.next_frame("the hungry fixture's handshake");

    let plain_dir = fixture_dir("plain");
    let plain = Fake::fixture("plain", &plain_dir);
    plain.next_frame("the plain fixture's handshake");

    let hungry_rss = rss_kb(hungry.child.id());
    let plain_rss = rss_kb(plain.child.id());
    assert!(hungry_rss > THRESHOLD_KB, "memoryHungry RSS {hungry_rss}KB, expected over {THRESHOLD_KB}KB");
    assert!(plain_rss < THRESHOLD_KB, "plain RSS {plain_rss}KB, expected under {THRESHOLD_KB}KB");
}

#[test]
fn the_stub_reports_the_plugin_version_it_was_given() {
    let fake = Fake::spawn(&["--language", "typescript", "--plugin-version", "0.1.0"]);
    let handshake = fake.next_frame("the stub's handshake");
    assert_eq!(handshake["language"], "typescript");
    assert_eq!(handshake["pluginVersion"], "0.1.0");
}

#[test]
fn the_stub_answers_a_diff_for_file_changes_and_passes_and_an_acknowledgement_otherwise() {
    let mut fake = Fake::spawn(&["--language", "typescript"]);
    fake.next_frame("the stub's handshake");
    let empty_diff =
        json!({ "upsertNodes": [], "deleteNodeIds": [], "upsertEdges": [], "deleteEdgeIds": [] });

    fake.send(request(1, "fileChanged"));
    assert_eq!(fake.next_frame("fileChanged")["result"], empty_diff);
    fake.send(request(2, "semanticPass"));
    assert_eq!(fake.next_frame("semanticPass")["result"], empty_diff);
    fake.send(request(3, "somethingElse"));
    assert_eq!(fake.next_frame("another request")["result"], json!({ "acknowledged": true }));
}

/// The stub treats only an absent id as a notification; the fixture persona
/// treats a null one as a notification too.
#[test]
fn the_stub_answers_a_null_id_and_ignores_an_absent_one() {
    let mut fake = Fake::spawn(&["--language", "typescript"]);
    fake.next_frame("the stub's handshake");

    fake.send(json!({ "jsonrpc": "2.0", "method": "fileChanged", "params": {} }));
    fake.send(json!({ "jsonrpc": "2.0", "id": null, "method": "fileChanged", "params": {} }));
    let answer = fake.next_frame("the null-id request's answer");
    assert_eq!(answer["id"], Value::Null, "{answer}");
    fake.assert_quiet("the notification with no id must not be answered");
}

// ---------------------------------------------------------------------------
// The fixture persona's toy extraction (`"extractor": "toy"`) and its scripted
// `fileChanged` answers (`file-changed.json`), over the real binary.

/// A project directory beside the fixture directory, holding `files`.
fn project(dir: &Path, files: &[(&str, &str)]) -> PathBuf {
    let root = dir.parent().unwrap().join("project");
    fs::create_dir_all(&root).expect("failed to create the project directory");
    for (name, text) in files {
        fs::write(root.join(name), text).expect("failed to write a project file");
    }
    root
}

/// A fixture process for `language` whose project root is `root`.
fn fixture_over(language: &str, dir: &Path, root: &Path) -> Fake {
    Fake::spawn(&["--language", language, "--dir", dir.to_str().unwrap(), root.to_str().unwrap()])
}

fn toy_options(dir: &Path, extension: &str) {
    write_options(dir, json!({ "extractor": "toy", "extension": extension }));
}

/// The rows of `--bulk-index <root>`, one JSON value per stdout line.
fn bulk_rows(language: &str, dir: &Path, root: &Path) -> Vec<Value> {
    let output = Command::new(FAKE)
        .args([
            "--language",
            language,
            "--dir",
            dir.to_str().unwrap(),
            "--bulk-index",
            root.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run the fake's bulk walk");
    assert!(output.status.success(), "the bulk walk failed: {}", output.status);
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line}: {err}")))
        .collect()
}

fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter().find(|row| row["id"] == id).unwrap_or_else(|| panic!("no row {id} in {rows:?}"))
}

fn call(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn ids(diff: &Value, field: &str) -> Vec<String> {
    let mut ids: Vec<String> = diff[field]
        .as_array()
        .unwrap_or_else(|| panic!("{field} is not an array in {diff}"))
        .iter()
        .map(|item| item.as_str().map(str::to_string).unwrap_or_else(|| item["id"].as_str().unwrap().into()))
        .collect();
    ids.sort();
    ids
}

const A_FK: &str = "  fn foo  \ncall bar\nfn bar\nuse b.fk helper\nimport b.fk\nimport ext.fk\n";

#[test]
fn a_toy_fixture_handshakes_with_the_language_it_was_given() {
    let dir = fixture_dir("toy-handshake");
    toy_options(&dir, ".zd");
    let root = project(&dir, &[]);
    let fake = fixture_over("zlang", &dir, &root);
    assert_eq!(fake.next_frame("the toy fixture's handshake")["language"], "zlang");
}

#[test]
fn a_toy_bulk_walk_streams_every_row_kind_with_the_language_and_the_declaration_line() {
    let dir = fixture_dir("toy-bulk");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", A_FK), ("b.fk", "fn helper\n")]);
    let rows = bulk_rows("zlang", &dir, &root);

    let file = row(&rows, "a.fk#file");
    assert_eq!(file["kind"], "File");
    assert!(file.get("signature").is_none(), "{file}");
    let foo = row(&rows, "a.fk#fn:foo");
    assert_eq!((foo["kind"].as_str(), foo["signature"].as_str()), (Some("Function"), Some("fn foo")));
    let pending = row(&rows, "a.fk#use:b.fk#helper");
    assert_eq!(pending["nativeKind"], "pending_symbol");
    assert_eq!(pending["signature"], "use b.fk helper");
    let resolved = row(&rows, "a.fk#import:b.fk");
    assert_eq!(resolved["nativeKind"], "resolved_module");
    assert_eq!(resolved["signature"], "import b.fk");
    assert_eq!(row(&rows, "a.fk#import:ext.fk#external")["nativeKind"], "external_module");
    let calls = row(&rows, "a.fk#fn:foo -CALLS-> a.fk#fn:bar");
    assert_eq!((calls["kind"].as_str(), calls["resolved"].as_bool()), (Some("CALLS"), Some(true)));
    assert_eq!(row(&rows, "a.fk#file -IMPORTS-> a.fk#import:b.fk")["kind"], "IMPORTS");
    for node in rows.iter().filter(|row| row.get("kind").is_some_and(|kind| kind != "CALLS")) {
        if node.get("filePath").is_some() {
            assert_eq!(node["language"], "zlang", "{node}");
        }
    }
}

#[test]
fn a_toy_bulk_walk_reads_only_the_extension_it_was_given_and_adds_a_missing_dot() {
    let dir = fixture_dir("toy-bulk-extension");
    toy_options(&dir, "zd");
    let root = project(&dir, &[("a.zd", "fn one\n"), ("b.fk", "fn two\n")]);
    let rows = bulk_rows("zlang", &dir, &root);
    row(&rows, "a.zd#fn:one");
    assert!(rows.iter().all(|row| !row["id"].as_str().unwrap_or_default().starts_with("b.fk")), "{rows:?}");
}

#[test]
fn a_bulk_ndjson_file_replaces_the_toy_walk() {
    let dir = fixture_dir("toy-bulk-ndjson");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn one\n")]);
    fs::write(root.join(".zlang-bulk.ndjson"), "{\"id\":\"scripted-n1\"}\n").unwrap();
    let rows = bulk_rows("zlang", &dir, &root);
    assert_eq!(rows, vec![json!({ "id": "scripted-n1" })]);
}

#[test]
fn a_toy_file_changed_answers_complete_then_empty_then_the_edit_then_the_deletes() {
    let dir = fixture_dir("toy-file-changed");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn foo\nfn bar\n")]);
    let mut fake = fixture_over("zlang", &dir, &root);
    fake.next_frame("the handshake");
    let ask = |fake: &mut Fake, id: u64| {
        fake.send(call(id, "fileChanged", json!({ "filePath": "a.fk" })));
        fake.next_frame("fileChanged")["result"].clone()
    };

    let first = ask(&mut fake, 1);
    assert_eq!(ids(&first, "upsertNodes"), ["a.fk#file", "a.fk#fn:bar", "a.fk#fn:foo"]);
    assert_eq!(ids(&first, "deleteNodeIds"), Vec::<String>::new());

    let again = ask(&mut fake, 2);
    assert_eq!(
        again,
        json!({ "upsertNodes": [], "deleteNodeIds": [], "upsertEdges": [], "deleteEdgeIds": [] })
    );

    fs::write(root.join("a.fk"), "fn foo\nfn baz\n").unwrap();
    let edited = ask(&mut fake, 3);
    assert_eq!(ids(&edited, "deleteNodeIds"), ["a.fk#fn:bar"]);
    assert!(ids(&edited, "upsertNodes").contains(&"a.fk#fn:baz".to_string()), "{edited}");

    fs::remove_file(root.join("a.fk")).unwrap();
    let gone = ask(&mut fake, 4);
    assert_eq!(ids(&gone, "deleteNodeIds"), ["a.fk#file", "a.fk#fn:baz", "a.fk#fn:foo"]);
}

#[test]
fn a_toy_semantic_pass_upgrades_use_placeholders_to_resolved_cross_file_edges() {
    let dir = fixture_dir("toy-semantic");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn x\nuse b.fk helper\n"), ("b.fk", "fn helper\n")]);
    let mut fake = fixture_over("zlang", &dir, &root);
    fake.next_frame("the handshake");

    for (id, paths) in [(1, json!([])), (2, json!(["a.fk"]))] {
        fake.send(call(id, "semanticPass", json!({ "filePaths": paths })));
        let diff = fake.next_frame("semanticPass")["result"].clone();
        let edges = diff["upsertEdges"].as_array().unwrap();
        assert_eq!(edges.len(), 1, "{diff}");
        let edge = &edges[0];
        assert_eq!(edge["fromId"], "a.fk#fn:x");
        assert_eq!(edge["toId"], "b.fk#fn:helper");
        assert_eq!((edge["kind"].as_str(), edge["resolved"].as_bool()), (Some("REFERENCES"), Some(true)));
        assert_eq!(edge["source"], "semantic");
    }
}

#[test]
fn a_semantic_pass_script_wins_over_the_toy_answer() {
    let dir = fixture_dir("toy-semantic-scripted");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn x\nuse b.fk helper\n")]);
    fs::write(dir.join("semantic-pass.json"), json!({ "upsertEdges": [], "scripted": true }).to_string())
        .unwrap();
    let mut fake = fixture_over("zlang", &dir, &root);
    fake.next_frame("the handshake");
    fake.send(call(1, "semanticPass", json!({ "filePaths": [] })));
    assert_eq!(fake.next_frame("semanticPass")["result"], json!({ "upsertEdges": [], "scripted": true }));
}

/// A project whose `a.fk` imports `new.fk`, a file written after the process
/// started: it is unknown to the process until `filesCreated` names it.
fn import_of_a_later_file(name: &str) -> (PathBuf, PathBuf, Fake) {
    let dir = fixture_dir(name);
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "import new.fk\n")]);
    let fake = fixture_over("zlang", &dir, &root);
    fake.next_frame("the handshake");
    fs::write(root.join("new.fk"), "fn made\n").unwrap();
    (dir, root, fake)
}

fn kind_of_the_import_after_an_edit(fake: &mut Fake, root: &Path) -> Value {
    fs::write(root.join("a.fk"), "import new.fk\nfn edited\n").unwrap();
    fake.send(call(9, "fileChanged", json!({ "filePath": "a.fk" })));
    let diff = fake.next_frame("fileChanged after the edit")["result"].clone();
    let upserts = diff["upsertNodes"].as_array().unwrap();
    let import = upserts
        .iter()
        .find(|node| node["id"].as_str().is_some_and(|id| id.starts_with("a.fk#import:new.fk")))
        .unwrap_or_else(|| panic!("no import of new.fk in {diff}"))
        .clone();
    import["nativeKind"].clone()
}

#[test]
fn a_file_the_process_was_never_told_about_is_an_external_import() {
    let (_dir, root, mut fake) = import_of_a_later_file("toy-import-unknown");
    assert_eq!(kind_of_the_import_after_an_edit(&mut fake, &root), "external_module");
}

#[test]
fn a_files_created_notification_or_request_makes_a_later_import_of_it_resolve() {
    let (_dir, root, mut fake) = import_of_a_later_file("toy-files-created-notification");
    fake.send(json!({ "jsonrpc": "2.0", "method": "filesCreated", "params": { "filePaths": ["new.fk"] } }));
    assert_eq!(kind_of_the_import_after_an_edit(&mut fake, &root), "resolved_module");

    let (_dir, root, mut fake) = import_of_a_later_file("toy-files-created-request");
    fake.send(call(1, "filesCreated", json!({ "filePaths": ["new.fk"] })));
    assert_eq!(fake.next_frame("filesCreated")["result"], json!({ "acknowledged": true }));
    assert_eq!(kind_of_the_import_after_an_edit(&mut fake, &root), "resolved_module");
}

#[test]
fn a_files_created_request_to_a_plain_fixture_is_answered_with_an_empty_result() {
    let dir = fixture_dir("plain-files-created");
    write_options(&dir, json!({}));
    let mut fake = Fake::fixture("zlang", &dir);
    fake.next_frame("the handshake");
    fake.send(call(1, "filesCreated", json!({ "filePaths": ["new.fk"] })));
    assert_eq!(fake.next_frame("filesCreated")["result"], json!({}));
}

#[test]
fn an_unknown_extractor_fails_the_process_before_a_handshake() {
    let dir = fixture_dir("toy-unknown-extractor");
    write_options(&dir, json!({ "extractor": "cobol" }));
    let mut fake = Fake::fixture("zlang", &dir);
    assert_eq!(fake.wait_for_exit("an unknown extractor").code(), Some(2));
    assert!(fake.frames.try_recv().is_err());
}

// X2: `file-changed.json`.

fn script(dir: &Path, entries: Value) {
    fs::write(dir.join("file-changed.json"), json!({ "a.fk": entries }).to_string()).unwrap();
}

fn changed(fake: &mut Fake, id: u64, path: &str) -> Value {
    fake.send(call(id, "fileChanged", json!({ "filePath": path })));
    fake.next_frame("fileChanged")["result"].clone()
}

#[test]
fn the_kth_file_changed_of_a_path_gets_entry_k_and_the_last_entry_repeats() {
    let dir = fixture_dir("script-kth");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn foo\n")]);
    script(&dir, json!([{ "tag": 1 }, { "tag": 2 }]));
    let mut fake = fixture_over("zlang", &dir, &root);
    fake.next_frame("the handshake");
    let tags: Vec<Value> = (1..=4).map(|id| changed(&mut fake, id, "a.fk")["tag"].clone()).collect();
    // The file exists and the toy would answer it: the script wins.
    assert_eq!(tags, [json!(1), json!(2), json!(2), json!(2)]);
}

#[test]
fn the_count_of_scripted_answers_survives_a_relaunch() {
    let dir = fixture_dir("script-relaunch");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn foo\n")]);
    script(&dir, json!([{ "tag": 1 }, { "tag": 2 }, { "tag": 3 }]));
    {
        let mut first = fixture_over("zlang", &dir, &root);
        first.next_frame("the handshake");
        assert_eq!(changed(&mut first, 1, "a.fk")["tag"], 1);
        assert_eq!(changed(&mut first, 2, "a.fk")["tag"], 2);
    }
    let mut second = fixture_over("zlang", &dir, &root);
    second.next_frame("the relaunched handshake");
    assert_eq!(changed(&mut second, 1, "a.fk")["tag"], 3);
}

#[test]
fn a_script_written_mid_run_applies_from_the_next_request_counting_the_earlier_ones() {
    let dir = fixture_dir("script-mid-run");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn foo\n")]);
    let mut fake = fixture_over("zlang", &dir, &root);
    fake.next_frame("the handshake");
    let before = changed(&mut fake, 1, "a.fk");
    assert!(before.get("tag").is_none(), "{before}");
    script(&dir, json!([{ "tag": 1 }, { "tag": 2 }, { "tag": 3 }]));
    assert_eq!(changed(&mut fake, 2, "a.fk")["tag"], 2);
}

#[test]
fn a_path_the_script_does_not_name_is_answered_as_without_one() {
    let dir = fixture_dir("script-other-path");
    toy_options(&dir, ".fk");
    let root = project(&dir, &[("a.fk", "fn foo\n"), ("b.fk", "fn bar\n")]);
    script(&dir, json!([{ "tag": 1 }]));
    let mut toy = fixture_over("zlang", &dir, &root);
    toy.next_frame("the handshake");
    assert_eq!(ids(&changed(&mut toy, 1, "b.fk"), "upsertNodes"), ["b.fk#file", "b.fk#fn:bar"]);

    let plain_dir = fixture_dir("script-other-path-plain");
    write_options(&plain_dir, json!({}));
    script(&plain_dir, json!([{ "tag": 1 }]));
    let mut plain = Fake::fixture("zlang", &plain_dir);
    plain.next_frame("the handshake");
    assert_eq!(changed(&mut plain, 1, "b.fk"), json!({}));
}
