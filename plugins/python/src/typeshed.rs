//! A trimmed copy of pyright's bundled typeshed for the semantic tier: the
//! whole `stdlib/` and only the `stubs/<Dist>` distributions whose modules
//! the project imports (plus the stub distributions those depend on).
//!
//! pyright reads every third-party stub distribution it is given; with the
//! copy as `python.analysis.typeshedPaths` it reads only the ones the project
//! can reach. The design, the matching rules and the cache layout are in
//! `docs/design/GM-779-python-pass-speedup-choice.md`, section 9.
//!
//! The kept set is computed once, when the semantic engine is built, and
//! holds for the plugin process's life.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use g_mesh_plugin_sdk::walk_project;

use crate::extractor::syntax::dotted_segments;

/// The directory under the cache root that holds the copies.
const CACHE_SUBDIR: &str = "pyright-typeshed";

/// The file in a copy that lists its kept distributions, one per line,
/// sorted. Its mtime is the copy's last use.
const KEPT_FILE: &str = "KEPT";

/// Prefix of a copy still being written.
const STAGING_PREFIX: &str = ".staging-";

/// A copy unused for this long is deleted by [`sweep`].
const UNUSED_COPY_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A staging directory this old belongs to a writer that died.
const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

/// How long the import scan may run before [`trim`] gives up and pyright
/// gets its whole bundled typeshed. The scan runs inside the factory, in the
/// plugin's message loop, so every queued `fileChanged` waits for it, and
/// core times a `fileChanged` out after 30 s. Ten seconds leaves the other
/// twenty for the copy, the spawn and the queue, and covers about 40 MB of
/// Python at the measured ~4.4 MB/s (SQLAlchemy, 19 MB: 4.3 s).
pub(crate) const SCAN_BUDGET: Duration = Duration::from_secs(10);

/// What [`trim`] made, for the caller's log line.
#[derive(Debug)]
pub(crate) struct Trimmed {
    /// The copy to hand pyright as `typeshedPaths`.
    pub(crate) path: PathBuf,
    /// The kept `stubs/` distributions, dependency closure included.
    pub(crate) kept: BTreeSet<String>,
    /// How many project files the import scan read.
    pub(crate) files: usize,
    /// How long the import scan took.
    pub(crate) scan: Duration,
}

/// Builds or reuses the trimmed copy for the project at `root`, run by the
/// pyright whose entry point is `entry`, under the cache root `cache`.
///
/// `Err` is the reason pyright runs with its whole bundled typeshed instead.
pub(crate) fn trim(entry: &Path, root: &Path, cache: Option<&Path>) -> Result<Trimmed, String> {
    let typeshed = bundled_typeshed(entry).ok_or_else(|| {
        format!(
            "no bundled typeshed (dist/typeshed-fallback with stdlib/VERSIONS and commit.txt) next to {}",
            entry.display()
        )
    })?;
    let cache = cache.ok_or("no cache directory (no home directory)")?;
    let dir = cache.join(CACHE_SUBDIR);
    fs::create_dir_all(&dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;

    let started = Instant::now();
    let (imports, files) = project_imports(root, started + SCAN_BUDGET).map_err(|files| {
        format!("the import scan passed its {} s budget after {files} files", SCAN_BUDGET.as_secs())
    })?;
    let scan = started.elapsed();

    let index =
        StubIndex::read(&typeshed).map_err(|error| format!("cannot read {}: {error}", typeshed.display()))?;
    let kept = kept(&index, &imports);
    let path = trimmed_copy(&typeshed, &kept, &dir)
        .map_err(|error| format!("cannot build the trimmed copy under {}: {error}", dir.display()))?;
    sweep(&dir, &path, SystemTime::now());
    Ok(Trimmed { path, kept, files, scan })
}

/// The `dist/typeshed-fallback` of the pyright package whose language-server
/// entry point is `entry`: `.../node_modules/pyright/langserver.index.js`
/// (a symlink to it is followed), or a Windows `.cmd` shim with
/// `node_modules/pyright` beside it. A bare `entry` is looked up on `PATH`,
/// as the spawn does. `None` when it is not there or lacks `stdlib/VERSIONS`
/// or `commit.txt`.
fn bundled_typeshed(entry: &Path) -> Option<PathBuf> {
    let entry = on_path(entry)?.canonicalize().ok()?;
    let package = if entry.file_name().is_some_and(|name| name == "langserver.index.js") {
        entry.parent()?.to_path_buf()
    } else if entry.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cmd")) {
        entry.parent()?.join("node_modules").join("pyright")
    } else {
        return None;
    };
    let typeshed = package.join("dist").join("typeshed-fallback");
    (typeshed.join("stdlib").join("VERSIONS").is_file() && typeshed.join("commit.txt").is_file())
        .then_some(typeshed)
}

/// `command` itself when it names a directory, else the first executable
/// file of that name in a `PATH` directory, the one a spawn of the bare
/// name runs.
fn on_path(command: &Path) -> Option<PathBuf> {
    if command.components().count() != 1 {
        return Some(command.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(command))
        .find(|candidate| is_executable(candidate))
}

/// Whether `path` is a file the OS would run: on Unix, one with an execute
/// bit set.
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Every absolute module name the project's `.py`/`.pyi` files import, and
/// how many files were read. The walk is the indexer's own
/// ([`walk_project`] with [`EXCLUDE_DIRS`](crate::project::EXCLUDE_DIRS)),
/// so `.gitignore`d and venv directories are never read. An unreadable file
/// is skipped.
///
/// `Err(files read)` when `deadline` passes before the last file: a partial
/// set must never trim, since it would drop the stubs of imports not yet
/// seen.
pub(crate) fn project_imports(root: &Path, deadline: Instant) -> Result<(BTreeSet<String>, usize), usize> {
    let extensions = vec![".py".to_string(), ".pyi".to_string()];
    let exclude: Vec<String> = crate::project::EXCLUDE_DIRS.iter().map(|dir| (*dir).to_string()).collect();
    let mut imports = BTreeSet::new();
    let mut files = 0;
    for path in walk_project(root, &extensions, &exclude) {
        if Instant::now() >= deadline {
            return Err(files);
        }
        let Ok(bytes) = fs::read(path.to_absolute(root)) else {
            continue;
        };
        files += 1;
        imports.extend(imports_in(&String::from_utf8_lossy(&bytes)));
    }
    Ok((imports, files))
}

/// The dotted module names of every absolute `import a.b` and
/// `from a.b import x` in `source`, at any depth (functions, `try`,
/// `if TYPE_CHECKING`, and inside a syntax error's partial tree). Relative
/// imports and `from __future__` are skipped.
fn imports_in(source: &str) -> Vec<String> {
    let Some(tree) = crate::extractor::parse(source) else {
        return Vec::new();
    };
    let dotted = |node: tree_sitter::Node| dotted_segments(node, source).map(|segments| segments.join("."));
    let mut found = Vec::new();
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        match node.kind() {
            "import_statement" => {
                let mut names = node.walk();
                for name in node.children_by_field_name("name", &mut names) {
                    let module = if name.kind() == "aliased_import" {
                        name.child_by_field_name("name")
                    } else {
                        Some(name)
                    };
                    found.extend(module.and_then(dotted));
                }
            }
            "import_from_statement" => {
                found.extend(
                    node.child_by_field_name("module_name")
                        .filter(|module| module.kind() != "relative_import")
                        .and_then(dotted),
                );
            }
            _ => {}
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return found;
            }
        }
    }
}

/// The module keys of every `stubs/<Dist>` distribution of a typeshed, and
/// the stub distributions each one depends on.
#[derive(Debug, Default)]
struct StubIndex {
    /// A key's dotted segments and the distribution (directory name) it
    /// belongs to.
    keys: Vec<(Vec<String>, String)>,
    /// Each distribution's `types-*` dependencies, PEP 503 normalised.
    deps: BTreeMap<String, Vec<String>>,
}

impl StubIndex {
    /// Reads `<typeshed>/stubs/`. Keys: a directory `x` with `__init__.pyi`
    /// or a file `x.pyi` gives `x`; a directory without `__init__.pyi` is a
    /// namespace package and gives `x.<child>` for each child directory or
    /// `.pyi` file instead. `METADATA.toml` and `@`-prefixed entries are not
    /// modules.
    fn read(typeshed: &Path) -> io::Result<StubIndex> {
        let mut index = StubIndex::default();
        for dist in fs::read_dir(typeshed.join("stubs"))? {
            let dist = dist?;
            if !dist.file_type()?.is_dir() {
                continue;
            }
            let name = dist.file_name().to_string_lossy().into_owned();
            let path = dist.path();
            for entry in fs::read_dir(&path)? {
                let entry = entry?;
                let entry_name = entry.file_name().to_string_lossy().into_owned();
                if entry_name == "METADATA.toml" || entry_name.starts_with('@') {
                    continue;
                }
                if entry.path().is_dir() {
                    if entry.path().join("__init__.pyi").is_file() {
                        index.keys.push((vec![entry_name], name.clone()));
                        continue;
                    }
                    for child in fs::read_dir(entry.path())? {
                        let child = child?;
                        let child_name = child.file_name().to_string_lossy().into_owned();
                        if child_name.starts_with('@') || child_name == "__pycache__" {
                            continue;
                        }
                        let key = if child.path().is_dir() {
                            child_name
                        } else if let Some(stem) = child_name.strip_suffix(".pyi") {
                            stem.to_string()
                        } else {
                            continue;
                        };
                        index.keys.push((vec![entry_name.clone(), key], name.clone()));
                    }
                } else if let Some(stem) = entry_name.strip_suffix(".pyi") {
                    index.keys.push((vec![stem.to_string()], name.clone()));
                }
            }
            index.deps.insert(name, stub_dependencies(&path.join("METADATA.toml")));
        }
        Ok(index)
    }
}

/// The `types-*` entries of a `METADATA.toml`'s `dependencies`, as
/// normalised distribution names; empty when the file is missing or does not
/// parse. Other dependencies are packages, not stubs.
fn stub_dependencies(metadata: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(metadata) else {
        return Vec::new();
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    let Some(dependencies) = table.get("dependencies").and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    dependencies
        .iter()
        .filter_map(|value| value.as_str())
        .filter_map(|spec| spec.strip_prefix("types-"))
        .map(|spec| {
            let end = spec.find(['<', '>', '=', '!', '~', ' ', '[', ';']).unwrap_or(spec.len());
            normalise(&spec[..end])
        })
        .filter(|name| !name.is_empty())
        .collect()
}

/// PEP 503 normalisation: lowercase, every run of `-`, `_`, `.` as one `-`.
fn normalise(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut in_run = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !in_run {
                out.push('-');
            }
            in_run = true;
        } else {
            out.extend(ch.to_lowercase());
            in_run = false;
        }
    }
    out
}

/// The distributions of `index` that `imports` reach: a key matches an
/// import when one is a segment prefix of the other (`google.protobuf.x`
/// matches key `google.protobuf`; a bare `google` matches every `google.*`
/// key), then the `types-*` dependencies of every kept one, transitively.
fn kept(index: &StubIndex, imports: &BTreeSet<String>) -> BTreeSet<String> {
    let mut kept = BTreeSet::new();
    for import in imports {
        let segments: Vec<&str> = import.split('.').collect();
        for (key, dist) in &index.keys {
            let shared = key.len().min(segments.len());
            if key[..shared].iter().zip(&segments[..shared]).all(|(a, b)| a == b) {
                kept.insert(dist.clone());
            }
        }
    }
    let by_normalised: BTreeMap<String, &String> =
        index.deps.keys().map(|dist| (normalise(dist), dist)).collect();
    let mut todo: Vec<String> = kept.iter().cloned().collect();
    while let Some(dist) = todo.pop() {
        for dependency in index.deps.get(&dist).into_iter().flatten() {
            if let Some(&name) = by_normalised.get(dependency) {
                if kept.insert(name.clone()) {
                    todo.push(name.clone());
                }
            }
        }
    }
    kept
}

/// The copy of `typeshed` with `stdlib/`, `commit.txt` and the `kept`
/// `stubs/` distributions, at `<dir>/<commit>-<fnv64 of kept>`. Reused when
/// it exists and its `KEPT` lists exactly `kept` (its mtime is touched);
/// otherwise written to a staging directory and renamed into place. A copy
/// another process renamed into place first is used if its `KEPT` matches.
///
/// An existing target is never deleted or replaced: another daemon's pyright
/// may be reading it. A target whose `KEPT` does not match (a hash collision
/// or a damaged copy) is an `Err`, and [`sweep`] removes it once unused.
fn trimmed_copy(typeshed: &Path, kept: &BTreeSet<String>, dir: &Path) -> io::Result<PathBuf> {
    let commit = fs::read_to_string(typeshed.join("commit.txt"))?;
    let commit: String = commit.trim().chars().take(12).collect();
    let listing = kept.iter().map(String::as_str).collect::<Vec<_>>().join("\n");
    let target = dir.join(format!("{commit}-{:016x}", fnv1a64(listing.as_bytes())));

    if kept_matches(&target, &listing) {
        touch(&target.join(KEPT_FILE))?;
        return Ok(target);
    }
    if target.exists() {
        if kept_matches(&target, &listing) {
            return Ok(target);
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists and its {KEPT_FILE} lists other distributions", target.display()),
        ));
    }

    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let staging = dir.join(format!("{STAGING_PREFIX}{}-{nanos}", std::process::id()));
    let written = write_copy(typeshed, kept, &listing, &staging);
    if let Err(error) = written {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    match fs::rename(&staging, &target) {
        Ok(()) => Ok(target),
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            if kept_matches(&target, &listing) {
                Ok(target)
            } else {
                Err(error)
            }
        }
    }
}

/// Writes the copy's contents into `staging`, `KEPT` last.
fn write_copy(typeshed: &Path, kept: &BTreeSet<String>, listing: &str, staging: &Path) -> io::Result<()> {
    fs::create_dir_all(staging.join("stubs"))?;
    copy_dir(&typeshed.join("stdlib"), &staging.join("stdlib"))?;
    fs::copy(typeshed.join("commit.txt"), staging.join("commit.txt"))?;
    for dist in kept {
        copy_dir(&typeshed.join("stubs").join(dist), &staging.join("stubs").join(dist))?;
    }
    fs::write(staging.join(KEPT_FILE), listing)
}

/// Whether `copy` holds a `KEPT` file whose contents are exactly `listing`.
fn kept_matches(copy: &Path, listing: &str) -> bool {
    fs::read_to_string(copy.join(KEPT_FILE)).is_ok_and(|found| found == listing)
}

/// Sets `path`'s mtime to now.
fn touch(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.set_modified(SystemTime::now())
}

/// Copies the tree at `from` to `to` as real files (never links: pyright may
/// resolve a link back into the bundled tree).
fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let destination = to.join(entry.file_name());
        if fs::metadata(&source)?.is_dir() {
            copy_dir(&source, &destination)?;
        } else {
            fs::copy(&source, &destination)?;
        }
    }
    Ok(())
}

/// Deletes, under `dir`, copies other than `keep` whose `KEPT` (or, without
/// one, the directory itself) was last touched more than
/// [`UNUSED_COPY_AGE`] before `now`, and staging directories older than
/// [`STALE_STAGING_AGE`]. A copy is never deleted for naming another
/// typeshed commit: another daemon may be running that pyright. Failures are
/// logged and ignored.
fn sweep(dir: &Path, keep: &Path, now: SystemTime) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            g_mesh_plugin_sdk::log_line!("[python] typeshed cache: cannot list {}: {error}", dir.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep || !path.is_dir() {
            continue;
        }
        let staging = entry.file_name().to_string_lossy().starts_with(STAGING_PREFIX);
        let (stamp, max_age) =
            if staging { (path.clone(), STALE_STAGING_AGE) } else { (path.join(KEPT_FILE), UNUSED_COPY_AGE) };
        let modified = fs::metadata(&stamp).or_else(|_| fs::metadata(&path)).and_then(|meta| meta.modified());
        let Ok(modified) = modified else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age > max_age) {
            if let Err(error) = fs::remove_dir_all(&path) {
                g_mesh_plugin_sdk::log_line!(
                    "[python] typeshed cache: cannot delete {}: {error}",
                    path.display()
                );
            }
        }
    }
}

/// FNV-1a, 64 bits: a hash whose output is fixed by its definition, unlike
/// `DefaultHasher`'s, so a cache key stays the same across Rust versions.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    /// The first 12 characters of the fake typeshed's `commit.txt`.
    const FAKE_COMMIT: &str = "0123456789ab";

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// A typeshed with a small `stdlib/` and these `stubs/` distributions:
    /// - `protobuf` and `google-cloud-ndb`, both under the namespace `google/`;
    /// - `PyYAML` (`yaml/`, with `METADATA.toml` and `@tests/`);
    /// - `singlefile` (a lone `singlemod.pyi`);
    /// - `Alpha` -> `types-Beta_Two>=1.0` (dir `Beta.Two`) -> `types-gamma[extra]`,
    ///   and `Alpha` -> `requests` (a package, not a stub);
    /// - `requests`.
    pub(crate) fn fake_typeshed(at: &Path) -> PathBuf {
        for (path, contents) in [
            ("stdlib/VERSIONS", "os: 3.0-\njson: 3.0-\n"),
            ("stdlib/os/__init__.pyi", "def getcwd() -> str: ...\n"),
            ("stdlib/json.pyi", "def dumps(obj: object) -> str: ...\n"),
            ("commit.txt", "0123456789abcdef0123456789abcdef01234567\n"),
            ("stubs/protobuf/METADATA.toml", "version = \"5.*\"\n"),
            ("stubs/protobuf/google/protobuf/__init__.pyi", ""),
            ("stubs/protobuf/google/protobuf/message.pyi", "class Message: ...\n"),
            ("stubs/google-cloud-ndb/METADATA.toml", "version = \"2.*\"\n"),
            ("stubs/google-cloud-ndb/google/cloud/ndb/__init__.pyi", ""),
            ("stubs/PyYAML/METADATA.toml", "version = \"6.*\"\n"),
            ("stubs/PyYAML/yaml/__init__.pyi", "def safe_load(stream: str) -> object: ...\n"),
            ("stubs/PyYAML/yaml/loader.pyi", "class SafeLoader: ...\n"),
            ("stubs/PyYAML/@tests/stubtest_allowlist.txt", "yaml.x\n"),
            ("stubs/singlefile/METADATA.toml", "version = \"1.*\"\n"),
            ("stubs/singlefile/singlemod.pyi", "def f() -> None: ...\n"),
            (
                "stubs/Alpha/METADATA.toml",
                "version = \"1.*\"\ndependencies = [\"types-Beta_Two>=1.0\", \"requests\"]\n",
            ),
            ("stubs/Alpha/alpha/__init__.pyi", ""),
            ("stubs/Beta.Two/METADATA.toml", "version = \"1.*\"\ndependencies = [\"types-gamma[extra]\"]\n"),
            ("stubs/Beta.Two/beta_two/__init__.pyi", ""),
            ("stubs/gamma/METADATA.toml", "version = \"1.*\"\n"),
            ("stubs/gamma/gamma/__init__.pyi", ""),
            ("stubs/requests/METADATA.toml", "version = \"2.*\"\n"),
            ("stubs/requests/requests/__init__.pyi", ""),
        ] {
            write(&at.join(path), contents);
        }
        at.to_path_buf()
    }

    /// A pyright package at `<at>/node_modules/pyright` whose bundled
    /// typeshed is [`fake_typeshed`]. Returns its `langserver.index.js`.
    pub(crate) fn fake_pyright(at: &Path) -> PathBuf {
        let package = at.join("node_modules").join("pyright");
        fake_typeshed(&package.join("dist").join("typeshed-fallback"));
        let entry = package.join("langserver.index.js");
        write(&entry, "// fake\n");
        make_executable(&entry);
        entry
    }

    fn make_executable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    fn sorted(mut names: Vec<String>) -> Vec<String> {
        names.sort();
        names
    }

    /// Every file under `dir`, relative, with its bytes.
    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    out.insert(path.strip_prefix(base).unwrap().to_path_buf(), fs::read(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(dir, dir, &mut out);
        out
    }

    fn names_in(dir: &Path) -> Vec<String> {
        sorted(
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
        )
    }

    fn staging_dirs(dir: &Path) -> Vec<String> {
        names_in(dir).into_iter().filter(|name| name.starts_with(STAGING_PREFIX)).collect()
    }

    fn scratch() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("g-mesh-py-typeshed-").tempdir().unwrap()
    }

    #[test]
    fn imports_in_reads_every_absolute_import_at_any_depth() {
        let source = "\
import a.b as c
import d, e.f
from g.h import x
from i.j import (
    y,
    z,
)

def inner():
    import k.l

try:
    import m
except ImportError:
    pass

if TYPE_CHECKING:
    from n.o import P

class Q:
    import r
";
        assert_eq!(
            sorted(imports_in(source)),
            ["a.b", "d", "e.f", "g.h", "i.j", "k.l", "m", "n.o", "r"].map(String::from).to_vec()
        );
    }

    #[test]
    fn imports_in_skips_relative_and_future_imports() {
        let source = "\
from __future__ import annotations
from . import sibling
from .m import y
from ..pkg.mod import z
import real
";
        assert_eq!(imports_in(source), vec!["real".to_string()]);
    }

    #[test]
    fn imports_in_still_reads_a_file_with_a_syntax_error() {
        let source = "import before\n\ndef broken(:\n    pass\n\nfrom after.mod import thing\n";
        let found = sorted(imports_in(source));
        assert!(found.contains(&"before".to_string()), "{found:?}");
        assert!(found.contains(&"after.mod".to_string()), "{found:?}");
    }

    /// A project whose excluded and `.gitignore`d directories import
    /// modules the project's own files do not.
    fn walked_project() -> tempfile::TempDir {
        let guard = scratch();
        let root = guard.path();
        for (path, contents) in [
            (".gitignore", "ignored/\n"),
            ("app/main.py", "import yaml.loader\n"),
            ("app/types.pyi", "from google.protobuf import message\n"),
            ("ignored/gen.py", "import from_ignored\n"),
            (".venv/lib/python3.12/site-packages/foo.py", "import from_venv\n"),
            ("lib/site-packages/bar.py", "import from_site_packages\n"),
            ("node_modules/pkg/baz.py", "import from_node_modules\n"),
            ("pkg/__pycache__/qux.py", "import from_pycache\n"),
            ("docs/readme.txt", "import not_python\n"),
        ] {
            write(&root.join(path), contents);
        }
        guard
    }

    #[test]
    fn project_imports_reads_only_the_files_the_indexer_walks() {
        let guard = walked_project();
        let (imports, files) = project_imports(guard.path(), Instant::now() + Duration::from_secs(600))
            .expect("within the deadline");
        assert_eq!(imports, set(&["google.protobuf", "yaml.loader"]));
        assert_eq!(files, 2, "app/main.py and app/types.pyi");
    }

    #[test]
    fn project_imports_reads_a_non_utf8_file_lossily() {
        let guard = scratch();
        fs::write(guard.path().join("latin.py"), b"# caf\xe9\nimport lossy_mod\n").unwrap();
        let (imports, files) =
            project_imports(guard.path(), Instant::now() + Duration::from_secs(600)).unwrap();
        assert_eq!(imports, set(&["lossy_mod"]));
        assert_eq!(files, 1);
    }

    #[cfg(unix)]
    #[test]
    fn project_imports_skips_an_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;
        let guard = scratch();
        write(&guard.path().join("ok.py"), "import readable\n");
        let locked = guard.path().join("locked.py");
        write(&locked, "import unreadable\n");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&locked).is_ok() {
            // Running as root: the file cannot be made unreadable.
            return;
        }
        let (imports, files) =
            project_imports(guard.path(), Instant::now() + Duration::from_secs(600)).unwrap();
        assert_eq!(imports, set(&["readable"]));
        assert_eq!(files, 1);
    }

    /// A deadline that has passed is an `Err`, never a partial set: a
    /// partial set would trim away the stubs of the imports not yet read.
    #[test]
    fn project_imports_past_its_deadline_is_an_err_not_a_partial_set() {
        let guard = walked_project();
        assert_eq!(project_imports(guard.path(), Instant::now()), Err(0));
    }

    #[test]
    fn the_stub_index_keys_modules_and_expands_namespace_packages_one_level() {
        let guard = scratch();
        let typeshed = fake_typeshed(guard.path());
        let index = StubIndex::read(&typeshed).unwrap();
        let keys: BTreeSet<(String, String)> =
            index.keys.iter().map(|(key, dist)| (key.join("."), dist.clone())).collect();
        let expected: BTreeSet<(String, String)> = [
            ("google.protobuf", "protobuf"),
            ("google.cloud", "google-cloud-ndb"),
            ("yaml", "PyYAML"),
            ("singlemod", "singlefile"),
            ("alpha", "Alpha"),
            ("beta_two", "Beta.Two"),
            ("gamma", "gamma"),
            ("requests", "requests"),
        ]
        .into_iter()
        .map(|(key, dist)| (key.to_string(), dist.to_string()))
        .collect();
        assert_eq!(keys, expected);
        assert_eq!(index.deps["Alpha"], vec!["beta-two".to_string()], "requests is a package, not a stub");
        assert_eq!(index.deps["Beta.Two"], vec!["gamma".to_string()], "extras are stripped");
        assert!(index.deps["PyYAML"].is_empty());
    }

    fn kept_for(imports: &[&str]) -> BTreeSet<String> {
        let guard = scratch();
        let typeshed = fake_typeshed(guard.path());
        kept(&StubIndex::read(&typeshed).unwrap(), &set(imports))
    }

    #[test]
    fn a_namespace_import_keeps_only_the_distribution_it_reaches() {
        assert_eq!(kept_for(&["google.protobuf"]), set(&["protobuf"]));
        assert_eq!(kept_for(&["google.protobuf.message"]), set(&["protobuf"]));
        assert_eq!(kept_for(&["google"]), set(&["google-cloud-ndb", "protobuf"]));
    }

    #[test]
    fn a_submodule_import_keeps_its_distribution() {
        assert_eq!(kept_for(&["yaml.loader"]), set(&["PyYAML"]));
        assert_eq!(kept_for(&["singlemod"]), set(&["singlefile"]));
        assert_eq!(kept_for(&["yamlish", "os", "json"]), BTreeSet::new(), "a prefix must be whole segments");
    }

    #[test]
    fn stub_dependencies_are_kept_transitively_and_packages_are_not() {
        assert_eq!(kept_for(&["alpha"]), set(&["Alpha", "Beta.Two", "gamma"]));
        assert_eq!(kept_for(&["beta_two"]), set(&["Beta.Two", "gamma"]));
    }

    #[test]
    fn no_imports_keep_nothing() {
        assert_eq!(kept_for(&[]), BTreeSet::new());
    }

    #[test]
    fn stub_dependencies_strip_versions_and_extras_and_normalise() {
        let guard = scratch();
        let metadata = guard.path().join("METADATA.toml");
        fs::write(
            &metadata,
            "dependencies = [\"types-docutils>=0.1\", \"types-x[y]\", \"types-Foo_Bar\", \
             \"types-a.b ; python_version>'3'\", \"numpy\", \"types-\"]\n",
        )
        .unwrap();
        assert_eq!(
            stub_dependencies(&metadata),
            ["docutils", "x", "foo-bar", "a-b"].map(String::from).to_vec()
        );
        fs::write(&metadata, "not = [toml").unwrap();
        assert!(stub_dependencies(&metadata).is_empty());
        assert!(stub_dependencies(&guard.path().join("missing.toml")).is_empty());
    }

    #[test]
    fn normalise_is_pep_503() {
        assert_eq!(normalise("Foo_Bar"), "foo-bar");
        assert_eq!(normalise("Foo.Bar"), "foo-bar");
        assert_eq!(normalise("a-_.b"), "a-b");
        assert_eq!(normalise("PyYAML"), "pyyaml");
        assert_eq!(normalise("google-cloud-ndb"), "google-cloud-ndb");
    }

    #[test]
    fn fnv1a64_matches_the_published_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    fn copy_setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let guard = scratch();
        let typeshed = fake_typeshed(&guard.path().join("typeshed"));
        let dir = guard.path().join("cache");
        fs::create_dir_all(&dir).unwrap();
        (guard, typeshed, dir)
    }

    #[test]
    fn the_copy_holds_stdlib_commit_kept_and_only_the_kept_stubs() {
        let (_guard, typeshed, dir) = copy_setup();
        let kept = set(&["PyYAML", "gamma"]);
        let copy = trimmed_copy(&typeshed, &kept, &dir).unwrap();

        assert_eq!(copy, dir.join(format!("{FAKE_COMMIT}-{:016x}", fnv1a64(b"PyYAML\ngamma"))));
        assert_eq!(snapshot(&copy.join("stdlib")), snapshot(&typeshed.join("stdlib")));
        assert_eq!(
            fs::read(copy.join("commit.txt")).unwrap(),
            fs::read(typeshed.join("commit.txt")).unwrap()
        );
        assert_eq!(fs::read_to_string(copy.join(KEPT_FILE)).unwrap(), "PyYAML\ngamma");
        assert_eq!(names_in(&copy.join("stubs")), ["PyYAML", "gamma"].map(String::from).to_vec());
        assert_eq!(snapshot(&copy.join("stubs/PyYAML")), snapshot(&typeshed.join("stubs/PyYAML")));
        assert!(staging_dirs(&dir).is_empty());
    }

    #[test]
    fn an_empty_kept_set_gives_an_empty_stubs_dir() {
        let (_guard, typeshed, dir) = copy_setup();
        let copy = trimmed_copy(&typeshed, &BTreeSet::new(), &dir).unwrap();
        assert_eq!(copy, dir.join(format!("{FAKE_COMMIT}-{:016x}", fnv1a64(b""))));
        assert!(names_in(&copy.join("stubs")).is_empty());
        assert_eq!(fs::read_to_string(copy.join(KEPT_FILE)).unwrap(), "");
        assert!(copy.join("stdlib/VERSIONS").is_file());
    }

    #[test]
    fn a_second_call_reuses_the_copy_and_touches_kept() {
        let (_guard, typeshed, dir) = copy_setup();
        let kept = set(&["PyYAML"]);
        let copy = trimmed_copy(&typeshed, &kept, &dir).unwrap();

        let marker = copy.join("stdlib/json.pyi");
        fs::write(&marker, "changed in the copy\n").unwrap();
        let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::options().write(true).open(copy.join(KEPT_FILE)).unwrap().set_modified(long_ago).unwrap();

        assert_eq!(trimmed_copy(&typeshed, &kept, &dir).unwrap(), copy);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "changed in the copy\n", "not rewritten");
        let touched = fs::metadata(copy.join(KEPT_FILE)).unwrap().modified().unwrap();
        assert!(touched > long_ago + Duration::from_secs(86_400), "KEPT mtime advanced: {touched:?}");
        assert_eq!(names_in(&dir).len(), 1, "{:?}", names_in(&dir));
    }

    #[test]
    fn another_kept_set_gets_another_copy() {
        let (_guard, typeshed, dir) = copy_setup();
        let first = trimmed_copy(&typeshed, &set(&["PyYAML"]), &dir).unwrap();
        let second = trimmed_copy(&typeshed, &set(&["protobuf"]), &dir).unwrap();
        assert_ne!(first, second);
        assert_eq!(names_in(&first.join("stubs")), vec!["PyYAML".to_string()]);
        assert_eq!(names_in(&second.join("stubs")), vec!["protobuf".to_string()]);
    }

    /// An existing target whose `KEPT` does not list the kept set (a hash
    /// collision or a damaged copy) is an `Err` and is left exactly as it
    /// was: another daemon's pyright may be reading it.
    #[test]
    fn an_existing_target_that_does_not_match_is_never_touched() {
        for kept_file in [Some("someone-else"), None] {
            let (_guard, typeshed, dir) = copy_setup();
            let kept = set(&["PyYAML"]);
            let target = dir.join(format!("{FAKE_COMMIT}-{:016x}", fnv1a64(b"PyYAML")));
            write(&target.join("stubs/other/mod.pyi"), "in use\n");
            if let Some(listing) = kept_file {
                write(&target.join(KEPT_FILE), listing);
            }
            let before = snapshot(&target);

            let error = trimmed_copy(&typeshed, &kept, &dir).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
            assert_eq!(snapshot(&target), before, "the target is left byte for byte");
            assert!(staging_dirs(&dir).is_empty(), "{:?}", names_in(&dir));
        }
    }

    #[test]
    fn a_copy_error_removes_the_staging_dir() {
        let (_guard, typeshed, dir) = copy_setup();
        let error = trimmed_copy(&typeshed, &set(&["NoSuchDist"]), &dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(names_in(&dir).is_empty(), "no copy and no staging dir: {:?}", names_in(&dir));
    }

    /// Sets `path`'s mtime to `now - by`; `path` may be a file or a directory.
    /// Windows refuses a time change through a read-only handle and opens a
    /// directory only with backup semantics, so the handle asks for both there.
    fn age(path: &Path, by: Duration, now: SystemTime) {
        let mut options = fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options.open(path).unwrap().set_modified(now - by).unwrap();
    }

    #[test]
    fn sweep_removes_unused_copies_and_dead_staging_dirs_only() {
        let guard = scratch();
        let dir = guard.path();
        let now = SystemTime::now();
        let day = Duration::from_secs(86_400);
        let hour = Duration::from_secs(3_600);
        for name in ["old", "fresh", "keep", "no-kept", ".staging-1-1", ".staging-2-2"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        for name in ["old", "fresh", "keep"] {
            fs::write(dir.join(name).join(KEPT_FILE), "").unwrap();
        }
        age(&dir.join("old").join(KEPT_FILE), 31 * day, now);
        age(&dir.join("keep").join(KEPT_FILE), 400 * day, now);
        age(&dir.join("fresh").join(KEPT_FILE), 29 * day, now);
        age(&dir.join("no-kept"), 31 * day, now);
        age(&dir.join(".staging-1-1"), 2 * hour, now);
        age(&dir.join(".staging-2-2"), hour / 2, now);
        fs::write(dir.join("plain-file"), "x").unwrap();
        age(&dir.join("plain-file"), 400 * day, now);

        sweep(dir, &dir.join("keep"), now);

        assert_eq!(
            names_in(dir),
            [".staging-2-2", "fresh", "keep", "plain-file"].map(String::from).to_vec(),
            "old, no-kept and the dead staging dir are gone"
        );
        sweep(&dir.join("missing"), &dir.join("keep"), now);
    }

    #[test]
    fn the_bundled_typeshed_sits_in_the_entrys_pyright_package() {
        let guard = scratch();
        let entry = fake_pyright(guard.path());
        let typeshed = entry.parent().unwrap().join("dist/typeshed-fallback").canonicalize().unwrap();
        assert_eq!(bundled_typeshed(&entry), Some(typeshed.clone()));

        #[cfg(unix)]
        {
            let link = guard.path().join("bin/pyright-langserver");
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&entry, &link).unwrap();
            assert_eq!(bundled_typeshed(&link), Some(typeshed.clone()), "a symlink is followed");
        }

        let shim = guard.path().join("pyright-langserver.cmd");
        write(&shim, "@node ...\n");
        assert_eq!(bundled_typeshed(&shim), Some(typeshed), "a .cmd shim has node_modules/pyright beside it");

        let other = entry.parent().unwrap().join("index.js");
        write(&other, "// cli\n");
        assert_eq!(bundled_typeshed(&other), None, "some other file");
        assert_eq!(bundled_typeshed(&guard.path().join("missing/langserver.index.js")), None);
    }

    #[test]
    fn no_bundled_typeshed_without_versions_or_commit() {
        for missing in ["stdlib/VERSIONS", "commit.txt"] {
            let guard = scratch();
            let entry = fake_pyright(guard.path());
            fs::remove_file(entry.parent().unwrap().join("dist/typeshed-fallback").join(missing)).unwrap();
            assert_eq!(bundled_typeshed(&entry), None, "without {missing}");
        }
    }

    #[test]
    fn a_command_with_a_directory_is_not_looked_up() {
        let path = Path::new("/no/such/dir/pyright-langserver");
        assert_eq!(on_path(path), Some(path.to_path_buf()));
        assert_eq!(on_path(Path::new("./pyright-langserver")), Some(PathBuf::from("./pyright-langserver")));
    }

    /// Set in the child process of a probe test: names the probe's scratch
    /// directory.
    const PROBE_ENV: &str = "G_MESH_TYPESHED_TEST_PROBE";

    /// Runs the ignored probe test `name` of this binary in a child process
    /// with `PROBE_ENV = dir` and `PATH = path`, so it can read its own
    /// `PATH` without racing the other tests' threads. Asserts it passed.
    fn run_probe(name: &str, dir: &Path, path: &std::ffi::OsStr) {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env(PROBE_ENV, dir)
            .env("PATH", path)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "probe {name} failed:\n{stdout}\n{stderr}"
        );
    }

    /// The `PATH` the probes run with: `first/` holds a non-executable
    /// `pyright-langserver`, `second/` and `third/` executable ones;
    /// `second/`'s links to a [`fake_pyright`] package.
    #[cfg(unix)]
    #[test]
    fn a_bare_name_is_the_first_executable_one_on_path() {
        let guard = scratch();
        let dir = guard.path().canonicalize().unwrap();
        let entry = fake_pyright(&dir.join("pkg"));
        for name in ["first", "second", "third", "empty"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        write(&dir.join("first/pyright-langserver"), "#!/bin/sh\n");
        std::os::unix::fs::symlink(&entry, dir.join("second/pyright-langserver")).unwrap();
        write(&dir.join("third/pyright-langserver"), "#!/bin/sh\n");
        make_executable(&dir.join("third/pyright-langserver"));

        let path =
            std::env::join_paths(["empty", "first", "second", "third"].map(|name| dir.join(name))).unwrap();
        run_probe("typeshed::tests::probe_on_path", &dir, &path);
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "run in a child process by a_bare_name_is_the_first_executable_one_on_path"]
    fn probe_on_path() {
        let Some(dir) = std::env::var_os(PROBE_ENV).map(PathBuf::from) else {
            return;
        };
        let bare = Path::new("pyright-langserver");
        assert_eq!(on_path(bare), Some(dir.join("second/pyright-langserver")));
        let typeshed = dir.join("pkg/node_modules/pyright/dist/typeshed-fallback");
        assert_eq!(bundled_typeshed(bare), Some(typeshed));
        assert_eq!(on_path(Path::new("g-mesh-no-such-command")), None);
        assert_eq!(bundled_typeshed(Path::new("g-mesh-no-such-command")), None);
    }

    #[test]
    fn trim_falls_back_without_a_bundled_typeshed_or_a_cache() {
        let guard = scratch();
        let project = guard.path().join("project");
        write(&project.join("main.py"), "import yaml\n");

        let reason = trim(&guard.path().join("nowhere/langserver.index.js"), &project, Some(guard.path()))
            .unwrap_err();
        assert!(reason.contains("no bundled typeshed"), "{reason}");

        let entry = fake_pyright(&guard.path().join("pyright"));
        let reason = trim(&entry, &project, None).unwrap_err();
        assert!(reason.contains("no cache directory"), "{reason}");
    }

    #[cfg(unix)]
    #[test]
    fn trim_falls_back_when_the_cache_dir_cannot_be_created() {
        use std::os::unix::fs::PermissionsExt;
        let guard = scratch();
        let project = guard.path().join("project");
        write(&project.join("main.py"), "import yaml\n");
        let entry = fake_pyright(&guard.path().join("pyright"));
        let cache = guard.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o500)).unwrap();
        let writable = fs::create_dir(cache.join("probe")).is_ok();
        let result = trim(&entry, &project, Some(&cache));
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
        if writable {
            // Running as root: permissions do not stop the write.
            return;
        }
        let reason = result.unwrap_err();
        assert!(reason.contains("cannot create"), "{reason}");
    }

    #[test]
    fn trim_builds_the_copy_under_the_cache() {
        let guard = scratch();
        let project = guard.path().join("project");
        write(&project.join("main.py"), "import yaml\nfrom alpha import x\n");
        write(&project.join("util.py"), "import os\n");
        let entry = fake_pyright(&guard.path().join("pyright"));
        let cache = guard.path().join("cache");

        let trimmed = trim(&entry, &project, Some(&cache)).unwrap();
        assert_eq!(trimmed.kept, set(&["Alpha", "Beta.Two", "PyYAML", "gamma"]));
        assert_eq!(trimmed.files, 2);
        assert_eq!(trimmed.path.parent(), Some(cache.join(CACHE_SUBDIR).as_path()));
        assert_eq!(
            names_in(&trimmed.path.join("stubs")),
            ["Alpha", "Beta.Two", "PyYAML", "gamma"].map(String::from).to_vec()
        );
    }
}
