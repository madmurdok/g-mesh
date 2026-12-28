//! An edit sent to the running binary as `fileChanged` leaves the edited
//! file's rows exactly as a bulk walk of the edited tree emits them.
//!
//! Each case bulk-walks a fixture into a row store, then spawns a fresh
//! control process, which has no baseline for any file the walk emitted. It
//! optionally warms the process with `fileChanged` for unchanged files, edits
//! the tree, sends `fileChanged` for every touched path and applies each
//! answer to the store as core does: deletes, then upserts, and for a
//! `complete` diff the file's stored nodes the diff does not upsert are
//! dropped with their outgoing edges. The file's nodes and the edges out of
//! them must then equal a fresh `--bulk-index` of the edited tree, field for
//! field.
//!
//! `g-mesh plugins check`'s `id-stability.incremental-matches-bulk` covers
//! node ids only, of one file, through a whitespace edit, an emptied file and
//! its restoration; these cases add a deleted file, a deleted and restored
//! file and a renamed declaration, and compare every field and every edge.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::Value;

const BINARY: &str = env!("CARGO_BIN_EXE_g-mesh-plugin-typescript");

const FILES: &[(&str, &str)] = &[
    ("a.ts", "import { gone } from \"./b\";\nexport function keep(): number { return gone(); }\n"),
    ("b.ts", "export function gone(): number { return 1; }\nexport function KD(): number { return 2; }\n"),
];

/// A project directory removed on drop.
struct Project(PathBuf);

impl Project {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("g-mesh-ts-incremental-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let project = Project(root);
        for (path, text) in FILES {
            project.write(path, text);
        }
        project
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.0.join(path), text).unwrap();
    }

    fn remove(&self, path: &str) {
        std::fs::remove_file(self.0.join(path)).unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Node and edge rows by id, as core stores what the plugin sent.
#[derive(Default)]
struct Store {
    nodes: HashMap<String, Value>,
    edges: HashMap<String, Value>,
}

fn id(row: &Value) -> String {
    row["id"].as_str().expect("every row has an id").to_string()
}

impl Store {
    /// The rows of a `--bulk-index` run over `root`.
    fn bulk(root: &Path) -> Self {
        let output =
            Command::new(BINARY).arg("--bulk-index").arg(root).output().expect("the plugin binary runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let mut store = Store::default();
        for line in String::from_utf8(output.stdout).unwrap().lines() {
            let row: Value = serde_json::from_str(line).expect("every line is JSON");
            if row.get("qualifiedName").is_some() {
                store.nodes.insert(id(&row), row);
            } else if row.get("fromId").is_some() {
                store.edges.insert(id(&row), row);
            }
        }
        store
    }

    /// Applies one `fileChanged` answer for `file`, widened as core widens
    /// it (`storage::file_rows`): a file gone from disk loses every node and
    /// the edges out of them; a `complete` diff drops the file's nodes it does
    /// not upsert, and every edge out of the file's nodes it does not upsert
    /// except a `semantic` edge from a node that stays.
    fn apply(&mut self, file: &str, gone: bool, diff: &Value) {
        let list = |key: &str| diff.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let owned: BTreeSet<String> = self.ids_of(file).collect();
        let upserted_nodes: BTreeSet<String> = list("upsertNodes").iter().map(id).collect();
        let upserted_edges: BTreeSet<String> = list("upsertEdges").iter().map(id).collect();
        if gone {
            self.nodes.retain(|id, _| !owned.contains(id));
            self.edges.retain(|_, edge| !owned.contains(edge["fromId"].as_str().unwrap()));
        } else if diff.get("complete").and_then(Value::as_bool) == Some(true) {
            self.nodes.retain(|id, _| !owned.contains(id) || upserted_nodes.contains(id));
            self.edges.retain(|id, edge| {
                let from = edge["fromId"].as_str().unwrap();
                !owned.contains(from)
                    || upserted_edges.contains(id)
                    || (edge["source"] == "semantic" && upserted_nodes.contains(from))
            });
        }
        for gone in list("deleteNodeIds") {
            self.nodes.remove(gone.as_str().unwrap());
        }
        for gone in list("deleteEdgeIds") {
            self.edges.remove(gone.as_str().unwrap());
        }
        for node in list("upsertNodes") {
            self.nodes.insert(id(&node), node);
        }
        for edge in list("upsertEdges") {
            self.edges.insert(id(&edge), edge);
        }
    }

    /// `file`'s nodes and the edges out of any node id in `owned`, sorted.
    fn rows_of(&self, file: &str, owned: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
        let mut nodes: Vec<String> =
            self.nodes.values().filter(|node| node["filePath"] == file).map(Value::to_string).collect();
        let mut edges: Vec<String> = self
            .edges
            .values()
            .filter(|edge| owned.contains(edge["fromId"].as_str().unwrap()))
            .map(Value::to_string)
            .collect();
        nodes.sort();
        edges.sort();
        (nodes, edges)
    }

    fn ids_of(&self, file: &str) -> impl Iterator<Item = String> + '_ {
        let file = file.to_string();
        self.nodes.iter().filter(move |(_, node)| node["filePath"] == file.as_str()).map(|(id, _)| id.clone())
    }
}

/// A minimal client for the SDK's control-plane wire: one request at a time.
struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(BINARY)
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the plugin binary spawns");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut client = Client { child, stdin, stdout, next_id: 1 };
        let handshake = client.read();
        assert_eq!(handshake["language"], "typescript", "{handshake}");
        client
    }

    fn read(&mut self) -> Value {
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
        let mut body = vec![0u8; length.expect("a frame header without Content-Length")];
        self.stdout.read_exact(&mut body).expect("a full frame body");
        serde_json::from_slice(&body).expect("a JSON frame body")
    }

    /// Sends `fileChanged` for `file` and returns the diff it answers.
    fn file_changed(&mut self, file: &str) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "fileChanged", "params": { "filePath": file },
        });
        let body = serde_json::to_vec(&request).unwrap();
        write!(self.stdin, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        self.stdin.write_all(&body).unwrap();
        self.stdin.flush().unwrap();
        loop {
            let message = self.read();
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    fn shutdown(self) {
        drop(self.stdin);
        let mut child = self.child;
        let _ = child.wait();
    }
}

type Edit = fn(&Project);

/// Runs one case and asserts `owned`'s rows equal a bulk walk of the edited
/// tree. Returns that walk's node count for `owned`.
fn assert_matches_bulk(tag: &str, warm: &[&str], steps: &[(Edit, &[&str])], owned: &str) -> usize {
    let project = Project::new(tag);
    let mut store = Store::bulk(&project.0);
    let mut seen: BTreeSet<String> = store.ids_of(owned).collect();
    let mut client = Client::spawn(&project.0);
    for file in warm {
        let diff = client.file_changed(file);
        store.apply(file, false, &diff);
    }
    for (edit, changed) in steps {
        edit(&project);
        for file in *changed {
            let diff = client.file_changed(file);
            store.apply(file, !project.0.join(file).exists(), &diff);
            seen.extend(store.ids_of(owned));
        }
    }
    client.shutdown();

    let full = Store::bulk(&project.0);
    seen.extend(full.ids_of(owned));
    let (incremental_nodes, incremental_edges) = store.rows_of(owned, &seen);
    let (full_nodes, full_edges) = full.rows_of(owned, &seen);
    assert_eq!(incremental_nodes, full_nodes, "{owned}'s nodes differ from a bulk walk of the edited tree");
    assert_eq!(incremental_edges, full_edges, "{owned}'s edges differ from a bulk walk of the edited tree");
    full_nodes.len()
}

#[test]
fn a_deleted_file_through_a_warm_process() {
    assert_matches_bulk("deleted", &["a.ts", "b.ts"], &[(|p| p.remove("b.ts"), &["b.ts"])], "b.ts");
}

#[test]
fn a_file_deleted_and_restored_through_a_warm_process() {
    let nodes = assert_matches_bulk(
        "restored",
        &["b.ts"],
        &[(|p| p.remove("b.ts"), &["b.ts"]), (|p| p.write("b.ts", FILES[1].1), &["b.ts"])],
        "b.ts",
    );
    assert!(nodes > 0, "the restored file has nodes again");
}

#[test]
fn a_declaration_renamed_through_a_cold_process() {
    assert_matches_bulk(
        "renamed",
        &[],
        &[(
            |p| {
                p.write("b.ts", "export function gone(): number { return 1; }\nexport function KD2(): number { return 2; }\n")
            },
            &["b.ts"],
        )],
        "b.ts",
    );
}
