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
