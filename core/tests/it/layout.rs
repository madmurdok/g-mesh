//! The shape of `core/tests/` itself (GM-623).
//!
//! Core's integration tests are two binaries, `it` and `scripts`, each a
//! directory whose `main.rs` declares one module per file. Cargo makes two
//! silent mistakes possible in that layout, and this guard turns both loud:
//!
//! 1. A new top-level `core/tests/foo.rs` is auto-discovered as a binary of its
//!    own again: it works, but undoes the merge one file at a time (and every
//!    extra binary is one more ~25 MB link of the whole crate).
//! 2. A new `core/tests/it/foo.rs` without `mod foo;` in `it/main.rs` (or
//!    `it/common/foo.rs` without `mod foo;` in `it/common/mod.rs`) is never
//!    compiled at all, so its tests silently never run.
//!
//! 3. A test file that names a core internal (`g_mesh::daemon::...`) instead of
//!    going through `g_mesh::testkit`. Core's modules are `pub(crate)`; the
//!    tests reach them only through the `#[doc(hidden)]` `testkit` module.
//!
//! Plain file reading, no build and no process: it runs in milliseconds.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The placement rule, quoted in every failure so the fix is in the message.
const RULE: &str = "a core integration test whose subject is a file under `scripts/` goes to \
                    `core/tests/scripts/`; every other one goes to `core/tests/it/`; either way \
                    it needs a `mod <file>;` line in that directory's `main.rs`";

/// The only entries `core/tests/` may hold at its top level.
const TOP_LEVEL_DIRS: [&str; 4] = ["fixtures", "it", "log_line", "scripts"];

/// The two binaries: directories with a `main.rs` that cargo builds as tests.
const BINARIES: [&str; 2] = ["it", "scripts"];

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// The entries of `dir`, sorted, with whether each is a directory. Dotfiles
/// (`.DS_Store`, an editor's `.#foo.rs` lock) are skipped: cargo builds none
/// of them. `file_type` does not follow symlinks, so a symlinked directory is
/// never descended into (a loop cannot hang the guard) and counts as a file.
fn entries(dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut out: Vec<(PathBuf, bool)> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", dir.display()))
        .map(|entry| entry.expect("failed to read a directory entry"))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| {
            let is_dir = entry.file_type().expect("failed to read a file type").is_dir();
            (entry.path(), is_dir)
        })
        .collect();
    out.sort();
    out
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The module names a `main.rs`/`mod.rs` declares: `mod x;` / `pub mod x;`
/// lines, with any `#[cfg]`/`#[path]` attribute on the lines above. An inline
/// `mod x { }` is not a file and is not counted.
fn declared_modules(root_file: &Path) -> BTreeSet<String> {
    let source = fs::read_to_string(root_file)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", root_file.display()));
    source
        .lines()
        .filter_map(|line| {
            let code = line.split("//").next().unwrap_or("").trim();
            let code = code.strip_prefix("pub ").unwrap_or(code);
            let name = code.strip_prefix("mod ")?.strip_suffix(';')?.trim();
            let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            valid.then(|| name.to_string())
        })
        .collect()
}

/// Checks one module directory against its root file (`main.rs` for a
/// binary, `mod.rs` below it): every `*.rs` but the root file and every
/// subdirectory (which must hold a `mod.rs`) must be declared, and every
/// declaration must exist. Recurses into each subdirectory module, so an
/// undeclared `it/common/foo.rs` is caught like an undeclared `it/foo.rs`.
/// `rel` is `dir` relative to `core/tests`, for the messages.
fn check_module_dir(dir: &Path, rel: &str, root_file: &str, problems: &mut Vec<String>) {
    let declared = declared_modules(&dir.join(root_file));
    let mut on_disk = BTreeSet::new();
    for (path, is_dir) in entries(dir) {
        let name = file_name(&path);
        if is_dir {
            if path.join("mod.rs").is_file() {
                check_module_dir(&path, &format!("{rel}/{name}"), "mod.rs", problems);
                on_disk.insert(name);
            } else {
                problems.push(format!("{rel}/{name}/ has no mod.rs, so nothing under it is compiled"));
            }
        } else if let Some(stem) = name.strip_suffix(".rs") {
            if name != root_file {
                on_disk.insert(stem.to_string());
            }
        }
    }
    for missing in on_disk.difference(&declared) {
        problems.push(format!(
            "{rel}/{missing} has no `mod {missing};` in {rel}/{root_file}, so its tests never run"
        ));
    }
    for extra in declared.difference(&on_disk) {
        problems.push(format!("{rel}/{root_file} declares `mod {extra};` but no such file exists"));
    }
}

#[test]
fn core_tests_have_exactly_the_two_binaries() {
    let tests = tests_dir();
    let mut problems: Vec<String> = Vec::new();

    for (path, is_dir) in entries(&tests) {
        let name = file_name(&path);
        if is_dir && TOP_LEVEL_DIRS.contains(&name.as_str()) {
            // Cargo auto-discovers `tests/<dir>/main.rs`, one level down
            // only, as a binary: here, that would be a third one. A
            // `main.rs` deeper down (a fixture crate's `src/main.rs`) is
            // never built by cargo and is no concern of this guard.
            if !BINARIES.contains(&name.as_str()) && path.join("main.rs").is_file() {
                problems.push(format!("core/tests/{name}/main.rs would be a third test binary"));
            }
            continue;
        }
        if name.ends_with(".rs") {
            problems.push(format!("core/tests/{name} would be a test binary of its own"));
        } else {
            problems.push(format!("core/tests/{name} is not one of {TOP_LEVEL_DIRS:?}"));
        }
    }

    for binary in BINARIES {
        let dir = tests.join(binary);
        let main_rs = dir.join("main.rs");
        assert!(main_rs.is_file(), "{} is missing: {RULE}", main_rs.display());
        check_module_dir(&dir, binary, "main.rs", &mut problems);
    }

    assert!(problems.is_empty(), "core/tests/ layout: {problems:#?}\nThe rule: {RULE}.");
}

/// `core/tests/scripts` is unix-only as a whole (GM-683): every script there
/// is bash or python3 and `test-sections.sh` skips it on Windows. The guard
/// is one crate-level `#![cfg(unix)]` in `main.rs`, before the first `mod`;
/// without it a non-unix test added there would compile on Windows and be
/// skipped silently.
#[test]
fn scripts_binary_is_unix_only_at_crate_level() {
    let main_rs = tests_dir().join("scripts").join("main.rs");
    let text = fs::read_to_string(&main_rs).unwrap_or_else(|e| panic!("{}: {e}", main_rs.display()));
    let code: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//")).collect();
    let first_mod = code.iter().position(|l| l.starts_with("mod ")).unwrap_or(code.len());
    assert!(
        code[..first_mod].contains(&"#![cfg(unix)]"),
        "core/tests/scripts/main.rs lacks a crate-level `#![cfg(unix)]` before its first `mod` \
         line: every script under test is bash or python3, so the binary must compile to nothing \
         on Windows (GM-683)"
    );
}

/// Source with comments, string literals and char literals blanked to spaces
/// (newlines kept, so offsets and line numbers stay valid). Prose and format
/// strings that mention `g_mesh::...` are not code and must not trip the
/// internal-path check.
fn mask_non_code(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        let rest = &b[i..];
        if rest.starts_with(b"//") {
            let end = b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |n| i + n);
            blank(&mut out, i, end);
            i = end;
        } else if rest.starts_with(b"/*") {
            let (mut depth, mut j) = (1, i + 2);
            while j < b.len() && depth > 0 {
                if b[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if b[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            blank(&mut out, i, j);
            i = j;
        } else if b[i] == b'r' && (i == 0 || !is_ident(b[i - 1])) && raw_string_open(rest).is_some() {
            let hashes = raw_string_open(rest).unwrap_or(0);
            let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
            let body = i + 2 + hashes;
            let end =
                (body..b.len()).find(|&j| b[j..].starts_with(&close)).map_or(b.len(), |j| j + close.len());
            blank(&mut out, i, end);
            i = end;
        } else if b[i] == b'"' {
            let mut j = i + 1;
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(b.len());
            blank(&mut out, i, end);
            i = end;
        } else if b[i] == b'\'' {
            // A char literal is `'x'` or `'\...'`; anything else is a lifetime.
            let end = if rest.get(1) == Some(&b'\\') {
                (i + 2..b.len().min(i + 12)).find(|&j| b[j] == b'\'').map(|j| j + 1)
            } else if rest.get(2) == Some(&b'\'') {
                Some(i + 3)
            } else {
                None
            };
            match end {
                Some(end) => {
                    blank(&mut out, i, end);
                    i = end;
                }
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("blanking ASCII bytes keeps the text UTF-8 only if non-ASCII is untouched")
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// `r"`, `r#"`, `r##"`... at the start of `rest`: the number of `#`.
fn raw_string_open(rest: &[u8]) -> Option<usize> {
    let hashes = rest[1..].iter().take_while(|&&c| c == b'#').count();
    (rest.get(1 + hashes) == Some(&b'"')).then_some(hashes)
}

/// The first path segment after a `g_mesh::` (offset `pos` in masked source),
/// for a plain path and for every item of a `{..}` group, nested groups
/// included: `(segment, offset)` pairs.
fn first_segments(code: &[u8], mut pos: usize, out: &mut Vec<(String, usize)>) -> usize {
    let skip_ws = |mut p: usize| {
        while p < code.len() && code[p].is_ascii_whitespace() {
            p += 1;
        }
        p
    };
    pos = skip_ws(pos);
    if code.get(pos) == Some(&b'{') {
        pos += 1;
        loop {
            pos = skip_ws(pos);
            match code.get(pos) {
                None => return pos,
                Some(b'}') => return pos + 1,
                Some(b',') => pos += 1,
                Some(_) => {
                    pos = first_segments(code, pos, out);
                    // Skip the rest of this item up to its `,` or the group's `}`.
                    let mut depth = 0;
                    while let Some(&c) = code.get(pos) {
                        match c {
                            b'{' => depth += 1,
                            b'}' if depth == 0 => break,
                            b'}' => depth -= 1,
                            b',' if depth == 0 => break,
                            _ => {}
                        }
                        pos += 1;
                    }
                }
            }
        }
    }
    let start = pos;
    while pos < code.len() && (is_ident(code[pos]) || code[pos] == b'*') {
        pos += 1;
    }
    out.push((String::from_utf8_lossy(&code[start..pos]).into_owned(), start));
    pos
}

/// Every `g_mesh::<segment>` in `src` whose segment is not `testkit`, as
/// `(line, segment)`. Comments and literals are ignored.
fn internal_paths(src: &str) -> Vec<(usize, String)> {
    let masked = mask_non_code(src);
    let code = masked.as_bytes();
    let mut found = Vec::new();
    for (at, _) in masked.match_indices("g_mesh") {
        if at > 0 && is_ident(code[at - 1]) {
            continue;
        }
        let mut p = at + "g_mesh".len();
        while code.get(p).is_some_and(u8::is_ascii_whitespace) {
            p += 1;
        }
        if !code[p..].starts_with(b"::") {
            continue;
        }
        let mut segments = Vec::new();
        first_segments(code, p + 2, &mut segments);
        for (segment, offset) in segments {
            if segment != "testkit" {
                let line = masked[..offset].matches('\n').count() + 1;
                found.push((line, segment));
            }
        }
    }
    found
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for (path, is_dir) in entries(dir) {
        if is_dir {
            // A fixture is a crate of its own, not a user of `g_mesh`.
            if file_name(&path) != "fixtures" {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Core's modules are `pub(crate)`: a test reaches core internals only as
/// `g_mesh::testkit::...`. Any other `g_mesh::<name>` in `core/tests` (a plain
/// path, a `use g_mesh::{..}` group, `use g_mesh::daemon;`) fails here.
#[test]
fn core_tests_name_the_library_only_through_testkit() {
    let tests = tests_dir();
    let mut files = Vec::new();
    rust_files(&tests, &mut files);
    assert!(!files.is_empty(), "no .rs file found under {}", tests.display());
    let mut problems = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let rel = file.strip_prefix(&tests).unwrap_or(&file).display().to_string();
        for (line, segment) in internal_paths(&text) {
            problems.push(format!("core/tests/{rel}:{line}: `g_mesh::{segment}` is not `g_mesh::testkit`"));
        }
    }
    assert!(
        problems.is_empty(),
        "core/tests names core internals outside the testkit: {problems:#?}\nCore's modules are \
         `pub(crate)`; re-export what a test needs from `core/src/testkit.rs` and name it as \
         `g_mesh::testkit::...`."
    );
}

#[test]
fn internal_path_parser_reads_every_form() {
    let paths = |src: &str| internal_paths(src).into_iter().map(|(_, s)| s).collect::<Vec<_>>();
    assert_eq!(paths("use g_mesh::daemon::Foo;"), ["daemon"]);
    assert_eq!(paths("let x = g_mesh::cli::run();"), ["cli"]);
    assert_eq!(paths("use g_mesh::daemon;"), ["daemon"]);
    assert_eq!(paths("use g_mesh::{testkit::a, daemon::b};"), ["daemon"]);
    assert_eq!(
        paths("use g_mesh::{\n    testkit::{a, b},\n    shim,\n    watcher::{x, y},\n};"),
        ["shim", "watcher"]
    );
    assert_eq!(paths("use g_mesh::{testkit::{a, ingest::b}, {cli}};"), ["cli"]);
    assert_eq!(paths("use g_mesh::{self, testkit};"), ["self"]);
    assert_eq!(paths("g_mesh :: language_servers::x"), ["language_servers"]);
    assert_eq!(paths("g_mesh::log_line!(\"x\");"), ["log_line"]);
    // Allowed or not a path into the library.
    assert!(paths("use g_mesh::testkit::daemon::Foo;\nuse g_mesh::{testkit, testkit::x};").is_empty());
    assert!(paths("use g_mesh_plugin_sdk::log_line; my_g_mesh::daemon::x;").is_empty());
    // Comments and literals are not code.
    assert!(paths("// g_mesh::daemon\n/* g_mesh::cli /* g_mesh::shim */ */ let a = 1;").is_empty());
    assert!(paths("let s = \"g_mesh::{{..}} g_mesh::daemon\"; let r = r#\"g_mesh::cli\"#;").is_empty());
    assert!(
        paths("fn f<'a>(x: &'a str) { let c = '\"'; } use g_mesh::watcher;").contains(&"watcher".to_string())
    );
}

#[test]
fn internal_path_parser_reports_the_line() {
    let hits =
        internal_paths("use g_mesh::testkit::a;\n\nuse g_mesh::{\n    testkit::b,\n    daemon::c,\n};\n");
    assert_eq!(hits, [(5, "daemon".to_string())]);
}

/// The modules that hold core's internals are `pub(crate)` in `lib.rs`; a
/// `pub mod` there would let a test (or a dependent) skip the testkit.
#[test]
fn core_internal_modules_are_pub_crate() {
    let lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("lib.rs");
    let text = fs::read_to_string(&lib).unwrap_or_else(|e| panic!("{}: {e}", lib.display()));
    let code = mask_non_code(&text);
    for name in ["cli", "daemon", "ingest", "language_servers", "shim", "watcher"] {
        let decl = format!("mod {name};");
        let line = code
            .lines()
            .map(str::trim)
            .find(|l| l.ends_with(&decl))
            .unwrap_or_else(|| panic!("core/src/lib.rs declares no `{decl}`"));
        assert_eq!(line, format!("pub(crate) {decl}"), "core/src/lib.rs: `{name}` must be `pub(crate)`");
    }
}
