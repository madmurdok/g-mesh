//! The **toy** persona (`--toy <defect>`, `core/tests/it/plugin_check.rs`): a
//! conformant plugin for the toy `.fk` language, plus one deliberate defect.
//!
//! It is the fake `g-mesh plugins check` is tested against, so the conformant
//! baseline (`none`) passes every check and each other defect is that
//! baseline plus one change that breaks exactly one rule. See
//! `core/tests/it/plugin_check.rs`'s module doc for why it is one program.
//!
//! The language: `fn NAME` declares a function, `call NAME` calls one
//! declared in the same file, and `use FILE NAME` references a name from
//! another file (a `pending_symbol` placeholder, upgraded to a resolved
//! cross-file edge by the semantic pass). `import FILE` imports a whole file:
//! an `IMPORTS` edge from the `File` node onto a `resolved_module`
//! placeholder addressed at FILE (id `<file>#import:FILE`) when FILE is in
//! the plugin's file set, or onto an `external_module` node (id
//! `<file>#import:FILE#external`) when it is not - the way the TS and Python
//! plugins resolve a specifier.
//!
//! # Dialects
//!
//! The extraction is parameterised by a [`Dialect`]: the `language` its nodes
//! carry, the file `extension` it reads, and whether each declaration-line
//! node carries that line as its `signature`. The toy persona's dialect is
//! always `fake`, `.fk`, no signatures (`plugin_check.rs` relies on it); the
//! fixture persona (`main.rs`, `"extractor": "toy"`) builds its own from
//! `--language` and its options, with no defect.
//!
//! # The file set, and `filesCreated`
//!
//! The control-plane process builds its file set from a walk of the project
//! *before* its handshake (as an SDK plugin builds its project model), then
//! keeps it current from what it is told: a `fileChanged` sets its own file's
//! presence from the disk, and a `filesCreated` - with or without an `id`,
//! acknowledged only when it has one - adds every listed path. Each
//! `filesCreated` is also appended, one line of space-separated paths, to
//! `$G_MESH_PLUGIN_CHECK_MARKER_DIR/notifications`, so a test can see what
//! the kit sent.
//!
//! Every walk is the SDK's (`walk_project`), so `.gitignore` and the
//! dialect's `exclude_dirs` keep files out as they do for a real plugin.
//!
//! Lengths and columns are counted in UTF-16 code units, as the Node fake
//! this replaces counted them.
//!
//! # Defects
//!
//! - `shape`: placeholders carry no `target` (and a `:`-spelled qualified name).
//! - `stream-order-late`: the bulk walk emits each file's edges before its
//!   declarations.
//! - `stream-order-cross-file`: an extra unresolved edge onto another file's node.
//! - `same-file-rule`: same-file `CALLS` edges are `resolved: false`.
//! - `bulk-repeat`: `a.fk`'s bulk walk adds a node whose id holds the pid.
//!   Its `fileChanged` answers never say `complete`.
//! - `whitespace-moves-range`: the `File` node's end column is the text length.
//! - `file-end-past-last-line`: the `File` node keeps the old end, `(newline
//!   count, length after the last newline)` - `(lines, 0)` after a final newline.
//! - `deletes-unknown`: every non-empty diff deletes `never-emitted-node`.
//! - `incremental-ids`: declarations are `#func:` ids outside the bulk walk.
//! - `stale-ranges`: a diff only upserts ids it never sent before.
//! - `defines-from-symbol`: a `DEFINES` edge from the first function to the second.
//! - `language`: declarations say `fake-dialect`.
//! - `container`: `a.fk`'s bulk walk adds a `nativeKind: "container"` node.
//! - `diff-other-file`: diffs for any file but `b.fk` upsert `b.fk`'s `File` node.
//! - `eager-engine` / `undeclared-engine`: the semantic engine marker is
//!   written at start rather than at the first `semanticPass`.
//! - `hang`: `fileChanged` is never answered.
//! - `bulk-hang`: the bulk walk never finishes.
//! - `bulk-dies` / `bulk-dies-silently`: the bulk walk exits 3 having written
//!   nothing to stdout - with a line on stderr, or without one.
//! - `files-created-ignored`: a `filesCreated` is logged (and acknowledged
//!   when it carries an `id`) but adds nothing to the file set.
//! - `residual-pass`: every whole-project `semanticPass` is answered as a
//!   listed incomplete pass - `incomplete: true`, `unfinishedFiles: ["a.fk"]`
//!   and [`RESIDUAL_REASON`] - which core records residual (GM-550).
//!
//! The semantic engine marker is a line with this process's pid appended to
//! `$G_MESH_PLUGIN_CHECK_MARKER_DIR/semantic-engine-started`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::{append, handshake_as, method_of, serve, write, Out};

const TOY_LANGUAGE: &str = "fake";
const TOY_EXTENSION: &str = ".fk";
/// The defect name of a conformant extraction.
pub(super) const NO_DEFECT: &str = "none";
const PLUGIN_VERSION: &str = "0.0.0-fake";
const MARKER_DIR_ENV: &str = "G_MESH_PLUGIN_CHECK_MARKER_DIR";
const ENGINE_MARKER: &str = "semantic-engine-started";
const NOTIFICATIONS_LOG: &str = "notifications";

/// The language an extraction speaks.
pub(super) struct Dialect {
    language: String,
    /// The file-name suffix the walks read, dot included.
    extension: String,
    /// Whether each node made from a source line carries it as `signature`.
    signatures: bool,
    /// The manifest's `[plugin.workspace] exclude_dirs`, which the walks skip.
    exclude_dirs: Vec<String>,
}

impl Dialect {
    /// An `extension` without a leading dot gains one.
    pub(super) fn new(language: &str, extension: &str, signatures: bool) -> Self {
        let extension =
            if extension.starts_with('.') { extension.to_string() } else { format!(".{extension}") };
        Self { language: language.to_string(), extension, signatures, exclude_dirs: Vec::new() }
    }

    /// This dialect, its walks also skipping the directories named `exclude_dirs`.
    pub(super) fn excluding(mut self, exclude_dirs: Vec<String>) -> Self {
        self.exclude_dirs = exclude_dirs;
        self
    }

    fn toy() -> Self {
        Self::new(TOY_LANGUAGE, TOY_EXTENSION, false)
    }
}

/// Which walk an extraction is for: several defects exist in only one.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// The one-shot `--bulk-index` walk.
    Bulk,
    /// `fileChanged` / `semanticPass` on the long-lived process.
    Control,
}

struct Rows {
    nodes: Vec<Value>,
    edges: Vec<Value>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_word(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// UTF-16 column of the first `needle` in `line`.
fn column_of(line: &str, needle: &str) -> usize {
    line.find(needle).map(|at| utf16_len(&line[..at])).unwrap_or(0)
}

fn node(
    dialect: &Dialect,
    id: &str,
    kind: &str,
    name: &str,
    qualified_name: &str,
    file_path: &str,
    r: [usize; 4],
) -> Map<String, Value> {
    let mut node = Map::new();
    node.insert("id".into(), json!(id));
    node.insert("kind".into(), json!(kind));
    node.insert("name".into(), json!(name));
    node.insert("qualifiedName".into(), json!(qualified_name));
    node.insert("filePath".into(), json!(file_path));
    node.insert(
        "range".into(),
        json!({ "start": { "line": r[0], "col": r[1] }, "end": { "line": r[2], "col": r[3] } }),
    );
    node.insert("visibility".into(), json!("public"));
    node.insert("language".into(), json!(dialect.language));
    node
}

/// Sets `line` as `node`'s signature when the dialect asks for signatures.
fn sign(dialect: &Dialect, node: &mut Map<String, Value>, line: &str) {
    if dialect.signatures {
        node.insert("signature".into(), json!(line.trim()));
    }
}

fn edge(from_id: &str, to_id: &str, kind: &str, resolved: bool) -> Map<String, Value> {
    // The `incremental-ids` defect renames node ids only: edge ids are spelled
    // with the bulk scheme either way, so the control path keeps deleting the
    // bulk rows' edges and nothing but the node ids diverges.
    let id = format!("{from_id} -{kind}-> {to_id}").replace("#func:", "#fn:");
    let mut edge = Map::new();
    edge.insert("id".into(), json!(id));
    edge.insert("fromId".into(), json!(from_id));
    edge.insert("toId".into(), json!(to_id));
    edge.insert("kind".into(), json!(kind));
    edge.insert("source".into(), json!("syntactic"));
    edge.insert("engine".into(), json!("fake-parser"));
    edge.insert("resolved".into(), json!(resolved));
    edge
}

/// The whitespace-separated words of `line` when it is exactly `keyword`
/// followed by `arity` more words.
fn statement<'a>(line: &'a str, keyword: &str, arity: usize) -> Option<Vec<&'a str>> {
    let words: Vec<&str> = line.split_whitespace().collect();
    (words.len() == arity + 1 && words[0] == keyword).then(|| words[1..].to_vec())
}

fn declaration(line: &str) -> Option<&str> {
    statement(line, "fn", 1).map(|w| w[0]).filter(|name| is_word(name))
}

/// `extract` stays pure: `present` is the file set an `import` resolves
/// against, passed in by whichever walk owns it.
fn extract(
    defect: &str,
    dialect: &Dialect,
    file_path: &str,
    text: &str,
    mode: Mode,
    present: &BTreeSet<String>,
) -> Rows {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let lines: Vec<&str> = text.split('\n').collect();
    let file_id = format!("{file_path}#file");
    // Conformant: the file range ends where its content ends - trailing
    // whitespace trimmed, then (newline count, length of the last line) - which
    // is the last real line, and which a space before the last newline cannot
    // move.
    let content = text.trim_end_matches([' ', '\t', '\r', '\n', '\x0b', '\x0c']);
    let content_tail = utf16_len(content.rsplit('\n').next().unwrap_or_default());
    let [end_line, end_col] = match defect {
        "whitespace-moves-range" => [content.matches('\n').count(), utf16_len(text)],
        "file-end-past-last-line" => {
            [lines.len() - 1, utf16_len(text.rsplit('\n').next().unwrap_or_default())]
        }
        _ => [content.matches('\n').count(), content_tail],
    };
    let base_name = file_path.rsplit('/').next().unwrap_or(file_path);
    let mut file =
        node(dialect, &file_id, "File", base_name, file_path, file_path, [0, 0, end_line, end_col]);
    file.insert("visibility".into(), json!("file"));
    nodes.push(file);

    let fn_prefix = if defect == "incremental-ids" && mode == Mode::Control { "#func:" } else { "#fn:" };
    let fn_id = |name: &str| format!("{file_path}{fn_prefix}{name}");
    let declared: Vec<&str> = lines.iter().filter_map(|line| declaration(line)).collect();

    let mut fns = Vec::new();
    let mut current = file_id.clone();
    for (row, line) in lines.iter().enumerate() {
        let end = utf16_len(line.trim_end());
        if let Some(name) = declaration(line) {
            let id = fn_id(name);
            current = id.clone();
            fns.push(id.clone());
            let mut decl =
                node(dialect, &id, "Function", name, name, file_path, [row, column_of(line, "fn"), row, end]);
            sign(dialect, &mut decl, line);
            if defect == "language" {
                decl.insert("language".into(), json!("fake-dialect"));
            }
            nodes.push(decl);
            edges.push(edge(&file_id, &id, "DEFINES", true));
            edges.push(edge(&file_id, &id, "EXPORTS", true));
        } else if let Some(name) =
            statement(line, "call", 1).map(|w| w[0]).filter(|name| is_word(name) && declared.contains(name))
        {
            edges.push(edge(&current, &fn_id(name), "CALLS", defect != "same-file-rule"));
        } else if let Some(words) = statement(line, "use", 2).filter(|w| is_word(w[1])) {
            let (target, name) = (words[0], words[1]);
            let id = format!("{file_path}#use:{target}#{name}");
            let qualified_name =
                if defect == "shape" { format!("{target}:{name}") } else { format!("{target}#{name}") };
            let mut placeholder = node(
                dialect,
                &id,
                "Module",
                name,
                &qualified_name,
                file_path,
                [row, column_of(line, "use"), row, end],
            );
            placeholder.insert("visibility".into(), json!("file"));
            placeholder.insert("nativeKind".into(), json!("pending_symbol"));
            sign(dialect, &mut placeholder, line);
            if defect != "shape" {
                placeholder
                    .insert("target".into(), json!({ "scope": { "file": target }, "key": { "name": name } }));
            }
            nodes.push(placeholder);
            edges.push(edge(&current, &id, "REFERENCES", false));
            if defect == "stream-order-cross-file" {
                edges.push(edge(&current, &format!("{target}#fn:{name}"), "REFERENCES", false));
            }
        } else if let Some(target) = statement(line, "import", 1).map(|w| w[0]) {
            // The placeholder's id says whether it resolved, as the TS
            // plugin's (named by the resolved path or by the raw specifier)
            // does: a target appearing or going changes the id, so the
            // `IMPORTS` edge core repointed is deleted and sent anew.
            let resolved = present.contains(target);
            let id = if resolved {
                format!("{file_path}#import:{target}")
            } else {
                format!("{file_path}#import:{target}#external")
            };
            let mut placeholder = node(
                dialect,
                &id,
                "Module",
                target,
                target,
                file_path,
                [row, column_of(line, "import"), row, end],
            );
            placeholder.insert("visibility".into(), json!("file"));
            sign(dialect, &mut placeholder, line);
            if resolved {
                placeholder.insert("nativeKind".into(), json!("resolved_module"));
                placeholder
                    .insert("target".into(), json!({ "scope": { "file": target }, "key": { "name": "*" } }));
            } else {
                placeholder.insert("nativeKind".into(), json!("external_module"));
            }
            nodes.push(placeholder);
            edges.push(edge(&file_id, &id, "IMPORTS", false));
        }
    }

    if defect == "defines-from-symbol" && fns.len() >= 2 {
        edges.push(edge(&fns[0], &fns[1], "DEFINES", true));
    }
    if defect == "bulk-repeat" && mode == Mode::Bulk && file_path == "a.fk" {
        // No edge onto it: the control path never learns this id, so an edge
        // from the File node would pin that node against deletion.
        let id = format!("{file_path}#var:run-{}", process::id());
        nodes.push(node(dialect, &id, "Variable", "run", "run", file_path, [0, 0, 0, 0]));
    }
    if defect == "container" && mode == Mode::Bulk && file_path == "a.fk" {
        let mut container = node(dialect, "fake-container-pkg", "Module", "pkg", "pkg", "", [0, 0, 0, 0]);
        container.insert("nativeKind".into(), json!("container"));
        nodes.push(container);
    }
    Rows {
        nodes: nodes.into_iter().map(Value::Object).collect(),
        edges: edges.into_iter().map(Value::Object).collect(),
    }
}

/// The files the plugin claims, through the SDK walk real plugins use:
/// `.gitignore` layering, the baseline excludes and the dialect's
/// `exclude_dirs` apply, in component-wise path order.
fn walk_all(root: &Path, dialect: &Dialect) -> Vec<String> {
    g_mesh_plugin_sdk::walk_project(root, std::slice::from_ref(&dialect.extension), &dialect.exclude_dirs)
        .into_iter()
        .map(|path| path.as_str().to_string())
        .collect()
}

/// A missing or unreadable file reads as empty.
fn read(root: &Path, file_path: &str) -> String {
    fs::read_to_string(root.join(file_path)).unwrap_or_default()
}

fn start_semantic_engine(started: &mut bool) {
    if *started {
        return;
    }
    *started = true;
    if let Some(dir) = std::env::var_os(MARKER_DIR_ENV).filter(|dir| !dir.is_empty()) {
        append(&Path::new(&dir).join(ENGINE_MARKER), &process::id().to_string());
    }
}

/// The `incompleteReason` of a `residual-pass` whole-project pass, for a test
/// to find quoted in the kit's report.
const RESIDUAL_REASON: &str = "the fake's language server was still loading";

/// The toy persona's entry point: `bulk_root` selects the walk, otherwise
/// `root` is the project the control plane serves.
pub(super) fn run(defect: &str, bulk_root: Option<&Path>, root: Option<&Path>) {
    let dialect = Dialect::toy();
    if let Some(root) = bulk_root {
        process::exit(bulk(defect, &dialect, root));
    }
    let root = root.map(Path::to_path_buf).unwrap_or_default();
    let mut engine_started = false;
    if defect == "eager-engine" || defect == "undeclared-engine" {
        start_semantic_engine(&mut engine_started);
    }

    // Before the handshake, as an SDK plugin builds its project model: a
    // file written after this is unknown until a request says otherwise.
    let mut session = Session::new(defect, dialect, &root);

    let out: Out = std::sync::Arc::new(std::sync::Mutex::new(io::stdout()));
    handshake_as(&out, TOY_LANGUAGE, PLUGIN_VERSION);
    serve(|message| {
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        let method = method_of(&message);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method == "filesCreated" {
            let paths: Vec<String> = params
                .get("filePaths")
                .and_then(Value::as_array)
                .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if let Some(dir) = std::env::var_os(MARKER_DIR_ENV).filter(|dir| !dir.is_empty()) {
                append(&Path::new(&dir).join(NOTIFICATIONS_LOG), &paths.join(" "));
            }
            session.files_created(paths);
            if let Some(id) = id {
                write(&out, &json!({ "jsonrpc": "2.0", "id": id, "result": { "acknowledged": true } }));
            }
            return;
        }
        let Some(id) = id else { return };
        let result = match method.as_str() {
            "fileChanged" => {
                if defect == "hang" {
                    return;
                }
                let file_path = params.get("filePath").and_then(Value::as_str).unwrap_or_default();
                session.file_changed(file_path)
            }
            "semanticPass" => {
                start_semantic_engine(&mut engine_started);
                let paths: Vec<String> = params
                    .get("filePaths")
                    .and_then(Value::as_array)
                    .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let whole_project = paths.is_empty();
                let result = session.semantic_pass(paths);
                if defect == "residual-pass" && whole_project {
                    write(
                        &out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": result,
                            "incomplete": true,
                            "incompleteReason": RESIDUAL_REASON,
                            "unfinishedFiles": ["a.fk"],
                        }),
                    );
                    return;
                }
                result
            }
            _ => json!({ "acknowledged": true }),
        };
        write(&out, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    });
}

/// The control plane's state over one project: its file set and, per file,
/// the rows it last answered.
pub(super) struct Session {
    defect: String,
    dialect: Dialect,
    root: PathBuf,
    present: BTreeSet<String>,
    cache: HashMap<String, Rows>,
}

impl Session {
    /// Walks `root` for the file set now: a file written later is unknown
    /// until a request names it.
    pub(super) fn new(defect: &str, dialect: Dialect, root: &Path) -> Self {
        let present = walk_all(root, &dialect).into_iter().collect();
        Self { defect: defect.to_string(), dialect, root: root.to_path_buf(), present, cache: HashMap::new() }
    }

    /// Adds `paths` to the file set (none under `files-created-ignored`).
    pub(super) fn files_created(&mut self, paths: Vec<String>) {
        if self.defect != "files-created-ignored" {
            self.present.extend(paths);
        }
    }

    pub(super) fn file_changed(&mut self, file_path: &str) -> Value {
        file_changed(&self.defect, &self.dialect, &self.root, &mut self.cache, &mut self.present, file_path)
    }

    /// An empty `file_paths` is a whole-project pass.
    pub(super) fn semantic_pass(&self, file_paths: Vec<String>) -> Value {
        semantic_pass(&self.defect, &self.dialect, &self.root, &self.present, file_paths)
    }
}

/// The bulk walk; returns the exit status.
pub(super) fn bulk(defect: &str, dialect: &Dialect, root: &Path) -> i32 {
    match defect {
        "bulk-hang" => loop {
            thread::sleep(Duration::from_secs(1));
        },
        // A plugin that fails the way a real one does when its runtime cannot
        // even load it: a non-zero exit with nothing on stdout - with a word
        // on stderr, or (the second spelling) without one.
        "bulk-dies" => {
            g_mesh_plugin_sdk::log_line!("fk-extractor: cannot open the toy grammar");
            return 3;
        }
        "bulk-dies-silently" => return 3,
        _ => {}
    }
    let mut stdout = io::stdout().lock();
    let mut out = |value: &Value| {
        let _ = writeln!(stdout, "{value}");
    };
    let files = walk_all(root, dialect);
    let present: BTreeSet<String> = files.iter().cloned().collect();
    for file_path in files {
        let rows = extract(defect, dialect, &file_path, &read(root, &file_path), Mode::Bulk, &present);
        if defect == "stream-order-late" {
            // The File node, then every edge, then the rest of the nodes.
            out(&rows.nodes[0]);
            rows.edges.iter().for_each(&mut out);
            rows.nodes[1..].iter().for_each(&mut out);
        } else {
            rows.nodes.iter().for_each(&mut out);
            rows.edges.iter().for_each(&mut out);
        }
    }
    let _ = stdout.flush();
    0
}

fn id_of(item: &Value) -> &str {
    item.get("id").and_then(Value::as_str).unwrap_or_default()
}

fn file_changed(
    defect: &str,
    dialect: &Dialect,
    root: &Path,
    cache: &mut HashMap<String, Rows>,
    present: &mut BTreeSet<String>,
    file_path: &str,
) -> Value {
    // The file's own presence, from the disk, before it is extracted. A gone
    // (or unreadable) file has no rows: every id sent for it is deleted, as
    // the SDK's `diff_file` against an empty graph deletes them.
    let source = fs::read_to_string(root.join(file_path)).ok();
    let next = match &source {
        Some(text) => {
            present.insert(file_path.to_string());
            extract(defect, dialect, file_path, text, Mode::Control, present)
        }
        None => {
            present.remove(file_path);
            Rows { nodes: Vec::new(), edges: Vec::new() }
        }
    };
    // A file this process never answered for gets the whole file, marked
    // `complete` so core retires what it holds from an earlier process.
    // `bulk-repeat` never says `complete`: its bulk-only node then stays in
    // the index, so the defect fails `bulk-repeat` alone.
    let previous = cache.remove(file_path);
    let complete = previous.is_none() && defect != "bulk-repeat";
    let previous = previous.unwrap_or(Rows { nodes: Vec::new(), edges: Vec::new() });
    let mut upserts = [Vec::new(), Vec::new()];
    let mut deletes = [Vec::new(), Vec::new()];
    for (slot, (before, after)) in
        [(&previous.nodes, &next.nodes), (&previous.edges, &next.edges)].into_iter().enumerate()
    {
        // As the SDK's `diff_file`: a gone id is deleted, a new one upserted,
        // and a changed one (any field, the range included) is both deleted
        // and upserted; an unchanged one is not sent.
        //
        // The `stale-ranges` defect only sends ids it has never sent before,
        // so a declaration that is still there but has moved or grown is
        // never re-sent - every id check still passes, and the index keeps
        // the old range.
        let before_by_id: BTreeMap<&str, &Value> = before.iter().map(|item| (id_of(item), item)).collect();
        let after_by_id: BTreeMap<&str, &Value> = after.iter().map(|item| (id_of(item), item)).collect();
        let changed = |old: &Value, new: &Value| defect != "stale-ranges" && old != new;
        for item in before {
            if after_by_id.get(id_of(item)).is_none_or(|new| changed(item, new)) {
                deletes[slot].push(json!(id_of(item)));
            }
        }
        for item in after {
            if before_by_id.get(id_of(item)).is_none_or(|old| changed(old, item)) {
                upserts[slot].push(item.clone());
            }
        }
    }
    // A gone file is forgotten, so its re-creation is a first sighting.
    if source.is_some() {
        cache.insert(file_path.to_string(), next);
    }
    let [mut upsert_nodes, upsert_edges] = upserts;
    let [mut delete_node_ids, delete_edge_ids] = deletes;
    let empty = upsert_nodes.is_empty()
        && delete_node_ids.is_empty()
        && upsert_edges.is_empty()
        && delete_edge_ids.is_empty();
    if !empty && defect == "deletes-unknown" {
        delete_node_ids.push(json!("never-emitted-node"));
    }
    if !empty && defect == "diff-other-file" && file_path != "b.fk" {
        let other = extract(defect, dialect, "b.fk", &read(root, "b.fk"), Mode::Control, present);
        upsert_nodes.push(other.nodes[0].clone());
    }
    let mut answer = json!({
        "upsertNodes": upsert_nodes,
        "deleteNodeIds": delete_node_ids,
        "upsertEdges": upsert_edges,
        "deleteEdgeIds": delete_edge_ids,
    });
    if complete {
        answer["complete"] = json!(true);
    }
    answer
}

/// `(target, name)` of a placeholder id `<file>#use:<target>#<name>`.
fn placeholder_address(to_id: &str) -> Option<(&str, &str)> {
    let rest = &to_id[to_id.find("#use:")? + "#use:".len()..];
    let (target, name) = rest.rsplit_once('#')?;
    (!target.is_empty() && is_word(name)).then_some((target, name))
}

fn semantic_pass(
    defect: &str,
    dialect: &Dialect,
    root: &Path,
    present: &BTreeSet<String>,
    file_paths: Vec<String>,
) -> Value {
    let files = if file_paths.is_empty() { walk_all(root, dialect) } else { file_paths };
    let mut upsert_edges = Vec::new();
    for file_path in files {
        let rows = extract(defect, dialect, &file_path, &read(root, &file_path), Mode::Control, present);
        for e in &rows.edges {
            let to_id = e.get("toId").and_then(Value::as_str).unwrap_or_default();
            let Some((target, name)) = placeholder_address(to_id) else { continue };
            let from_id = e.get("fromId").and_then(Value::as_str).unwrap_or_default();
            // The semantic tier's answer crosses files, as a semantic answer may.
            let mut upgraded = edge(from_id, &format!("{target}#fn:{name}"), "REFERENCES", true);
            upgraded.insert("source".into(), json!("semantic"));
            upgraded.insert("engine".into(), json!("fake-types"));
            upsert_edges.push(Value::Object(upgraded));
        }
    }
    json!({ "upsertNodes": [], "deleteNodeIds": [], "upsertEdges": upsert_edges, "deleteEdgeIds": [] })
}
