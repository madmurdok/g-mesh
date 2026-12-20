//! Every workflow builds and tests with the same pinned Rust: each
//! `RUST_VERSION:` value in `.github/workflows/*.yml` is identical (ci.yml and
//! release.yml each set at least one), and no `rustup toolchain install` or
//! `rustup default` line names a literal toolchain instead of `"$RUST_VERSION"`.
//! Plain text parsing; a comment line is ignored.

use std::fs;
use std::path::{Path, PathBuf};

fn workflows() -> Vec<(String, String)> {
    let dir: PathBuf = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).join(".github/workflows");
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).expect("read .github/workflows") {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "yml") {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            out.push((name, fs::read_to_string(&path).unwrap()));
        }
    }
    out
}

/// Code lines of a workflow (comments dropped), trimmed.
fn code_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.starts_with('#'))
}

#[test]
fn every_rust_version_in_workflows_is_identical() {
    let mut seen: Vec<(String, String)> = Vec::new();
    for (name, text) in workflows() {
        for line in code_lines(&text) {
            if let Some(v) = line.strip_prefix("RUST_VERSION:") {
                seen.push((name.clone(), v.trim().trim_matches('"').to_string()));
            }
        }
    }
    for file in ["ci.yml", "release.yml"] {
        assert!(seen.iter().any(|(n, _)| n == file), "{file} sets no RUST_VERSION: {seen:?}");
    }
    let first = &seen[0].1;
    assert!(!first.is_empty(), "empty RUST_VERSION in {}", seen[0].0);
    for (name, v) in &seen {
        assert_eq!(v, first, "{name} pins RUST_VERSION {v}, others pin {first}: {seen:?}");
    }
}

#[test]
fn rustup_install_and_default_use_rust_version_only() {
    let mut checked = 0;
    for (name, text) in workflows() {
        for line in code_lines(&text) {
            for cmd in ["rustup toolchain install", "rustup default"] {
                if let Some(rest) = line.strip_prefix(cmd) {
                    checked += 1;
                    let arg = rest.split_whitespace().next().unwrap_or("");
                    assert_eq!(
                        arg, "\"$RUST_VERSION\"",
                        "{name}: `{line}` names `{arg}` instead of \"$RUST_VERSION\""
                    );
                }
            }
        }
    }
    assert!(checked > 0, "found no rustup install/default line to check");
}
