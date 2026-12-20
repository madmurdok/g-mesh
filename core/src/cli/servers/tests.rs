//! `g-mesh servers`: what `obtain` accepts, how an install lands or leaves
//! nothing, what `remove` deletes, and the status node line. No network:
//! every file comes from a temp directory through `--from`'s path, and no
//! test sets an environment variable (this process's `PATH` is whatever it
//! is; a test whose answer depends on it runs the binary instead, in
//! `core/tests/it/cli_servers.rs`).

use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256, Sha512};

use super::*;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn integrity_of(bytes: &[u8]) -> String {
    format!("sha512-{}", base64::engine::general_purpose::STANDARD.encode(Sha512::digest(bytes)))
}

fn text(out: Vec<u8>) -> String {
    String::from_utf8(out).unwrap()
}

/// A `.tgz` of `entries` under a `package/` top directory.
fn npm_tarball(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (path, contents) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        builder.append_data(&mut header, format!("package/{path}"), *contents).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// A `.tgz` with one regular entry whose raw name is `name`, which the tar
/// crate's own path setter would refuse (`..`, absolute).
fn tarball_with_raw_name(name: &str, contents: &[u8]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(contents.len() as u64);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    header.set_cksum();
    builder.append(&header, contents).unwrap();
    builder.into_inner().unwrap().finish().unwrap()
}

/// An npm package that points at `tarball`, served from `from` as
/// `<name>.tgz`, with `integrity` as its pin.
fn package(path: &'static str, name: &str, integrity: &str) -> NpmPackage {
    NpmPackage {
        path,
        url: Box::leak(format!("https://registry.example.invalid/{name}.tgz").into_boxed_str()),
        integrity: Box::leak(integrity.to_string().into_boxed_str()),
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// obtain: the digest gate

/// *Control:* make `obtain` accept any digest (drop the `actual != hex`
/// comparison) -> this test and the two below fail.
#[test]
fn a_wrong_sha256_is_rejected_and_leaves_no_file() {
    let from = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::write(from.path().join("node.tar.gz"), b"tampered").unwrap();
    let pinned = sha256_hex(b"the real file");

    let err = obtain(
        "https://example.invalid/node.tar.gz",
        "node.tar.gz",
        Expected::Sha256(&pinned),
        dir.path(),
        Some(from.path()),
    )
    .expect_err("a file with another digest must not be accepted");

    let message = format!("{err:#}");
    assert!(message.contains("digest mismatch"), "{message}");
    assert!(message.contains("nothing was installed"), "{message}");
    assert!(message.contains(&format!("sha256 {pinned}")), "the pinned digest is shown: {message}");
    assert!(
        message.contains(&format!("sha256 {}", sha256_hex(b"tampered"))),
        "and the actual one: {message}"
    );
    assert!(names(dir.path()).is_empty(), "the rejected copy is deleted: {:?}", names(dir.path()));
}

#[test]
fn a_wrong_npm_integrity_is_rejected_and_both_digests_print_in_the_pins_form() {
    let from = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::write(from.path().join("pyright-1.0.0.tgz"), b"tampered").unwrap();
    let pinned = integrity_of(b"the real tarball");

    let err = obtain(
        "https://registry.example.invalid/pyright/-/pyright-1.0.0.tgz",
        "pyright-1.0.0.tgz",
        Expected::Integrity(&pinned),
        dir.path(),
        Some(from.path()),
    )
    .expect_err("a tarball with another integrity must not be accepted");

    let message = format!("{err:#}");
    assert!(message.contains("digest mismatch"), "{message}");
    assert!(message.contains(&pinned), "{message}");
    assert!(message.contains(&integrity_of(b"tampered")), "the actual one, in the same form: {message}");
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
}

#[test]
fn a_matching_digest_is_accepted_and_the_file_is_copied_in() {
    let from = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    fs::write(from.path().join("a.tgz"), b"the real file").unwrap();

    let sha = sha256_hex(b"the real file");
    let path =
        obtain("https://x.invalid/a.tgz", "a.tgz", Expected::Sha256(&sha), dir.path(), Some(from.path()))
            .unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"the real file");

    let integrity = integrity_of(b"the real file");
    let again = obtain(
        "https://x.invalid/a.tgz",
        "a.tgz",
        Expected::Integrity(&integrity),
        dir.path(),
        Some(from.path()),
    )
    .unwrap();
    assert_eq!(fs::read(again).unwrap(), b"the real file");
}

#[test]
fn from_looks_for_the_name_then_its_last_segment_and_says_what_is_missing() {
    let from = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let sha = sha256_hex(b"flat");
    fs::write(from.path().join("node.exe"), b"flat").unwrap();
    // `win-x64/node.exe` is also looked up as `node.exe` in the directory.
    obtain(
        "https://x.invalid/win-x64/node.exe",
        "win-x64/node.exe",
        Expected::Sha256(&sha),
        dir.path(),
        Some(from.path()),
    )
    .expect("the last segment is found");

    let empty = tempfile::tempdir().unwrap();
    let err =
        obtain("https://x.invalid/b.gz", "b.gz", Expected::Sha256(&sha), dir.path(), Some(empty.path()))
            .expect_err("nothing there");
    let message = format!("{err:#}");
    assert!(message.contains("has no b.gz"), "{message}");
    assert!(message.contains("https://x.invalid/b.gz"), "names where to get it: {message}");
    assert!(message.contains(&format!("sha256 {sha}")), "and what it must hash to: {message}");
}

#[test]
fn the_pinned_digest_forms_convert_both_ways() {
    let integrity = integrity_of(b"abc");
    let hex: String = Sha512::digest(b"abc").iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(Expected::Integrity(&integrity).hex().unwrap(), hex);
    assert_eq!(Expected::Integrity(&integrity).render(&hex), integrity);
    assert_eq!(Expected::Sha256("ABCDEF").hex().unwrap(), "abcdef", "hex pins compare lowercase");
    assert!(Expected::Integrity("sha256-xyz").hex().is_err(), "only sha512 integrities are pins");
    assert!(Expected::Integrity("sha512-%%%").hex().is_err(), "and they must be base64");
}

// ---------------------------------------------------------------------------
// install_npm: atomic placement

#[test]
fn an_npm_server_appears_whole_with_its_top_directory_stripped() {
    let from = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let tgz = npm_tarball(&[("index.js", b"console.log(1)"), ("dist/deep/x.js", b"x")]);
    fs::write(from.path().join("srv-1.2.3.tgz"), &tgz).unwrap();
    let packages = [package("node_modules/srv", "srv-1.2.3", &integrity_of(&tgz))];

    let mut out = Vec::new();
    install_npm(root.path(), "srv", "1.2.3", &packages, Some(from.path()), &mut out).unwrap();

    let version = root.path().join("srv/1.2.3");
    assert_eq!(fs::read(version.join("node_modules/srv/index.js")).unwrap(), b"console.log(1)");
    assert_eq!(fs::read(version.join("node_modules/srv/dist/deep/x.js")).unwrap(), b"x");
    assert_eq!(names(&root.path().join("srv")), vec!["1.2.3"], "no staging directory is left");
    assert!(text(out).contains("srv: installed"));
}

/// *Control:* skip the digest check in `obtain` -> the install lands.
#[test]
fn a_digest_mismatch_installs_nothing_usable() {
    let from = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let good = npm_tarball(&[("a.js", b"a")]);
    let bad = npm_tarball(&[("b.js", b"tampered")]);
    fs::write(from.path().join("one-1.0.0.tgz"), &good).unwrap();
    fs::write(from.path().join("two-1.0.0.tgz"), &bad).unwrap();
    // The first package is fine and unpacked; the second does not match.
    let packages = [
        package("node_modules/one", "one-1.0.0", &integrity_of(&good)),
        package("node_modules/two", "two-1.0.0", &integrity_of(b"what was pinned")),
    ];

    let mut out = Vec::new();
    let err = install_npm(root.path(), "srv", "1.0.0", &packages, Some(from.path()), &mut out)
        .expect_err("the second package does not match its pin");

    assert!(format!("{err:#}").contains("digest mismatch"), "{err:#}");
    assert!(
        names(&root.path().join("srv")).is_empty(),
        "no version directory and no staging directory survive: {:?}",
        names(&root.path().join("srv"))
    );
    assert!(!text(out).contains("srv: installed"));
}

#[test]
fn an_installed_pin_is_left_alone_and_older_versions_are_pruned() {
    let from = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let server = root.path().join("srv");
    fs::create_dir_all(server.join("1.0.0/old")).unwrap();
    fs::create_dir_all(server.join("2.0.0")).unwrap();
    fs::create_dir_all(server.join(".staging-other")).unwrap();
    fs::write(server.join("2.0.0/marker"), "kept").unwrap();

    let mut out = Vec::new();
    // An empty `--from`: if anything were fetched, this would fail.
    install_npm(root.path(), "srv", "2.0.0", &[], Some(from.path()), &mut out).unwrap();

    assert!(text(out).contains("srv: 2.0.0 already installed"));
    assert_eq!(fs::read_to_string(server.join("2.0.0/marker")).unwrap(), "kept");
    assert!(!server.join("1.0.0").exists(), "the older version is pruned");
    assert!(server.join(".staging-other").exists(), "a dot directory is never a version");
}

#[test]
fn installing_a_new_pin_removes_the_previous_version() {
    let from = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let tgz = npm_tarball(&[("a.js", b"a")]);
    fs::write(from.path().join("srv-2.0.0.tgz"), &tgz).unwrap();
    fs::create_dir_all(root.path().join("srv/1.9.0")).unwrap();
    let packages = [package("node_modules/srv", "srv-2.0.0", &integrity_of(&tgz))];

    let mut out = Vec::new();
    install_npm(root.path(), "srv", "2.0.0", &packages, Some(from.path()), &mut out).unwrap();

    assert_eq!(names(&root.path().join("srv")), vec!["2.0.0"]);
    assert!(text(out).contains("removed the previous version"));
}

#[cfg(unix)]
#[test]
fn a_previous_version_that_cannot_be_removed_is_a_warning_not_a_failed_install() {
    use std::os::unix::fs::PermissionsExt;
    let server = tempfile::tempdir().unwrap();
    let old = server.path().join("1.0.0");
    fs::create_dir_all(old.join("locked")).unwrap();
    fs::write(old.join("locked/file"), "x").unwrap();
    fs::set_permissions(old.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
    let keep = server.path().join("2.0.0");
    fs::create_dir_all(&keep).unwrap();
    // A superuser removes it anyway; then there is nothing to observe.
    if unsafe { libc::geteuid() } == 0 {
        fs::set_permissions(old.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }

    let mut out = Vec::new();
    let result = prune_other_versions(&keep, &mut out);

    fs::set_permissions(old.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
    result.expect("a prune failure must not fail the install");
    assert!(text(out).contains("warning: could not remove the previous version"), "the failure is said");
    assert!(keep.exists());
}

// ---------------------------------------------------------------------------
// unpack_npm: nothing leaves the archive

/// *Control:* drop the `_ => bail!` arm of `strip_top_level` (or let `..`
/// through) -> `evil.txt` lands beside the destination and this fails.
#[test]
fn an_archive_entry_with_dotdot_is_refused_and_writes_nothing_outside() {
    let work = tempfile::tempdir().unwrap();
    let tgz = tarball_with_raw_name("package/../../evil.txt", b"pwned");
    let archive = work.path().join("evil.tgz");
    fs::write(&archive, tgz).unwrap();
    let dest = work.path().join("a/b/dest");

    let err = unpack_npm(&archive, &dest).expect_err("a path that leaves the archive is refused");

    assert!(format!("{err:#}").contains("outside the archive"), "{err:#}");
    assert!(!work.path().join("a/evil.txt").exists());
    assert!(!work.path().join("a/b/evil.txt").exists());
    assert!(!dest.join("evil.txt").exists());
}

#[test]
fn an_absolute_archive_entry_is_refused() {
    let work = tempfile::tempdir().unwrap();
    let target = work.path().join("abs-target.txt");
    let tgz = tarball_with_raw_name(&target.to_string_lossy(), b"pwned");
    let archive = work.path().join("abs.tgz");
    fs::write(&archive, tgz).unwrap();

    let err = unpack_npm(&archive, &work.path().join("dest")).expect_err("absolute paths are refused");

    assert!(format!("{err:#}").contains("outside the archive"), "{err:#}");
    assert!(!target.exists());
}

#[cfg(unix)]
#[test]
fn only_files_and_directories_are_unpacked() {
    let work = tempfile::tempdir().unwrap();
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_size(0);
    builder.append_link(&mut link, "package/link", "/etc/passwd").unwrap();
    let mut file = tar::Header::new_gnu();
    file.set_size(1);
    file.set_mode(0o644);
    builder.append_data(&mut file, "package/real.txt", &b"r"[..]).unwrap();
    let archive = work.path().join("links.tgz");
    fs::write(&archive, builder.into_inner().unwrap().finish().unwrap()).unwrap();
    let dest = work.path().join("dest");

    unpack_npm(&archive, &dest).unwrap();

    assert_eq!(names(&dest), vec!["real.txt"], "the symlink entry is not written");
}

#[test]
fn strip_top_level_drops_the_first_component_only() {
    let archive = Path::new("a.tgz");
    assert_eq!(strip_top_level(Path::new("package/lib/x.js"), archive).unwrap(), Some("lib/x.js".into()));
    assert_eq!(strip_top_level(Path::new("package"), archive).unwrap(), None, "the top directory itself");
    assert_eq!(strip_top_level(Path::new("./package/x"), archive).unwrap(), Some("x".into()));
    assert!(strip_top_level(Path::new("package/../x"), archive).is_err());
    assert!(strip_top_level(Path::new("/abs/x"), archive).is_err());
}

// ---------------------------------------------------------------------------
// Staging

fn age(path: &Path, by: Duration) {
    let when = SystemTime::now() - by;
    open_for_times(path).set_modified(when).unwrap();
}

/// Opens a file or a directory so its times can be set: Windows opens a
/// directory only with `FILE_FLAG_BACKUP_SEMANTICS`, and setting a time needs
/// write access there.
fn open_for_times(path: &std::path::Path) -> std::fs::File {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).unwrap()
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(path).unwrap()
    }
}

/// *Control:* drop the `sweep_stale_staging` call from `Staging::create` ->
/// the stale directory survives and this fails.
#[test]
fn creating_a_staging_directory_sweeps_stale_ones_of_dead_installs() {
    let server = tempfile::tempdir().unwrap();
    let stale = server.path().join(".staging-4000000");
    let fresh = server.path().join(".staging-4000001");
    let version = server.path().join("1.0.0");
    for dir in [&stale, &fresh, &version] {
        fs::create_dir_all(dir.join("inner")).unwrap();
    }
    age(&stale, Duration::from_secs(25 * 60 * 60));
    age(&version, Duration::from_secs(48 * 60 * 60));

    let staging = Staging::create(server.path()).unwrap();

    assert!(!stale.exists(), "a staging directory over a day old belongs to no live install");
    assert!(fresh.exists(), "a recent one may be a concurrent install's");
    assert!(version.exists(), "only .staging-* directories are swept, however old");
    assert!(staging.0.exists());
    drop(staging);
    assert!(!server.path().join(format!(".staging-{}", std::process::id())).exists(), "removed on drop");
}

// ---------------------------------------------------------------------------
// remove

fn managed_root_with_everything() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for server in OWNED_DIRS {
        fs::create_dir_all(root.path().join(server).join("1.0.0")).unwrap();
    }
    fs::create_dir_all(root.path().join("pyright/.staging-1")).unwrap();
    root
}

/// *Control:* make `remove_from` delete the whole root (`remove_dir_all`) ->
/// `mine.txt` and `other/` vanish and this fails.
#[test]
fn removing_everything_deletes_only_what_g_mesh_wrote() {
    let root = managed_root_with_everything();
    fs::write(root.path().join("mine.txt"), "not g-mesh's").unwrap();
    fs::create_dir_all(root.path().join("other")).unwrap();

    let mut out = Vec::new();
    remove_from(root.path(), &[], &mut out).unwrap();

    assert_eq!(names(root.path()), vec!["mine.txt", "other"], "foreign files survive");
    let out = text(out);
    assert!(out.contains("kept"), "the root is kept and the reason said: {out}");
    assert!(out.contains("pyright: removed") && out.contains("rust-analyzer: removed"), "{out}");
}

#[test]
fn removing_everything_also_removes_a_root_it_empties() {
    let root = managed_root_with_everything();
    let path = root.path().to_path_buf();

    let mut out = Vec::new();
    remove_from(&path, &[], &mut out).unwrap();

    assert!(!path.exists());
    assert!(text(out).contains("removed"));
    drop(root);
}

#[test]
fn removing_from_a_missing_root_says_so() {
    let parent = tempfile::tempdir().unwrap();
    let mut out = Vec::new();
    remove_from(&parent.path().join("absent"), &[], &mut out).unwrap();
    assert!(text(out).contains("nothing to remove"));
}

#[test]
fn removing_one_language_leaves_the_others_and_node_goes_with_the_last_npm_server() {
    let root = managed_root_with_everything();

    let mut out = Vec::new();
    remove_from(root.path(), &[Language::Python], &mut out).unwrap();
    assert!(!root.path().join("pyright").exists());
    assert!(root.path().join("vtsls").exists());
    assert!(root.path().join("node").exists(), "vtsls still needs the managed Node");
    assert!(root.path().join("rust-analyzer").exists());

    let mut out2 = Vec::new();
    remove_from(root.path(), &[Language::Typescript, Language::Go], &mut out2).unwrap();
    assert!(!root.path().join("vtsls").exists());
    assert!(!root.path().join("node").exists(), "neither npm server is left");
    assert!(root.path().join("rust-analyzer").exists(), "rust is untouched by removing the npm ones");
    assert!(text(out2).contains("go: nothing managed"));
    drop(out);
}

// ---------------------------------------------------------------------------
// selection, install_into, status

#[test]
fn selection_defaults_to_every_language_and_collapses_duplicates() {
    assert_eq!(selected(&[]), Language::ALL.to_vec());
    assert_eq!(
        selected(&[Language::Rust, Language::Python, Language::Rust]),
        vec![Language::Python, Language::Rust]
    );
}

/// A managed Node at the pinned version, so `ensure_node` has nothing to
/// fetch and the npm step is the one that runs.
fn with_pinned_node(root: &Path) {
    let node = root.join("node").join(pins::NODE_VERSION).join("bin");
    fs::create_dir_all(&node).unwrap();
    fs::write(node.join(exe("node")), "").unwrap();
}

#[test]
fn an_install_goes_on_past_a_failed_language_and_names_it_at_the_end() {
    let root = tempfile::tempdir().unwrap();
    let empty_from = tempfile::tempdir().unwrap();
    with_pinned_node(root.path());

    let mut out = Vec::new();
    let err = install_into(root.path(), &[Language::Python, Language::Go], Some(empty_from.path()), &mut out)
        .expect_err("pyright is not in --from");

    let out = text(out);
    assert!(out.contains("python: FAILED:"), "{out}");
    assert!(out.contains("go:"), "go was still reported: {out}");
    let message = format!("{err:#}");
    assert!(message.contains("python") && !message.contains("go"), "{message}");
}

#[test]
fn a_failed_install_still_ends_with_the_language_lines_and_the_daemon_note() {
    let root = tempfile::tempdir().unwrap();
    let empty_from = tempfile::tempdir().unwrap();
    with_pinned_node(root.path());

    let mut out = Vec::new();
    let result = install_and_report(root.path(), &[Language::Python], Some(empty_from.path()), &mut out);

    assert!(result.is_err());
    let out = text(out);
    assert!(
        out.contains("A running g-mesh daemon starts a newly installed server at the next edit"),
        "{out}"
    );
    let last = out.lines().last().unwrap();
    assert!(last.starts_with("python: plugin"), "the last line says what python's tier runs: {last}");
    assert!(last.contains("semantic tier"), "{last}");
}

#[test]
fn a_go_only_install_has_no_daemon_note() {
    let root = tempfile::tempdir().unwrap();
    let mut out = Vec::new();
    install_and_report(root.path(), &[Language::Go], None, &mut out).unwrap();
    assert!(!text(out).contains("A running g-mesh daemon"));
}

/// The managed Node is listed first whatever Node is on this machine's
/// `PATH`: the line is decided before `PATH` is consulted.
///
/// *Control:* put the `path_node()` arm before `managed_node(root)` in
/// `status_of` -> on a machine with a Node on `PATH` this fails.
#[test]
fn the_status_node_line_puts_the_managed_node_first() {
    let root = tempfile::tempdir().unwrap();
    with_pinned_node(root.path());

    let mut out = Vec::new();
    status_of(root.path(), &[Language::Python], &mut out).unwrap();

    let out = text(out);
    let node_line = out.lines().find(|line| line.trim_start().starts_with("node:")).expect("a node line");
    assert!(node_line.contains(&format!("managed {}", pins::NODE_VERSION)), "{node_line}");
    assert!(!node_line.contains("from PATH"), "{node_line}");
}

#[test]
fn the_status_node_line_is_only_for_the_npm_languages() {
    let root = tempfile::tempdir().unwrap();
    let mut out = Vec::new();
    status_of(root.path(), &[Language::Rust, Language::Go], &mut out).unwrap();
    assert!(!text(out).contains("node:"));
}

/// With the managed Node installed, `ensure_node` has nothing to do: it
/// neither fetches nor looks at `PATH`.
#[test]
fn an_installed_managed_node_is_not_fetched_again() {
    let root = tempfile::tempdir().unwrap();
    with_pinned_node(root.path());
    let mut out = Vec::new();

    ensure_node(root.path(), None, &mut out).expect("nothing to fetch, so no network is needed");

    assert!(text(out).contains(&format!("node: {} already installed", pins::NODE_VERSION)));
}

#[test]
fn the_pinned_files_name_every_platform_the_fetch_code_asks_for() {
    for file in pins::NODE_FILES.iter().chain(pins::RUST_ANALYZER_FILES) {
        assert_eq!(file.sha256.len(), 64, "{}: a sha256 hex pin", file.name);
        assert!(file.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "{}", file.name);
    }
    for platform in ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "win-arm64", "win-x64"] {
        assert!(pins::NODE_FILES.iter().any(|file| file.target == platform), "no Node pin for {platform}");
    }
    if let Some(platform) = node_platform() {
        assert!(pins::NODE_FILES.iter().any(|file| file.target == platform), "{platform}");
    }
    if let Some(target) = rust_analyzer_target() {
        assert!(pins::RUST_ANALYZER_FILES.iter().any(|file| file.target == target), "{target}");
    }
    for package in pins::PYRIGHT_PACKAGES.iter().chain(pins::VTSLS_PACKAGES) {
        assert!(Expected::Integrity(package.integrity).hex().is_ok(), "{}", package.path);
    }
}
