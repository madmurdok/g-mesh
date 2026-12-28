//! The handshake the built binary sends core reports the `plugin_version`
//! its `plugin.toml` declares. `g-mesh plugins list` prints the manifest's
//! copy without running the plugin, and core quotes the handshake's copy when
//! it refuses a protocol mismatch, so the two must name one version. The
//! binary is spawned rather than its source read: a build that was never
//! rerun after a version change must fail here.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use g_mesh_wire::Handshake;

const MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml"));

/// Reads one `Content-Length`-framed message.
fn read_frame(stdout: &mut impl BufRead) -> Vec<u8> {
    let mut length = None;
    loop {
        let mut line = String::new();
        stdout.read_line(&mut line).expect("the plugin closed its stdout mid-frame");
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
    stdout.read_exact(&mut body).expect("a full frame body");
    body
}

#[test]
fn the_handshake_reports_the_version_the_manifest_declares() {
    let plugin = g_mesh_manifest::parse(MANIFEST).unwrap().plugin.expect("plugin.toml declares [plugin]");
    let declared = plugin.plugin_version.expect("plugin.toml declares plugin_version");

    let scratch = std::env::temp_dir().join(format!("g-mesh-ts-handshake-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_g-mesh-plugin-typescript"))
        .arg(&scratch)
        .current_dir(&scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the plugin binary spawns");
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let frame = read_frame(&mut stdout);
    drop(child.stdin.take());
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&scratch);

    let handshake: Handshake = serde_json::from_slice(&frame).expect("the first frame is the handshake");
    assert_eq!(handshake.language, "typescript");
    assert_eq!(
        handshake.plugin_version, declared,
        "the handshake reports {}, but plugin.toml declares {declared}: plugin.toml is stale or the \
         binary needs rebuilding",
        handshake.plugin_version
    );
}
