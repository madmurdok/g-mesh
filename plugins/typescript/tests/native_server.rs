//! What the plugin does with TypeScript 7's native server, run end to end
//! through [`semantic::engine`] with the shipped manifest and fake servers:
//! it is started as `--lsp --stdio` and answers `workspace/configuration`
//! for section `typescript` with automatic type acquisition off, and a `tsc`
//! that lives under the indexed project is never probed or run.
//!
//! The fakes are shell scripts and a small `node` program, so the file is
//! unix only. The tests rewrite `PATH`, `HOME` and the working directory of
//! this process, so they hold the harness's one lock.

#![cfg(unix)]

mod no_project_code;

use std::path::PathBuf;

use g_mesh_plugin_typescript::semantic;
use no_project_code::{
    absolute, index, set_environment, shim, write, written, Scratch, A_TS, B_TS, ENVIRONMENT, TSCONFIG,
};

/// A language server that answers every request `null`, asks the client for
/// `workspace/configuration` sections `typescript` and `nobody` right after
/// `initialized`, and writes the client's reply to `$FAKE_OUT`.
const FAKE_SERVER: &str = r#"
const fs = require('fs');
let buffer = Buffer.alloc(0);
const send = (message) => {
  const text = JSON.stringify(message);
  process.stdout.write(`Content-Length: ${Buffer.byteLength(text)}\r\n\r\n${text}`);
};
const handle = (message) => {
  if (message.method === 'initialize') {
    send({ jsonrpc: '2.0', id: message.id, result: { capabilities: {} } });
  } else if (message.method === 'initialized') {
    send({ jsonrpc: '2.0', id: 9001, method: 'workspace/configuration',
           params: { items: [{ section: 'typescript' }, { section: 'nobody' }] } });
  } else if (message.method === undefined && message.id === 9001) {
    fs.writeFileSync(process.env.FAKE_OUT, JSON.stringify(message.result));
  } else if (message.method === 'exit') {
    process.exit(0);
  } else if (message.method !== undefined && message.id !== undefined) {
    send({ jsonrpc: '2.0', id: message.id, result: null });
  }
};
process.stdin.on('data', (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  for (;;) {
    const end = buffer.indexOf('\r\n\r\n');
    if (end < 0) return;
    const length = Number(/Content-Length: (\d+)/i.exec(buffer.slice(0, end).toString())[1]);
    if (buffer.length < end + 4 + length) return;
    const message = JSON.parse(buffer.slice(end + 4, end + 4 + length).toString());
    buffer = buffer.slice(end + 4 + length);
    handle(message);
  }
});
"#;

fn write_project(root: &std::path::Path) {
    write(&root.join("tsconfig.json"), TSCONFIG);
    write(&root.join("src/a.ts"), A_TS);
    write(&root.join("src/lib/b.ts"), B_TS);
}

/// **GM-518.** A `tsc` that prints `Version 7.…` on `PATH` is the server:
/// probed with `--version`, then started as `--lsp --stdio` (the manifest's
/// vtsls `--stdio` alone is not enough). The client answers its
/// `workspace/configuration` request for section `typescript` with
/// `disableAutomaticTypeAcquisition: true` and an unconfigured section with
/// `null`.
///
/// Controls: in `prepare`, extend the manifest's args instead of
/// `NATIVE_ARGS` (the argv line reads `--stdio`); drop the `typescript`
/// insertion in `configure_native` and the `typescript` section of
/// `plugin.toml` (the reply is `[null, null]`).
#[test]
fn the_native_server_is_started_lsp_stdio_and_told_to_leave_type_acquisition_off() {
    let _guard = ENVIRONMENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let node = absolute("node");
    let scratch = Scratch::new("native-wire");
    let root = scratch.0.join("project");
    write_project(&root);
    let bin = scratch.0.join("bin");
    let log = scratch.0.join("tsc.log");
    let reply = scratch.0.join("configuration.json");
    let server = scratch.0.join("fake-server.js");
    write(&server, FAKE_SERVER);
    shim(
        &bin.join("tsc"),
        &log,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo 'Version 7.0.1'; exit 0; fi\n\
             FAKE_OUT='{}' exec '{}' '{}'",
            reply.display(),
            node.display(),
            server.display()
        ),
    );
    set_environment(&[bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")], &root, &scratch.0);

    let index = index(&root);
    let mut engine = semantic::engine(&root).expect("the fake tsc 7 resolves");
    engine.answer(&[], &index).expect("the engine answers");
    // Dropping the engine runs `shutdown` and `exit` and waits for the child:
    // one pipe keeps the order, so the reply was read before the exit.
    drop(engine);

    let invocations: Vec<String> =
        std::fs::read_to_string(&log).unwrap_or_default().lines().map(str::to_string).collect();
    assert_eq!(invocations, vec!["--version", "--lsp --stdio"], "{invocations:?}");
    let sent = std::fs::read_to_string(&reply).expect("the server was told its configuration");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&sent).unwrap(),
        serde_json::json!([{ "disableAutomaticTypeAcquisition": true }, null]),
        "{sent}"
    );
}

/// **GM-518, ADR 0032.** The daemon's `PATH` can hold the project's own
/// `node_modules/.bin` (an `npm run` script, direnv, an IDE terminal), whose
/// `tsc` is the project's own `typescript`. It is never probed or run: with
/// nothing else on `PATH` no server resolves, and the log of the project's
/// shim - which would answer `Version 7.0.1` - stays absent.
///
/// Control: `outside_root` returns `Some(candidate)` unchanged.
#[test]
fn a_tsc_in_the_project_on_path_is_never_run() {
    let _guard = ENVIRONMENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("native-outside-root");
    let root = scratch.0.join("project");
    write_project(&root);
    let project_bin = root.join("node_modules/.bin");
    let project_log = scratch.0.join("project-tsc.log");
    shim(&project_bin.join("tsc"), &project_log, "echo 'Version 7.0.1'");
    set_environment(&[project_bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")], &root, &scratch.0);

    let engine = semantic::engine(&root);

    assert_eq!(written(std::slice::from_ref(&project_log)), Vec::<String>::new(), "the project's tsc ran");
    let message =
        format!("{:#}", engine.err().expect("with no server outside the project, nothing resolves"));
    assert!(message.contains("no usable TypeScript language server"), "{message}");
    assert!(message.contains("npm install -g typescript@7"), "{message}");
}

/// A later `PATH` entry outside the project still serves: the project's
/// `tsc` ahead of it is skipped unrun, and the outside one is probed.
///
/// Control: `outside_root` stops searching at the first directory holding the
/// file (the project's shim is probed).
#[test]
fn a_tsc_outside_the_project_later_on_path_still_resolves() {
    let _guard = ENVIRONMENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let scratch = Scratch::new("native-outside-later");
    let root = scratch.0.join("project");
    write_project(&root);
    let project_bin = root.join("node_modules/.bin");
    let project_log = scratch.0.join("project-tsc.log");
    shim(&project_bin.join("tsc"), &project_log, "echo 'Version 5.9.3'");
    let global = scratch.0.join("global");
    let global_log = scratch.0.join("global-tsc.log");
    shim(&global.join("tsc"), &global_log, "echo 'Version 7.0.1'");
    set_environment(
        &[project_bin, global, PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
        &root,
        &scratch.0,
    );

    semantic::engine(&root).expect("the global tsc 7 resolves");

    assert_eq!(written(std::slice::from_ref(&project_log)), Vec::<String>::new(), "the project's tsc ran");
    assert_eq!(std::fs::read_to_string(&global_log).unwrap().trim(), "--version");
}
