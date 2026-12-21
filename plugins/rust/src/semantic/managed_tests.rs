//! The order the Rust plugin looks for rust-analyzer in, with the managed
//! servers directory (`g-mesh servers install rust`) first among the bare
//! names: the manifest's path alone; else managed, then the plugin's rustup
//! toolchain, then `PATH`. Fake managed directories under a scratch
//! directory; `Toolchain` is built by hand so no rustup is consulted.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "g-mesh-rust-managed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn managed(root: &Path, version: &str) -> PathBuf {
    let binary = root
        .join("rust-analyzer")
        .join(version)
        .join("bin")
        .join(format!("rust-analyzer{}", std::env::consts::EXE_SUFFIX));
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, "").unwrap();
    binary
}

fn toolchain_with_component(path: &str) -> Toolchain {
    Toolchain { rust_analyzer: Some(PathBuf::from(path)), ..Toolchain::default() }
}

/// *Control:* drop the `candidates.extend(lsp::managed_binaries…)` block ->
/// the first candidate is `rustup which` and this fails.
#[test]
fn the_managed_binary_comes_first_then_the_plugins_toolchain_then_path() {
    let root = Scratch::new();
    let binary = managed(&root.0, "2026-12-14");

    let found = candidates(
        Path::new(SERVER_BIN),
        &toolchain_with_component("/rustup/bin/rust-analyzer"),
        Some(&root.0),
    );

    assert_eq!(
        found,
        vec![
            (binary, lsp::MANAGED_ORIGIN),
            (PathBuf::from("/rustup/bin/rust-analyzer"), "rustup which"),
            (PathBuf::from(SERVER_BIN), "PATH"),
        ]
    );
}

/// The newest release directory by number wins among managed ones.
#[test]
fn the_newest_managed_release_is_tried_first() {
    let root = Scratch::new();
    let older = managed(&root.0, "2026-12-9");
    let newer = managed(&root.0, "2026-12-14");

    let found = candidates(Path::new(SERVER_BIN), &Toolchain::default(), Some(&root.0));

    assert_eq!(found[0], (newer, lsp::MANAGED_ORIGIN));
    assert_eq!(found[1], (older, lsp::MANAGED_ORIGIN));
}

#[test]
fn a_manifest_path_is_the_only_candidate_whatever_is_managed() {
    let root = Scratch::new();
    managed(&root.0, "2026-12-14");
    let named = root.0.join("mine/rust-analyzer");

    let found = candidates(&named, &toolchain_with_component("/rustup/bin/rust-analyzer"), Some(&root.0));

    assert_eq!(found, vec![(named, "the path the manifest names")]);
}

#[test]
fn another_bare_name_is_not_replaced_by_the_managed_binary() {
    let root = Scratch::new();
    managed(&root.0, "2026-12-14");

    let found = candidates(Path::new("ra-multiplex"), &Toolchain::default(), Some(&root.0));

    assert!(found.iter().all(|(_, origin)| *origin != lsp::MANAGED_ORIGIN), "{found:?}");
}

#[test]
fn with_nothing_managed_the_toolchain_then_path_are_tried() {
    let root = Scratch::new();
    let found = candidates(
        Path::new(SERVER_BIN),
        &toolchain_with_component("/rustup/bin/rust-analyzer"),
        Some(&root.0),
    );
    assert_eq!(
        found,
        vec![
            (PathBuf::from("/rustup/bin/rust-analyzer"), "rustup which"),
            (PathBuf::from(SERVER_BIN), "PATH")
        ]
    );
}
