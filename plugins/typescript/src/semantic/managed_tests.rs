//! The order typescript looks for its server in, with the managed servers
//! directory (`g-mesh servers install typescript`) in the middle of it: a path the
//! manifest names, else the managed native server, the native `PATH`
//! spellings, the managed vtsls, and `vtsls` on `PATH`. Built on fake
//! managed directories under a scratch directory; no real server is needed.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "g-mesh-typescript-managed-{}-{}",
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

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

/// A managed vtsls `version` and a managed Node; returns the script and the Node.
fn managed(root: &Path, version: &str) -> (PathBuf, PathBuf) {
    let script = root.join("vtsls").join(version).join("node_modules/@vtsls/language-server/bin/vtsls.js");
    touch(&script);

    let node = root.join("node/22.24.0/bin").join(format!("node{}", std::env::consts::EXE_SUFFIX));
    touch(&node);
    (script, node)
}

fn origins(candidates: &[Candidate]) -> Vec<&'static str> {
    candidates.iter().map(|candidate| candidate.origin).collect()
}

/// The managed vtsls comes after the native `PATH` spellings and before
/// `vtsls` on `PATH`.
///
/// *Control:* drop the `candidates.extend(lsp::npm_managed_candidates…)` in
/// `candidates` -> no candidate is managed and this fails.
#[test]
fn the_managed_copy_comes_first_then_path_for_the_default_name() {
    let root = Scratch::new();
    let (script, node) = managed(&root.0, "1.0.0");

    let found = candidates(Path::new(SERVER_BIN), &[], Some(&root.0));

    let at = found
        .iter()
        .position(|candidate| candidate.origin == lsp::MANAGED_ORIGIN)
        .unwrap_or_else(|| panic!("a managed candidate: {found:#?}"));
    assert_eq!(found[at].command, node, "run by the managed Node, not whatever `node` PATH holds");
    assert_eq!(found[at].prefix_args, vec![script.to_string_lossy().into_owned()]);
    assert!(found[..at].iter().all(expects_native), "only the native group precedes it: {found:#?}");
    assert!(found.len() > at + 1, "PATH spellings follow: {found:#?}");
    assert!(origins(&found[at + 1..]).iter().all(|origin| *origin != lsp::MANAGED_ORIGIN), "{found:#?}");
    assert!(found[at + 1..].iter().all(|candidate| !expects_native(candidate)), "{found:#?}");
}

/// A path the manifest names is the only candidate: someone chose that
/// server, and a managed one must not take its place.
#[test]
fn a_manifest_path_is_the_only_candidate_whatever_is_managed() {
    let root = Scratch::new();
    managed(&root.0, "1.0.0");
    let named = root.0.join("my").join(SERVER_BIN);

    let found = candidates(&named, &[], Some(&root.0));

    assert!(found.iter().all(|candidate| candidate.origin != lsp::MANAGED_ORIGIN), "{found:#?}");
    assert_eq!(found.len(), candidates(&named, &[], None).len(), "the same as with no managed directory");
}

#[test]
fn another_bare_name_is_not_replaced_by_the_managed_copy() {
    let root = Scratch::new();
    managed(&root.0, "1.0.0");

    let found = candidates(Path::new("typescript-language-server"), &[], Some(&root.0));

    assert!(found.iter().all(|candidate| candidate.origin != lsp::MANAGED_ORIGIN), "{found:#?}");
}

#[test]
fn with_nothing_managed_only_path_is_tried() {
    let root = Scratch::new();
    let with_empty = candidates(Path::new(SERVER_BIN), &[], Some(&root.0));
    let without = candidates(Path::new(SERVER_BIN), &[], None);
    assert_eq!(origins(&with_empty), origins(&without));
    assert!(with_empty.iter().all(|candidate| candidate.origin != lsp::MANAGED_ORIGIN));
}

/// The managed copy resolves ahead of `vtsls` on `PATH`: run end to end
/// through `resolve_among` with a fake managed Node that answers
/// `--version`. The native `tsc`/`tsgo` `PATH` spellings, which precede it,
/// are left out, so a native server on this host's `PATH` cannot win.
#[cfg(unix)]
#[test]
fn a_managed_server_resolves_through_the_managed_node_ahead_of_path() {
    use std::os::unix::fs::PermissionsExt;
    let root = Scratch::new();
    let (script, node) = managed(&root.0, "1.0.0");
    std::fs::write(&node, "#!/bin/sh\necho 9.9.9\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();

    let vtsls_only: Vec<Candidate> = candidates(Path::new(SERVER_BIN), &[], Some(&root.0))
        .into_iter()
        .filter(|candidate| !expects_native(candidate))
        .collect();
    let (resolved, server) = resolve_among(vtsls_only, PROBE_BUDGET).expect("the managed copy answers");

    assert_eq!(resolved.origin, lsp::MANAGED_ORIGIN);
    assert_eq!(resolved.command, node);
    assert_eq!(resolved.prefix_args, vec![script.to_string_lossy().into_owned()]);
    assert!(resolved.version.contains("9.9.9"), "{}", resolved.version);
    assert_eq!(server, Server::Vtsls, "a bare version is vtsls");
}
