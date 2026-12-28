//! End-to-end proof that the running plugin answers `workspaceChanged` by
//! reloading its project model, through the real control-plane wire - not
//! just that `ProjectContext::load` is idempotent when called twice
//! (`src/project/mod.rs`'s own
//! `reloading_after_a_cargo_toml_edit_picks_up_the_new_membership` proves
//! that half, directly and more cheaply). This test drives the actual
//! spawned binary with the same LSP-style `Content-Length` framing core uses
//! (`plugins/sdk/src/run.rs`'s module doc), because the SDK does not publish
//! a client-side test harness for its own wire - only `g-mesh plugins check`
//! does, and that kit never sends `workspaceChanged` (its own report, run
//! by hand against this crate's fixture, has no such line).
//!
//! # What this observes
//!
//! Until GM-286 this could only prove the *wiring* - that the notification
//! was accepted and the plugin kept answering - because `extract` was a
//! File-only stub that never read its `ProjectContext`. Now the reload has a
//! visible consequence on the wire, and that is what is asserted: a `Cargo.toml`
//! edit that drops `crates/beta` from the workspace changes the container
//! every declaration in `crates/beta/src/main.rs` belongs to, from the crate
//! `beta_crate` to the synthetic `orphan:` key a file no crate's module tree
//! reaches gets (`project`'s Decision 5).
//!
//! That is a stronger claim than "it did not crash": a plugin that
//! acknowledged the notification and kept its stale model would answer the
//! second `fileChanged` exactly as it answered the first, and pass the old
//! version of this test.
//!
//! # A `Cargo.toml` save's resolution delta
//!
//! The second half drives `resolutionChanged`, the request core sends this
//! plugin (it declares `resolution_delta`) for a watch-file save, with the
//! facts of a real `--bulk-index` trailer: which files and importers the
//! delta selects is evaluated with the wire's own predicates over the imports
//! the plugin's `fileChanged` answers carry
//! (docs/architecture/gm-509-selective-config-reindex.md, section 3.6).

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use g_mesh_plugin_rust::project::facts::RustFacts;
use g_mesh_plugin_rust::project::ProjectContext;
use g_mesh_plugin_sdk::wire::{
    EdgeKind, FileChangeDiff, ImportMatch, ResolutionDelta, TargetScope, TargetScopeKind,
};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/project");

/// A minimal client for the SDK's control-plane wire - just enough framing
/// to send one notification and one request and read the answers, not a
/// general-purpose harness.
struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_g-mesh-plugin-rust"))
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to spawn g-mesh-plugin-rust");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut client = Self { child, stdin, stdout, next_id: 1 };
        let handshake = client.read_message();
        assert_eq!(handshake["language"], "rust", "{handshake}");
        client
    }

    fn write_message(&mut self, value: &serde_json::Value) {
        let body = serde_json::to_vec(value).expect("a control message always serializes");
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        self.stdin.write_all(&body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read_message(&mut self) -> serde_json::Value {
        let mut length = None;
        loop {
            let mut line = String::new();
            self.stdout.read_line(&mut line).expect("the plugin closed its stdout mid-frame");
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("Content-Length") {
                    length = Some(value.trim().parse::<usize>().expect("a numeric Content-Length"));
                }
            }
        }
        let length = length.expect("a frame header without Content-Length");
        let mut body = vec![0u8; length];
        self.stdout.read_exact(&mut body).expect("a full frame body");
        serde_json::from_slice(&body).expect("a JSON frame body")
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        self.write_message(
            &serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        );
        self.read_message()
    }

    fn notify(&mut self, method: &str, params: serde_json::Value) {
        self.write_message(&serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn shutdown(mut self) {
        // Core ends a plugin by closing its stdin (`run::control_plane`'s own
        // doc) - dropping the handle is exactly that.
        drop(self.stdin);
        let _ = self.child.wait();
    }
}

fn copy_fixture_to(dest: &Path) {
    fn copy_dir(src: &Path, dest: &Path) {
        std::fs::create_dir_all(dest).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let target = dest.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }
    copy_dir(Path::new(FIXTURE), dest);
}

struct Scratch(std::path::PathBuf);

impl Scratch {
    /// A copy of the conformance fixture.
    fn create(tag: &str) -> Self {
        let scratch = Self::empty(tag);
        copy_fixture_to(&scratch.0);
        scratch
    }

    /// A tree holding exactly `files`.
    fn with_files(tag: &str, files: &[(&str, &str)]) -> Self {
        let scratch = Self::empty(tag);
        for (path, text) in files {
            scratch.write(path, text);
        }
        scratch
    }

    fn empty(tag: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let root = std::env::temp_dir()
            .join(format!("g-mesh-plugin-rust-workspace-changed-{}-{tag}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn write(&self, path: &str, text: &str) {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The containers every declaration of `file` is attributed to, in the
/// plugin's answer to one `fileChanged`. The `File` node itself carries none
/// by design (it is not a container member), so it drops out here.
fn containers_of(response: &serde_json::Value, file: &str) -> Vec<String> {
    let upserts = response["result"]["upsertNodes"]
        .as_array()
        .unwrap_or_else(|| panic!("no upsertNodes in the response to {file}: {response}"));
    let mut containers: Vec<String> =
        upserts.iter().filter_map(|node| node["container"].as_str().map(str::to_string)).collect();
    containers.sort();
    containers.dedup();
    containers
}

#[test]
fn workspace_changed_reloads_the_project_model_the_next_answer_is_built_from() {
    let scratch = Scratch::create("basic");
    let mut client = Client::spawn(&scratch.0);

    // Before: `crates/beta` is a workspace member, so its `main.rs` is the
    // root of the crate `beta-crate` (normalized to `beta_crate`).
    let before = client.request("fileChanged", serde_json::json!({ "filePath": "crates/beta/src/main.rs" }));
    assert_eq!(containers_of(&before, "crates/beta/src/main.rs"), vec!["beta_crate".to_string()], "{before}");

    // The same edit `project::tests::reloading_after_a_cargo_toml_edit_picks_up_the_new_membership`
    // makes directly against `ProjectContext::load` - here made against the
    // live process's own working copy.
    std::fs::write(scratch.0.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/alpha\"]\n").unwrap();
    client.notify("workspaceChanged", serde_json::json!({ "filePath": "Cargo.toml" }));

    // After: no crate reaches that file any more, so it is an orphan - the
    // observable consequence of the reload, and one a plugin that merely
    // acknowledged the notification could not produce.
    let after = client.request("fileChanged", serde_json::json!({ "filePath": "crates/beta/src/main.rs" }));
    assert_eq!(
        containers_of(&after, "crates/beta/src/main.rs"),
        vec!["orphan:crates/beta/src/main.rs".to_string()],
        "{after}"
    );

    // ...and the control loop is still answering about other files, rather
    // than having wedged on the notification.
    let alpha = client.request("fileChanged", serde_json::json!({ "filePath": "crates/alpha/src/lib.rs" }));
    assert!(containers_of(&alpha, "crates/alpha/src/lib.rs").contains(&"alpha".to_string()), "{alpha}");

    client.shutdown();
}

// --- A `Cargo.toml` save's resolution delta, over the wire -----------------

const ALPHA: &str = "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n";

/// A two-member workspace whose `alpha` holds a `lib2.rs`, and an `extra.rs`
/// only `lib2.rs` declares, both orphans until `alpha`'s `[lib]` names
/// `lib2.rs`. `beta/src/lib.rs`'s `use alpha::extra;` imports `alpha` while
/// `extra` is no module; `uses_a.rs` and `plain.rs` import other things; the
/// `n*.rs` files import nothing.
const RESOLUTION_FILES: &[(&str, &str)] = &[
    ("Cargo.toml", "[workspace]\nmembers = [\"alpha\", \"beta\"]\n"),
    ("alpha/Cargo.toml", ALPHA),
    ("beta/Cargo.toml", "[package]\nname = \"beta\"\nversion = \"0.1.0\"\n"),
    ("alpha/src/lib.rs", "pub mod a;\n"),
    ("alpha/src/a.rs", "pub fn f() {}\n"),
    ("alpha/src/lib2.rs", "pub mod a;\npub mod extra;\n"),
    ("alpha/src/extra.rs", "pub fn g() {}\n"),
    ("beta/src/lib.rs", "pub mod uses_a;\npub mod plain;\nuse alpha::extra;\n"),
    ("beta/src/uses_a.rs", "use alpha::a::f;\n"),
    ("beta/src/plain.rs", "use std::io;\n"),
    ("beta/src/n1.rs", ""),
    ("beta/src/n2.rs", ""),
    ("beta/src/n3.rs", ""),
];

/// The `resolutionFacts` trailer of a bulk walk of `root`, after checking it
/// is the walk's last line and its only one.
fn bulk_facts(root: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_g-mesh-plugin-rust"))
        .arg("--bulk-index")
        .arg(root)
        .output()
        .expect("the plugin binary runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<serde_json::Value> =
        stdout.lines().map(|line| serde_json::from_str(line).expect("every line is JSON")).collect();
    let (last, rest) = lines.split_last().expect("the walk wrote lines");
    assert!(rest.iter().all(|line| line.get("resolutionFacts").is_none()), "the trailer is written once");
    last["resolutionFacts"]
        .as_str()
        .unwrap_or_else(|| panic!("the last line is the trailer: {last}"))
        .to_string()
}

/// One stored import: the importer, its specifier, and the scope of the
/// placeholder it points at before linking.
type StoredImport = (String, Option<String>, Option<TargetScope>);

/// The `IMPORTS` edges of `file`, from the plugin's answer to its
/// `fileChanged`.
fn imports_of(client: &mut Client, file: &str) -> Vec<StoredImport> {
    let response = client.request("fileChanged", serde_json::json!({ "filePath": file }));
    let diff: FileChangeDiff = serde_json::from_value(response["result"].clone())
        .unwrap_or_else(|err| panic!("{file}: not a diff ({err}): {response}"));
    diff.upsert_edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Imports)
        .map(|edge| {
            let target = diff.upsert_nodes.iter().find(|node| node.id == edge.to_id);
            let scope = target.and_then(|node| node.target.as_ref()).map(|target| target.scope.clone());
            (file.to_string(), edge.specifier.clone(), scope)
        })
        .collect()
}

/// The files `delta` selects, among `paths` and the importers of `imports`,
/// by the wire's own `PathScope::contains` and `Matcher::matches`. A target
/// selector is matched against the placeholder's scope, which is what an
/// import is stored as pointing at while it is unlinked.
fn selected(delta: &ResolutionDelta, paths: &[&str], imports: &[StoredImport]) -> BTreeSet<String> {
    let ResolutionDelta::Affected { files, imports: selectors } = delta else { return BTreeSet::new() };
    let mut chosen: BTreeSet<String> = paths
        .iter()
        .filter(|path| files.iter().any(|scope| scope.contains(path)))
        .map(|p| p.to_string())
        .collect();
    for (importer, specifier, scope) in imports {
        let hit = selectors.iter().any(|selector| {
            selector.importers.contains(importer)
                && match (&selector.by, scope) {
                    (ImportMatch::Specifier(matcher), _) => {
                        specifier.as_deref().is_some_and(|s| matcher.matches(s))
                    }
                    (
                        ImportMatch::Target { scope_kind: TargetScopeKind::Container, matcher },
                        Some(TargetScope::Container(key)),
                    ) => matcher.matches(key),
                    (
                        ImportMatch::Target { scope_kind: TargetScopeKind::File, matcher },
                        Some(TargetScope::File(path)),
                    ) => matcher.matches(path),
                    _ => false,
                }
        });
        if hit {
            chosen.insert(importer.clone());
        }
    }
    chosen
}

fn rust_files() -> Vec<&'static str> {
    RESOLUTION_FILES.iter().map(|(path, _)| *path).filter(|path| path.ends_with(".rs")).collect()
}

/// The bulk walk ends with the facts of the model it walked.
///
/// Control: return `None` from `RustExtractor::resolution_facts`.
#[test]
fn the_bulk_walk_ends_with_the_resolution_facts() {
    let scratch = Scratch::with_files("facts", RESOLUTION_FILES);
    let facts = bulk_facts(&scratch.0);
    let model = ProjectContext::load(&scratch.0).unwrap();
    assert_eq!(RustFacts::decode(&facts), Some(RustFacts::of(&model)), "the facts of the walked model");
}

/// Pointing `alpha`'s `[lib]` at `lib2.rs` answers `resolutionChanged` with a
/// delta that selects the two roots, the newly declared `extra.rs` and
/// `beta/src/lib.rs`, whose `use alpha::extra;` was an import of `alpha`
/// while `extra` was no module; not `a.rs` (same key) nor the other
/// importers. Extracted again, that importer points at the new module.
///
/// Control: make `facts::delta` answer `Affected` with its file scopes and no
/// import selectors: `beta/src/lib.rs` is not selected.
#[test]
fn a_lib_path_move_selects_the_re_keyed_files_and_the_parents_importer() {
    let scratch = Scratch::with_files("lib-move", RESOLUTION_FILES);
    let facts = bulk_facts(&scratch.0);
    let mut client = Client::spawn(&scratch.0);
    let stored: Vec<StoredImport> =
        rust_files().into_iter().flat_map(|file| imports_of(&mut client, file)).collect();
    let extra = Some(TargetScope::Container("alpha::extra".to_string()));
    assert!(
        stored.iter().all(|(_, _, scope)| *scope != extra),
        "before the move `alpha::extra` is no module: {stored:?}"
    );

    scratch.write("alpha/Cargo.toml", &format!("{ALPHA}\n[lib]\npath = \"src/lib2.rs\"\n"));
    let response = client.request(
        "resolutionChanged",
        serde_json::json!({ "filePath": "alpha/Cargo.toml", "previousFacts": facts }),
    );
    let delta: ResolutionDelta = serde_json::from_value(response["result"]["delta"].clone())
        .unwrap_or_else(|err| panic!("not a delta ({err}): {response}"));
    assert_eq!(
        selected(&delta, &rust_files(), &stored),
        BTreeSet::from(
            ["alpha/src/extra.rs", "alpha/src/lib.rs", "alpha/src/lib2.rs", "beta/src/lib.rs"]
                .map(String::from)
        ),
        "{delta:?}"
    );

    client.shutdown();

    // A process with no baseline answers the importer whole; under the moved
    // root it points at the new module.
    let mut fresh = Client::spawn(&scratch.0);
    let after = imports_of(&mut fresh, "beta/src/lib.rs");
    assert!(
        after.iter().any(|(_, _, scope)| *scope == extra),
        "the importer reaches the new module: {after:?}"
    );
    fresh.shutdown();
}

/// A version bump and a feature table answer `Unchanged`.
///
/// Control: make `facts::delta` return `container_delta` of empty old facts:
/// this answers `Affected`.
#[test]
fn a_cargo_toml_version_and_feature_edit_answers_unchanged() {
    let scratch = Scratch::with_files("version", RESOLUTION_FILES);
    let facts = bulk_facts(&scratch.0);
    let mut client = Client::spawn(&scratch.0);
    scratch.write("alpha/Cargo.toml", &format!("{}\n[features]\nx = []\n", ALPHA.replace("0.1.0", "0.2.0")));
    let response = client.request(
        "resolutionChanged",
        serde_json::json!({ "filePath": "alpha/Cargo.toml", "previousFacts": facts }),
    );
    let delta: ResolutionDelta = serde_json::from_value(response["result"]["delta"].clone())
        .unwrap_or_else(|err| panic!("not a delta ({err}): {response}"));
    assert_eq!(delta, ResolutionDelta::Unchanged);
    client.shutdown();
}
