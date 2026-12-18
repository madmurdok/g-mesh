//! [`unless_probe`] against a real accepted connection of the project's
//! transport (a Unix socket or a named pipe), driven by a blocking client the
//! way `control::lock::is_listening` and the shim connect.

use std::future::Future;
use std::io::Write;
use std::task::Poll;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use super::{unless_probe, SessionTransport};
use crate::ipc;
use crate::paths::state_dir::StateDir;

const INITIALIZE: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"t\",\"version\":\"0\"}}}\n";

const PROBE: &[u8] = &[ipc::PROBE_BYTE];

/// Bounds every wait on the client thread or the accepted connection.
const DEADLINE: Duration = Duration::from_secs(30);

/// Accepts one connection from a client that writes `chunks` (pausing
/// between them, so each can arrive as its own read) and then hangs up, and
/// returns what [`unless_probe`] made of it.
async fn accept_from(chunks: Vec<&'static [u8]>) -> anyhow::Result<Option<SessionTransport>> {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = ipc::endpoint_for(&StateDir::at(dir.path())).expect("a temp dir has a final component");
    let mut listener = ipc::Listener::bind(&endpoint).unwrap().into_async().unwrap();

    // Polled once before the client connects, so the accept is already
    // waiting: a named pipe whose client connected and hung up before the
    // server's connect fails it (ERROR_NO_DATA), while a connect already
    // pending completes and keeps the written bytes readable.
    let mut accept = std::pin::pin!(listener.accept());
    let mut first = None;
    std::future::poll_fn(|cx| {
        first = Some(accept.as_mut().poll(cx));
        Poll::Ready(())
    })
    .await;

    let client = tokio::task::spawn_blocking(move || {
        let mut stream = ipc::Stream::connect(&endpoint).expect("failed to connect");
        for (i, chunk) in chunks.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            stream.write_all(chunk).expect("failed to write");
            stream.flush().expect("failed to flush");
        }
    });
    let stream = match first {
        Some(Poll::Ready(accepted)) => accepted,
        _ => tokio::time::timeout(DEADLINE, accept).await.expect("accept timed out"),
    }
    .unwrap();
    let outcome = tokio::time::timeout(DEADLINE, unless_probe(stream)).await.expect("unless_probe hung");
    client.await.expect("the client panicked");
    drop(dir);
    outcome
}

/// Everything the session's reader yields until the peer's hang-up (EOF on
/// Unix; possibly a broken-pipe error on Windows, which ends it the same way).
async fn drain(transport: SessionTransport) -> Vec<u8> {
    let (mut read, _write) = transport;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        match tokio::time::timeout(DEADLINE, read.read(&mut buf)).await.expect("read hung") {
            Ok(0) | Err(_) => return bytes,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
        }
    }
}

/// A connection whose first byte is the probe byte is no MCP session.
#[tokio::test]
async fn a_probe_byte_ends_the_connection_quietly() {
    let outcome = accept_from(vec![PROBE]).await;
    assert!(matches!(outcome, Ok(None)), "a probe must be told apart: {:?}", outcome.map(|t| t.is_some()));
}

/// A peer that hangs up without a byte is not a probe: the handshake gets it
/// (or the read error does), so the daemon logs it.
#[tokio::test]
async fn a_silent_hang_up_is_not_a_probe() {
    let outcome = accept_from(Vec::new()).await;
    assert!(!matches!(outcome, Ok(None)), "a silent hang-up must reach the handshake and be logged");
}

/// A partial initialize is not a probe, and reaches the handshake intact.
#[tokio::test]
async fn a_partial_initialize_reaches_the_handshake_intact() {
    let partial = &INITIALIZE[..40];
    let transport = accept_from(vec![partial])
        .await
        .expect("data was sent, so the first read succeeds")
        .expect("a partial initialize is no probe");
    assert_eq!(drain(transport).await, partial);
}

/// An initialize split across two writes reaches the handshake whole and in
/// order: the bytes [`unless_probe`] looked at are replayed, not consumed.
#[tokio::test]
async fn an_initialize_split_across_writes_is_replayed_in_order() {
    let transport = accept_from(vec![&INITIALIZE[..3], &INITIALIZE[3..]])
        .await
        .expect("data was sent, so the first read succeeds")
        .expect("an initialize is no probe");
    assert_eq!(String::from_utf8_lossy(&drain(transport).await), String::from_utf8_lossy(INITIALIZE));
}
