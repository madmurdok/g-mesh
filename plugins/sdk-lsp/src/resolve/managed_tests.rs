//! The managed servers directory as the plugins read it: where it is, which
//! version directory wins, and which Node runs an npm server. Core installs
//! into the same layout (`core/src/cli/servers.rs`).

use std::cell::Cell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::*;

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

const NPM: ManagedNpm<'static> = ManagedNpm {
    server: "pyright",
    script: "node_modules/pyright/langserver.index.js",
    probe_script: "node_modules/pyright/index.js",
};

fn managed_pyright(root: &Path, version: &str) {
    touch(&root.join("pyright").join(version).join(NPM.script));
}

fn managed_node_at(root: &Path, version: &str) -> PathBuf {
    let node =
        root.join("node").join(version).join("bin").join(format!("node{}", std::env::consts::EXE_SUFFIX));
    touch(&node);
    node
}

// ---------------------------------------------------------------------------
// Where the directory is

#[test]
fn a_non_empty_override_names_the_directory_and_an_empty_one_is_unset() {
    let home = Some(PathBuf::from("/home/u"));
    // Absolute on this platform: a Unix-style "/srv/servers" has no drive on Windows.
    let absolute = std::env::temp_dir().join("srv").join("servers");
    assert!(absolute.is_absolute());
    assert_eq!(servers_dir_from(Some(absolute.clone().into_os_string()), home.clone()), Some(absolute));
    assert_eq!(
        servers_dir_from(Some(OsString::new()), home.clone()),
        Some(PathBuf::from("/home/u/.g-mesh/servers")),
        "an empty override is no override"
    );
    assert_eq!(servers_dir_from(None, home), Some(PathBuf::from("/home/u/.g-mesh/servers")));
    assert_eq!(servers_dir_from(None, None), None, "no override and no home: no directory");
}

/// A relative override would name two places (core's cwd and the plugin's).
/// *Control:* drop the `is_absolute` check -> a relative path is returned.
#[test]
fn a_relative_override_is_ignored_not_resolved_against_the_projects_directory() {
    assert_eq!(servers_dir_from(Some(OsString::from("servers")), Some(PathBuf::from("/home/u"))), None);
    assert_eq!(servers_dir_from(Some(OsString::from("./servers")), None), None);
}

// ---------------------------------------------------------------------------
// Versions

/// *Control:* sort by file name as text -> `22.9.0` is picked over `22.24.0`.
#[test]
fn versions_are_newest_first_by_number_and_staging_directories_are_not_versions() {
    let root = tempfile::tempdir().unwrap();
    for version in ["22.9.0", "22.24.0", "4.0.0", ".staging-123"] {
        std::fs::create_dir_all(root.path().join("node").join(version)).unwrap();
    }
    std::fs::write(root.path().join("node/not-a-dir"), "").unwrap();

    let names: Vec<String> = managed_versions(root.path(), "node")
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();

    assert_eq!(names, ["22.24.0", "22.9.0", "4.0.0"]);
    assert!(managed_versions(root.path(), "absent").is_empty());
}

#[test]
fn compare_versions_is_core_s_order() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    assert_eq!(compare_versions("22.9.0", "22.24.0"), Less);
    assert_eq!(compare_versions("1.10.0", "1.9.0"), Greater);
    assert_eq!(compare_versions("2026-12-9", "2026-12-14"), Less);
    assert_eq!(compare_versions("1.2", "1.2.1"), Less);
    assert_eq!(compare_versions("1.2.3", "1.2.3"), Equal);
    assert_eq!(compare_versions("1.2.3", "1.2.x"), Less);
}

#[test]
fn native_binaries_are_listed_newest_first_and_only_when_the_file_exists() {
    let root = tempfile::tempdir().unwrap();
    let file = format!("rust-analyzer{}", std::env::consts::EXE_SUFFIX);
    touch(&root.path().join("rust-analyzer/2026-12-9/bin").join(&file));
    touch(&root.path().join("rust-analyzer/2026-12-14/bin").join(&file));
    std::fs::create_dir_all(root.path().join("rust-analyzer/2027-01-01/bin")).unwrap();

    let found = managed_binaries(root.path(), "rust-analyzer", "rust-analyzer");

    assert_eq!(
        found,
        vec![
            root.path().join("rust-analyzer/2026-12-14/bin").join(&file),
            root.path().join("rust-analyzer/2026-12-9/bin").join(&file),
        ],
        "a version directory with no binary is skipped"
    );
}

// ---------------------------------------------------------------------------
// npm servers and their Node

#[test]
fn an_npm_server_is_one_candidate_per_version_with_a_script_newest_first() {
    let root = tempfile::tempdir().unwrap();
    managed_pyright(root.path(), "1.9.0");
    managed_pyright(root.path(), "1.10.0");
    std::fs::create_dir_all(root.path().join("pyright/2.0.0/node_modules")).unwrap();
    let node = PathBuf::from("/chosen/node");

    let candidates = npm_managed_candidates(root.path(), &NPM, |_| node.clone());

    assert_eq!(candidates.len(), 2, "{candidates:#?}");
    let script = |version: &str| {
        root.path().join("pyright").join(version).join(NPM.script).to_string_lossy().into_owned()
    };
    let probe = |version: &str| {
        root.path().join("pyright").join(version).join(NPM.probe_script).to_string_lossy().into_owned()
    };
    assert_eq!(candidates[0].command, node);
    assert_eq!(candidates[0].prefix_args, vec![script("1.10.0")]);
    assert_eq!(
        candidates[0].probe,
        (node.clone(), vec![probe("1.10.0")]),
        "probed through the CLI twin script"
    );
    assert_eq!(candidates[0].origin, MANAGED_ORIGIN);
    assert_eq!(candidates[1].prefix_args, vec![script("1.9.0")]);
}

#[test]
fn node_is_not_asked_for_when_no_script_exists() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("pyright/1.0.0")).unwrap();
    let asked = Cell::new(false);

    let candidates = npm_managed_candidates(root.path(), &NPM, |_| {
        asked.set(true);
        PathBuf::from("node")
    });

    assert!(candidates.is_empty());
    assert!(!asked.get());
}

/// The managed Node is the one an npm server runs under, the newest by
/// number; with none, `node` from `PATH` stands in (its probe says why it
/// does not run).
///
/// *Control:* return `PathBuf::from("node")` first in `managed_node` -> the
/// first assertion fails.
#[test]
fn the_managed_node_is_chosen_over_node_on_path_and_the_newest_by_number() {
    let root = tempfile::tempdir().unwrap();
    managed_node_at(root.path(), "22.9.0");
    let newest = managed_node_at(root.path(), "22.24.0");

    assert_eq!(managed_node(root.path()), newest);

    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        managed_node(empty.path()),
        PathBuf::from("node"),
        "no managed Node: the bare name, from PATH"
    );
}

#[test]
fn the_managed_dir_stands_in_only_for_the_servers_own_bare_name() {
    assert!(names_default_bin(Path::new("pyright-langserver"), "pyright-langserver"));
    assert!(
        names_default_bin(Path::new("pyright-langserver.cmd"), "pyright-langserver"),
        "extension ignored"
    );
    assert!(!names_default_bin(Path::new("basedpyright-langserver"), "pyright-langserver"), "another server");
    assert!(!names_default_bin(Path::new("/usr/bin/pyright-langserver"), "pyright-langserver"), "a path");
    assert!(!names_default_bin(Path::new("./pyright-langserver"), "pyright-langserver"), "a path");
}
