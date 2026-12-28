//! A stand-in language plugin for core's tests: it speaks the control plane
//! (handshake, `Content-Length` framing, one answer per id-carrying request)
//! and records what it was sent, and knows no language at all.
//!
//! Not shipped: nothing installs it and no bundled manifest names it. Core's
//! tests write a `plugin.toml` whose `command` is
//! `${G_MESH_BIN_DIR}/g-mesh-fake-plugin`, which resolves to the cargo profile
//! directory both a daemon binary and a unit-test binary run from.
//!
//! # Arguments
//!
//! `--language <L>` (required) and `--plugin-version <V>` (default
//! `0.0.0-test`) are what the handshake reports. `--bulk-index <root>` selects
//! the one-shot NDJSON walk instead of the control plane. Any other positional
//! argument (core appends the project root) is ignored.
//!
//! # Two personas
//!
//! **Fixture** (`--dir <plugin dir>`, `core/src/daemon/test_plugin.rs`). Every
//! observation is a file in that directory, so it survives a relaunch:
//!
//! - `spawns.log`: this process's pid, appended before anything else.
//! - `bulk-walks.log`: this process's pid, appended when it is a
//!   `--bulk-index` walk, before the walk's options apply.
//! - `requests.log`: `"<method> <filePath>"` per id-carrying request, appended
//!   before it is answered.
//! - `notifications.log`: `"<method> <filePath>"` per notification
//!   (`filesCreated` as `"filesCreated a,b"`); never answered.
//! - `../frames.log`: `"<language> <method>"` per frame of either kind, shared
//!   by every fixture under the same plugins root.
//! - `fake-plugin.json`: options read once at start - `gated`, `stalling`,
//!   `memoryHungry`, `incompleteOnce`, `incompleteReason`,
//!   `exitWithoutHandshakeAfterMs` (a broken plugin: it says nothing, in
//!   either mode, and exits 1 after that long), `extractor` and `extension`
//!   (below).
//! - `handshake.allow`: a `gated` plugin's handshake waits for it.
//! - `stalled-once.marker`: a `stalling` plugin leaves the first request this
//!   directory ever receives unanswered, then writes this marker.
//! - `incomplete-once.marker`: an `incompleteOnce` plugin answers the first
//!   `semanticPass` this directory ever receives as incomplete, then writes it.
//! - `semantic-pass.gated` / `semantic-pass.allow`: while the first exists and
//!   the second does not, `semanticPass` answers are held; other frames keep
//!   being answered meanwhile.
//! - `bulk-walk.gated` / `bulk-walk.allow`: while the first exists and the
//!   second does not, a `--bulk-index` walk waits, after `bulk-walks.log`,
//!   before it streams anything.
//! - `semantic-pass.json`: the `result` of every complete `semanticPass`.
//! - `resolution-changed.json`: the `result` of every `resolutionChanged`;
//!   without it, `resolutionChanged` answers an `unknown` delta and no facts.
//! - `semantic-pass-fields.json`: an object whose fields are set on every
//!   `semanticPass` answer not taken by `incompleteOnce` (e.g. `incomplete`,
//!   `unfinishedFiles`); read per request.
//! - `semantic-passes.log`: each `semanticPass` request's `filePaths`, as a
//!   JSON array, one line per request, appended before it is answered.
//! - `file-changed.json`: an object from `filePath` to an array of
//!   `fileChanged` results. The k-th `fileChanged` for a path, counted from
//!   its `fileChanged <path>` lines in `requests.log` (so the count survives
//!   a relaunch), is answered with entry k; past the end the last entry
//!   repeats. Read per request; a path it does not name is answered as
//!   below.
//!
//! Every answer's `result` is `{}` unless one of the above says otherwise. The
//! bulk walk emits two nodes `<L>-n1`/`<L>-n2` and the edge `<L>-e1` between
//! them, with a signature/doc comment from `<root>/.<L>-nN.sig`/`.doc` when
//! present; `<root>/.<L>-bulk.ndjson` replaces the whole stream and
//! `<root>/.<L>-bulk.exit` sets the exit status after it.
//!
//! With `"extractor": "toy"` the fixture speaks the toy language of `toy.rs`
//! for language `<L>`, over the files ending in `"extension"` (default
//! `.fk`), with no defect, and each node made from a source line carries
//! that line as its `signature`:
//!
//! - the bulk walk, unless `.<L>-bulk.ndjson` replaces it, streams the toy
//!   rows of every such file under the root;
//! - the control-plane process walks the project root (its first positional
//!   argument) for its file set before its handshake; `filesCreated`, as a
//!   notification or a request, adds its paths, and a request is answered
//!   `{"acknowledged": true}`;
//! - `fileChanged` gets the toy diff of the file as it is on disk against
//!   what this process last answered for it;
//! - a complete `semanticPass` gets the toy semantic diff.
//!
//! Every scripted file above (`file-changed.json`, `semantic-pass.json`,
//! `incompleteOnce`, `resolution-changed.json`) wins over a toy answer.
//!
//! **Stub** (no `--dir`, `core/tests/it/semantic_pass_trigger.rs`). Appends each
//! received method (and `bulkIndex` for a walk) to `$G_MESH_FAKE_PLUGIN_LOG`
//! when set, answers `fileChanged`/`semanticPass` with an empty diff and any
//! other request with `{"acknowledged": true}`, and walks to one canned `File`
//! node for `seed.ts`. With `$G_MESH_FAKE_PLUGIN_STDERR_SPAM` naming a file,
//! the control-plane process also logs `g-mesh-fake-plugin: spam seq=<n> ...`
//! lines through `log_line!` in a tight loop for as long as that file exists
//! (`core/tests/it/daemon_log_lines.rs`).
//!
//! **Toy** (`--toy <defect>`, `core/tests/it/plugin_check.rs`): a conformant
//! plugin for the toy `.fk` language plus one deliberate defect, for
//! `g-mesh plugins check` to catch - see `toy.rs`. The first positional
//! argument is the project root it serves.
//!
//! All three exit 0 when core closes stdin.

use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

mod toy;

use g_mesh_plugin_sdk::framing::{read_frame, write_message};
use g_mesh_plugin_sdk::wire::CURRENT_PROTOCOL_VERSION;
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// The logs below live in `state/`, which the manifest tells the fingerprint to
/// skip: a run's logs never change the plugin's build identity.
const SPAWN_LOG: &str = "state/spawns.log";
const BULK_WALK_LOG: &str = "state/bulk-walks.log";
const REQUEST_LOG: &str = "state/requests.log";
const NOTIFICATION_LOG: &str = "state/notifications.log";
const FRAME_LOG: &str = "frames.log";
const OPTIONS_FILE: &str = "fake-plugin.json";
const HANDSHAKE_GATE: &str = "handshake.allow";
const STALL_MARKER: &str = "stalled-once.marker";
const INCOMPLETE_MARKER: &str = "incomplete-once.marker";
const SEMANTIC_ANSWER: &str = "semantic-pass.json";
const RESOLUTION_ANSWER: &str = "resolution-changed.json";
const SEMANTIC_FIELDS: &str = "semantic-pass-fields.json";
const SEMANTIC_PASS_LOG: &str = "state/semantic-passes.log";
const SEMANTIC_PASS_GATED: &str = "semantic-pass.gated";
const SEMANTIC_PASS_GATE_OPEN: &str = "semantic-pass.allow";
const BULK_WALK_GATED: &str = "bulk-walk.gated";
const BULK_WALK_GATE_OPEN: &str = "bulk-walk.allow";
const FILE_CHANGED_ANSWER: &str = "file-changed.json";
/// The only `extractor` option value.
const TOY_EXTRACTOR: &str = "toy";
const TOY_DEFAULT_EXTENSION: &str = ".fk";
const METHOD_LOG_ENV: &str = "G_MESH_FAKE_PLUGIN_LOG";
const STDERR_SPAM_ENV: &str = "G_MESH_FAKE_PLUGIN_STDERR_SPAM";

/// How often a gate file is checked for.
const GATE_POLL: Duration = Duration::from_millis(5);

/// The `memoryHungry` buffer: far above this process's idle footprint, held
/// for the process's whole life so a memory sample sees it.
const MEMORY_HOG_BYTES: usize = 200 * 1024 * 1024;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Options {
    gated: bool,
    stalling: bool,
    memory_hungry: bool,
    incomplete_once: bool,
    incomplete_reason: Option<String>,
    exit_without_handshake_after_ms: Option<u64>,
    extractor: Option<String>,
    extension: Option<String>,
}

impl Options {
    /// The toy dialect for `language` when `extractor` asks for one.
    fn toy_dialect(&self, language: &str) -> Option<toy::Dialect> {
        match self.extractor.as_deref() {
            None => None,
            Some(TOY_EXTRACTOR) => Some(toy::Dialect::new(
                language,
                self.extension.as_deref().unwrap_or(TOY_DEFAULT_EXTENSION),
                true,
            )),
            Some(other) => fail(&format!("bad {OPTIONS_FILE}: unknown extractor {other:?}")),
        }
    }
}

type Toy = Arc<Mutex<toy::Session>>;

struct Args {
    language: String,
    plugin_version: String,
    dir: Option<PathBuf>,
    bulk_root: Option<PathBuf>,
    toy_defect: Option<String>,
    /// The first positional argument: core appends the project root.
    root: Option<PathBuf>,
}

type Out = Arc<Mutex<io::Stdout>>;

fn main() {
    let args = parse_args();
    if let Some(defect) = &args.toy_defect {
        toy::run(defect, args.bulk_root.as_deref(), args.root.as_deref());
        return;
    }
    match args.dir.clone() {
        Some(dir) => fixture(&args, &dir),
        None => stub(&args),
    }
}

fn parse_args() -> Args {
    let mut language = None;
    let mut plugin_version = "0.0.0-test".to_string();
    let mut dir = None;
    let mut bulk_root = None;
    let mut toy_defect = None;
    let mut root = None;
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        let mut value = |name: &str| argv.next().unwrap_or_else(|| fail(&format!("{name} needs a value")));
        match arg.as_str() {
            "--language" => language = Some(value("--language")),
            "--plugin-version" => plugin_version = value("--plugin-version"),
            "--dir" => dir = Some(PathBuf::from(value("--dir"))),
            "--bulk-index" => bulk_root = Some(PathBuf::from(value("--bulk-index"))),
            "--toy" => toy_defect = Some(value("--toy")),
            _ => {
                if root.is_none() {
                    root = Some(PathBuf::from(arg));
                }
            }
        }
    }
    let language = language.unwrap_or_else(|| fail("--language is required"));
    Args { language, plugin_version, dir, bulk_root, toy_defect, root }
}

fn fail(message: &str) -> ! {
    g_mesh_plugin_sdk::log_line!("g-mesh-fake-plugin: {message}");
    process::exit(2);
}

fn append(path: &Path, line: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap_or_else(|err| fail(&format!("cannot open {}: {err}", path.display())));
    // One write per line: concurrent appenders never interleave a line.
    file.write_all(format!("{line}\n").as_bytes())
        .unwrap_or_else(|err| fail(&format!("cannot append to {}: {err}", path.display())));
}

fn write(out: &Out, message: &Value) {
    let mut out = out.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // A closed stdout means core is gone; the stdin EOF that follows exits.
    let _ = write_message(&mut *out, message);
}

fn wait_for(path: &Path) {
    while !path.exists() {
        thread::sleep(GATE_POLL);
    }
}

fn handshake(out: &Out, args: &Args) {
    handshake_as(out, &args.language, &args.plugin_version);
}

fn handshake_as(out: &Out, language: &str, plugin_version: &str) {
    write(
        out,
        &json!({
            "protocolVersion": CURRENT_PROTOCOL_VERSION,
            "language": language,
            "pluginVersion": plugin_version,
        }),
    );
}

/// Feeds every frame on stdin to `handle`, exiting 0 at EOF (or a broken
/// stream) and 1 on a body that is not JSON.
fn serve(mut handle: impl FnMut(Value)) -> ! {
    let mut stdin = BufReader::new(io::stdin());
    loop {
        match read_frame(&mut stdin) {
            Ok(Some(body)) => match serde_json::from_slice(&body) {
                Ok(message) => handle(message),
                Err(err) => {
                    g_mesh_plugin_sdk::log_line!("g-mesh-fake-plugin: frame body is not JSON: {err}");
                    process::exit(1);
                }
            },
            Ok(None) | Err(_) => process::exit(0),
        }
    }
}

fn method_of(message: &Value) -> String {
    message.get("method").and_then(Value::as_str).unwrap_or_default().to_string()
}

fn fixture(args: &Args, dir: &Path) {
    append(&dir.join(SPAWN_LOG), &process::id().to_string());
    if args.bulk_root.is_some() {
        append(&dir.join(BULK_WALK_LOG), &process::id().to_string());
        if dir.join(BULK_WALK_GATED).exists() {
            wait_for(&dir.join(BULK_WALK_GATE_OPEN));
        }
    }
    let options: Options = match fs::read_to_string(dir.join(OPTIONS_FILE)) {
        Ok(text) => {
            serde_json::from_str(&text).unwrap_or_else(|err| fail(&format!("bad {OPTIONS_FILE}: {err}")))
        }
        Err(_) => Options::default(),
    };
    let gated = options.gated;
    let hog = options.memory_hungry.then(|| vec![1u8; MEMORY_HOG_BYTES]);
    std::hint::black_box(&hog);

    if let Some(ms) = options.exit_without_handshake_after_ms {
        thread::sleep(Duration::from_millis(ms));
        process::exit(1);
    }

    let dialect = options.toy_dialect(&args.language).map(|dialect| dialect.excluding(exclude_dirs(dir)));
    if let Some(root) = &args.bulk_root {
        process::exit(fixture_bulk(&args.language, root, dialect.as_ref()));
    }

    // Before the handshake, as the toy persona builds its file set.
    let toy: Option<Toy> = dialect.map(|dialect| {
        let root = args.root.clone().unwrap_or_default();
        Arc::new(Mutex::new(toy::Session::new(toy::NO_DEFECT, dialect, &root)))
    });
    let out: Out = Arc::new(Mutex::new(io::stdout()));
    // stdin is served from the start, as it is while a gated handshake waits:
    // core closing stdin then still ends this process.
    let reader = {
        let out = Arc::clone(&out);
        let language = args.language.clone();
        let dir = dir.to_path_buf();
        thread::spawn(move || {
            serve(|message| fixture_frame(&out, &language, &dir, &options, toy.as_ref(), message))
        })
    };
    if gated {
        wait_for(&dir.join(HANDSHAKE_GATE));
    }
    handshake(&out, args);
    let _ = reader.join();
    drop(hog);
}

fn lock(toy: &Toy) -> std::sync::MutexGuard<'_, toy::Session> {
    toy.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn file_paths(params: &Value) -> Vec<String> {
    params
        .get("filePaths")
        .and_then(Value::as_array)
        .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn fixture_frame(
    out: &Out,
    language: &str,
    dir: &Path,
    options: &Options,
    toy: Option<&Toy>,
    message: Value,
) {
    let method = method_of(&message);
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    append(&dir.join("..").join(FRAME_LOG), &format!("{language} {method}"));
    if method == "filesCreated" {
        if let Some(toy) = toy {
            lock(toy).files_created(file_paths(&params));
        }
    }

    let id = match message.get("id") {
        Some(id) if !id.is_null() => id.clone(),
        _ => {
            let paths = match params.get("filePath").and_then(Value::as_str).filter(|path| !path.is_empty()) {
                Some(path) => path.to_string(),
                None => match params.get("filePaths").and_then(Value::as_array) {
                    Some(paths) => paths
                        .iter()
                        .map(|path| path.as_str().unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join(","),
                    None => String::new(),
                },
            };
            append(&dir.join(NOTIFICATION_LOG), &format!("{method} {paths}"));
            return;
        }
    };

    let file_path = params.get("filePath").and_then(Value::as_str).unwrap_or_default();
    append(&dir.join(REQUEST_LOG), &format!("{method} {file_path}"));
    if method == "semanticPass" {
        let file_paths = params.get("filePaths").cloned().unwrap_or(Value::Array(Vec::new()));
        append(&dir.join(SEMANTIC_PASS_LOG), &file_paths.to_string());
    }

    let stall_marker = dir.join(STALL_MARKER);
    if options.stalling && !stall_marker.exists() {
        let _ = fs::write(&stall_marker, format!("{}\n", process::id()));
        return;
    }

    let answer = {
        let out = Arc::clone(out);
        let dir = dir.to_path_buf();
        let incomplete_once = options.incomplete_once;
        let reason = options.incomplete_reason.clone();
        let method = method.clone();
        let toy = toy.cloned();
        move || {
            let answer = fixture_answer(&dir, &method, &params, id, incomplete_once, reason, toy.as_ref());
            write(&out, &answer);
        }
    };
    if method == "semanticPass" && dir.join(SEMANTIC_PASS_GATED).exists() {
        // Held on its own thread so later frames are still answered meanwhile.
        let gate = dir.join(SEMANTIC_PASS_GATE_OPEN);
        thread::spawn(move || {
            wait_for(&gate);
            answer();
        });
    } else {
        answer();
    }
}

/// The `file-changed.json` entry for this `fileChanged` of `file_path`, whose
/// own line `requests.log` already holds.
fn scripted_file_change(dir: &Path, file_path: &str) -> Option<Value> {
    let text = fs::read_to_string(dir.join(FILE_CHANGED_ANSWER)).ok()?;
    let mut answers: Map<String, Value> =
        serde_json::from_str(&text).unwrap_or_else(|err| fail(&format!("bad {FILE_CHANGED_ANSWER}: {err}")));
    let Value::Array(mut entries) = answers.remove(file_path)? else {
        fail(&format!("bad {FILE_CHANGED_ANSWER}: {file_path:?} is not an array"));
    };
    let line = format!("fileChanged {file_path}");
    let seen =
        fs::read_to_string(dir.join(REQUEST_LOG)).unwrap_or_default().lines().filter(|l| *l == line).count();
    let k = seen.max(1).min(entries.len());
    (k > 0).then(|| entries.swap_remove(k - 1))
}

fn fixture_answer(
    dir: &Path,
    method: &str,
    params: &Value,
    id: Value,
    incomplete_once: bool,
    reason: Option<String>,
    toy: Option<&Toy>,
) -> Value {
    let incomplete_marker = dir.join(INCOMPLETE_MARKER);
    if incomplete_once && method == "semanticPass" && !incomplete_marker.exists() {
        let _ = fs::write(&incomplete_marker, format!("{}\n", process::id()));
        let mut response = json!({ "jsonrpc": "2.0", "id": id, "result": {}, "incomplete": true });
        if let Some(reason) = reason {
            response["incompleteReason"] = Value::String(reason);
        }
        return response;
    }
    let file_path = params.get("filePath").and_then(Value::as_str).unwrap_or_default();
    if method == "fileChanged" {
        if let Some(result) = scripted_file_change(dir, file_path) {
            return json!({ "jsonrpc": "2.0", "id": id, "result": result });
        }
    }
    let mut response = json!({ "jsonrpc": "2.0", "id": id, "result": {} });
    if method == "semanticPass" {
        if let Ok(text) = fs::read_to_string(dir.join(SEMANTIC_ANSWER)) {
            let result: Value = serde_json::from_str(&text)
                .unwrap_or_else(|err| fail(&format!("bad {SEMANTIC_ANSWER}: {err}")));
            response["result"] = result;
        } else if let Some(toy) = toy {
            response["result"] = lock(toy).semantic_pass(file_paths(params));
        }
        if let Ok(text) = fs::read_to_string(dir.join(SEMANTIC_FIELDS)) {
            let fields: Map<String, Value> = serde_json::from_str(&text)
                .unwrap_or_else(|err| fail(&format!("bad {SEMANTIC_FIELDS}: {err}")));
            for (field, value) in fields {
                response[field.as_str()] = value;
            }
        }
    }
    if method == "resolutionChanged" {
        let result = match fs::read_to_string(dir.join(RESOLUTION_ANSWER)) {
            Ok(text) => serde_json::from_str(&text)
                .unwrap_or_else(|err| fail(&format!("bad {RESOLUTION_ANSWER}: {err}"))),
            Err(_) => json!({ "delta": { "kind": "unknown", "reason": "no scripted answer" } }),
        };
        return json!({ "jsonrpc": "2.0", "id": id, "result": result });
    }
    if let Some(toy) = toy {
        match method {
            "fileChanged" => response["result"] = lock(toy).file_changed(file_path),
            "filesCreated" => response["result"] = json!({ "acknowledged": true }),
            _ => {}
        }
    }
    response
}

/// The `[plugin.workspace] exclude_dirs` of the `plugin.toml` in `dir`, as
/// the SDK reads them for a real plugin's walk; none without a readable one.
fn exclude_dirs(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("plugin.toml"))
        .ok()
        .and_then(|text| g_mesh_manifest::parse(&text).ok())
        .and_then(|manifest| manifest.plugin)
        .map(|plugin| plugin.workspace.exclude_dirs)
        .unwrap_or_default()
}

/// The fixture's walk; returns the exit status.
fn fixture_bulk(language: &str, root: &Path, toy: Option<&toy::Dialect>) -> i32 {
    let optional = |name: String| fs::read_to_string(root.join(name)).ok();
    let mut stdout = io::stdout().lock();

    if let Some(stream) = optional(format!(".{language}-bulk.ndjson")) {
        let _ = stdout.write_all(stream.as_bytes());
        let _ = stdout.flush();
        return optional(format!(".{language}-bulk.exit"))
            .and_then(|code| code.trim().parse().ok())
            .unwrap_or(0);
    }
    if let Some(dialect) = toy {
        drop(stdout);
        return toy::bulk(toy::NO_DEFECT, dialect, root);
    }

    let node = |n: u32, file: &str| {
        let id = format!("{language}-n{n}");
        let mut node = Map::new();
        node.insert("id".into(), json!(id));
        if let Some(signature) = optional(format!(".{id}.sig")) {
            node.insert("signature".into(), json!(signature));
        }
        if let Some(doc) = optional(format!(".{id}.doc")) {
            node.insert("docComment".into(), json!(doc));
        }
        node.insert("kind".into(), json!("Function"));
        node.insert("name".into(), json!(id));
        node.insert("qualifiedName".into(), json!(id));
        node.insert("filePath".into(), json!(format!("src/{language}-{file}.src")));
        node.insert(
            "range".into(),
            json!({ "start": { "line": 0, "col": 0 }, "end": { "line": 1, "col": 0 } }),
        );
        node.insert("visibility".into(), json!("public"));
        node.insert("language".into(), json!(language));
        Value::Object(node)
    };
    let edge = json!({
        "id": format!("{language}-e1"),
        "fromId": format!("{language}-n1"),
        "toId": format!("{language}-n2"),
        "kind": "CALLS",
        "source": "syntactic",
        "engine": "tree-sitter",
        "resolved": true,
    });
    for item in [node(1, "a"), node(2, "b"), edge] {
        let _ = writeln!(stdout, "{item}");
    }
    let _ = stdout.flush();
    0
}

fn stub(args: &Args) {
    let log = std::env::var_os(METHOD_LOG_ENV).map(PathBuf::from);
    let record = move |entry: &str| {
        if let Some(log) = &log {
            append(log, entry);
        }
    };

    if args.bulk_root.is_some() {
        record("bulkIndex");
        let node = json!({
            "id": "n1",
            "kind": "File",
            "name": "seed.ts",
            "qualifiedName": "seed.ts",
            "filePath": "seed.ts",
            "range": { "start": { "line": 0, "col": 0 }, "end": { "line": 0, "col": 0 } },
            "visibility": "file",
            "language": args.language,
        });
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{node}");
        let _ = stdout.flush();
        return;
    }

    let out: Out = Arc::new(Mutex::new(io::stdout()));
    handshake(&out, args);
    if let Some(gate) = std::env::var_os(STDERR_SPAM_ENV).filter(|v| !v.is_empty()) {
        let gate = PathBuf::from(gate);
        thread::spawn(move || spam_stderr(&gate));
    }
    serve(|message| {
        let method = method_of(&message);
        record(&method);
        // Only an absent id is a notification here; a null one is answered.
        let Some(id) = message.get("id").cloned() else { return };
        let result = if method == "fileChanged" || method == "semanticPass" {
            json!({ "upsertNodes": [], "deleteNodeIds": [], "upsertEdges": [], "deleteEdgeIds": [] })
        } else {
            json!({ "acknowledged": true })
        };
        write(&out, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    });
}

/// Waits for `gate` to exist, then logs multi-argument lines as fast as it can
/// until `gate` is removed. Line `n` is
/// `g-mesh-fake-plugin: spam seq=<n> a=<3n> b=<7n> c=<n%13> end=<n>`.
fn spam_stderr(gate: &Path) {
    wait_for(gate);
    let mut n: u64 = 0;
    loop {
        // Checked every 64 lines: a stat per line would throttle the writes
        // this loop exists to make.
        if n.is_multiple_of(64) && !gate.exists() {
            return;
        }
        g_mesh_plugin_sdk::log_line!(
            "g-mesh-fake-plugin: spam seq={} a={} b={} c={} end={}",
            n,
            n * 3,
            n * 7,
            n % 13,
            n
        );
        n += 1;
    }
}
