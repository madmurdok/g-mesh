//! `scripts/prune-stale-objects.sh` deletes the `*.rcgu.o` in
//! `<target>/debug/deps` that no current executable's debug map (N_OSO)
//! references (GM-538), and `scripts/test-sections.sh run` calls it before
//! cargo.
//!
//! Most tests run the script on a fake target dir whose "binaries" are tiny
//! Mach-O files written here, so the debug map is exactly what the test says.
//! A `uname` stub on `PATH` makes the script take its macOS path on any Unix
//! (the parsing is plain python3), or its off-macOS path. One test builds a
//! real scratch crate twice and checks the prune against `nm`'s reading of the
//! binary and against a backtrace; it needs the macOS toolchain, so it is
//! macOS-only. Every test points `CARGO_TARGET_DIR` at a temp dir: the script
//! must never see this checkout's own `target`.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).to_path_buf()
}

fn describe(output: &Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A `PATH` whose `uname` prints `system`, ahead of the real one.
fn uname_path(dir: &Path, system: &str) -> String {
    let bin = dir.join("uname-bin");
    fs::create_dir_all(&bin).unwrap();
    write_exec(&bin.join("uname"), &format!("#!/bin/sh\necho {system}\n"));
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())
}

fn prune(path_env: &str, target: &Path, args: &[&str]) -> Output {
    Command::new("bash")
        .arg(repo_root().join("scripts/prune-stale-objects.sh"))
        .args(args)
        .env("PATH", path_env)
        .env("CARGO_TARGET_DIR", target)
        .env_remove("CARGO_BUILD_BUILD_DIR")
        .output()
        .expect("failed to run bash")
}

const N_OSO: u8 = 0x66;
const N_SECT_EXT: u8 = 0x0f;

/// A thin 64-bit little-endian Mach-O file holding only a symbol table: one
/// (n_type, string) symbol per entry. An LC_UUID precedes LC_SYMTAB so the
/// reader has to walk the load commands.
fn macho(symbols: &[(u8, &str)]) -> Vec<u8> {
    let mut strtab = vec![0u8];
    let mut nlist = Vec::new();
    for (n_type, name) in symbols {
        nlist.extend((strtab.len() as u32).to_le_bytes());
        nlist.push(*n_type);
        nlist.push(0); // n_sect
        nlist.extend(0u16.to_le_bytes()); // n_desc
        nlist.extend(0u64.to_le_bytes()); // n_value
        strtab.extend(name.as_bytes());
        strtab.push(0);
    }
    let symoff = 32 + 24 + 24;
    let stroff = symoff + nlist.len();
    let mut out = Vec::new();
    out.extend([0xcf, 0xfa, 0xed, 0xfe]); // MH_MAGIC_64
    out.extend(0x0100_0007u32.to_le_bytes()); // CPU_TYPE_X86_64
    out.extend(3u32.to_le_bytes()); // cpusubtype
    out.extend(2u32.to_le_bytes()); // MH_EXECUTE
    out.extend(2u32.to_le_bytes()); // ncmds
    out.extend(48u32.to_le_bytes()); // sizeofcmds
    out.extend(0u32.to_le_bytes()); // flags
    out.extend(0u32.to_le_bytes()); // reserved
    out.extend(0x1bu32.to_le_bytes()); // LC_UUID
    out.extend(24u32.to_le_bytes());
    out.extend([0x5a; 16]);
    out.extend(2u32.to_le_bytes()); // LC_SYMTAB
    out.extend(24u32.to_le_bytes());
    out.extend((symoff as u32).to_le_bytes());
    out.extend((symbols.len() as u32).to_le_bytes());
    out.extend((stroff as u32).to_le_bytes());
    out.extend((strtab.len() as u32).to_le_bytes());
    assert_eq!(out.len(), symoff);
    out.extend(nlist);
    out.extend(strtab);
    out
}

fn names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
}

fn touch(path: &Path) {
    fs::write(path, b"not an object, only a name").unwrap();
}

/// A fake `<target>/debug` laid out as cargo leaves it. Objects named in a
/// current binary's debug map: `kept-a` (by an absolute path into another
/// target dir, as after copying the target), `kept-b` (by the example only),
/// `kept-c` (by the hardlinked binary). Everything else that ends in
/// `.rcgu.o` in deps is stale, including objects named only by a
/// non-debug-map symbol, an rlib member, or a path whose parent is not
/// `deps`. Returns the target dir.
fn fake_target(root: &Path) -> PathBuf {
    let target = root.join("target");
    let debug = target.join("debug");
    let deps = debug.join("deps");
    let examples = debug.join("examples");
    fs::create_dir_all(&deps).unwrap();
    fs::create_dir_all(&examples).unwrap();

    for name in [
        "kept-a.cgu0.rcgu.o",
        "kept-b.cgu0.rcgu.o",
        "kept-c.cgu0.rcgu.o",
        "stale-old.cgu0.rcgu.o",
        "stale-symbol.cgu0.rcgu.o",
        "stale-member.cgu0.rcgu.o",
        "stale-notdeps.cgu0.rcgu.o",
        // Not `.rcgu.o`: never touched.
        "app-1111.d",
        "libdep-2222.rlib",
        "libdep-2222.rmeta",
        "plain.o",
    ] {
        touch(&deps.join(name));
    }
    // A `.rcgu.o` outside deps is not the script's business.
    touch(&debug.join("outside.cgu0.rcgu.o"));

    let app = macho(&[
        (N_OSO, "/elsewhere/target/debug/deps/kept-a.cgu0.rcgu.o"),
        (N_SECT_EXT, "/x/target/debug/deps/stale-symbol.cgu0.rcgu.o"),
        (N_OSO, "/x/lib/libstd-9.rlib(stale-member.cgu0.rcgu.o)"),
        (N_OSO, "/x/target/debug/build/stale-notdeps.cgu0.rcgu.o"),
    ]);
    fs::write(deps.join("app-1111"), app).unwrap();
    // cargo hardlinks debug/<bin> to deps/<bin>-<hash>: one file, scanned once.
    fs::hard_link(deps.join("app-1111"), debug.join("app")).unwrap();
    fs::write(deps.join("tool-3333"), macho(&[(N_OSO, "/x/target/debug/deps/kept-c.cgu0.rcgu.o")])).unwrap();
    fs::write(examples.join("ex"), macho(&[(N_OSO, "/x/target/debug/deps/kept-b.cgu0.rcgu.o")])).unwrap();
    target
}

const ALL_DEPS: [&str; 13] = [
    "app-1111",
    "app-1111.d",
    "kept-a.cgu0.rcgu.o",
    "kept-b.cgu0.rcgu.o",
    "kept-c.cgu0.rcgu.o",
    "libdep-2222.rlib",
    "libdep-2222.rmeta",
    "plain.o",
    "stale-member.cgu0.rcgu.o",
    "stale-notdeps.cgu0.rcgu.o",
    "stale-old.cgu0.rcgu.o",
    "stale-symbol.cgu0.rcgu.o",
    "tool-3333",
];

fn all_deps() -> BTreeSet<String> {
    ALL_DEPS.iter().map(|n| n.to_string()).collect()
}

fn summary(target: &Path, scanned: usize, kept: usize, stale: usize, deleted: usize, dry: bool) -> String {
    let deps = target.join("debug/deps");
    format!(
        "prune-stale-objects: {scanned} Mach-O files scanned, {} .rcgu.o in {}: \
         {kept} referenced, {stale} stale, {deleted} deleted{}",
        kept + stale,
        deps.display(),
        if dry { " (dry run)" } else { "" }
    )
}

#[test]
fn prune_deletes_exactly_the_objects_no_current_binary_names() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));

    let mut expected = all_deps();
    for stale in [
        "stale-old.cgu0.rcgu.o",
        "stale-symbol.cgu0.rcgu.o",
        "stale-member.cgu0.rcgu.o",
        "stale-notdeps.cgu0.rcgu.o",
    ] {
        expected.remove(stale);
    }
    assert_eq!(names(&target.join("debug/deps")), expected, "{}", describe(&output));
    assert!(target.join("debug/outside.cgu0.rcgu.o").exists(), "a .rcgu.o outside deps was deleted");
    // Three distinct Mach-O files: app (twice, by hardlink), tool, ex.
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        summary(&target, 3, 3, 4, 4, false),
        "{}",
        describe(&output)
    );

    // Nothing is left to prune: a second run deletes nothing.
    let again = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(String::from_utf8_lossy(&again.stdout).trim(), summary(&target, 3, 3, 0, 0, false));
}

#[test]
fn dry_run_deletes_nothing_and_prints_the_counts() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &["--dry-run"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(names(&target.join("debug/deps")), all_deps(), "{}", describe(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        summary(&target, 3, 3, 4, 0, true),
        "{}",
        describe(&output)
    );
}

#[test]
fn cargo_target_dir_selects_the_target_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let chosen = fake_target(&dir.path().join("chosen"));
    let other = fake_target(&dir.path().join("other"));
    let output = prune(&uname_path(dir.path(), "Darwin"), &chosen, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(!chosen.join("debug/deps/stale-old.cgu0.rcgu.o").exists(), "{}", describe(&output));
    assert_eq!(names(&other.join("debug/deps")), all_deps(), "another target dir was touched");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&chosen.join("debug/deps").display().to_string()),
        "{}",
        describe(&output)
    );

    // A CARGO_TARGET_DIR without debug/deps is a no-op, not an error.
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let output = prune(&uname_path(dir.path(), "Darwin"), &empty, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("nothing to do"), "{}", describe(&output));
}

#[test]
fn off_macos_the_prune_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let output = prune(&uname_path(dir.path(), "Linux"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("not macOS"), "{}", describe(&output));
    assert_eq!(names(&target.join("debug/deps")), all_deps(), "{}", describe(&output));
}

#[test]
fn a_universal_binary_or_an_unknown_argument_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let path_env = uname_path(dir.path(), "Darwin");

    let output = prune(&path_env, &target, &["--force"]);
    assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage"), "{}", describe(&output));
    assert_eq!(names(&target.join("debug/deps")), all_deps());

    // FAT_MAGIC, big-endian: a universal binary whose slices are not read.
    fs::write(target.join("debug/fat"), [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0]).unwrap();
    let output = prune(&path_env, &target, &[]);
    assert!(!output.status.success(), "{}", describe(&output));
    assert_eq!(names(&target.join("debug/deps")), all_deps(), "{}", describe(&output));
}

// ---------------------------------------------------------------------------
// Cargo 1.100's layout: <debug>/build/<pkg>/<unit>/out, and a separate build dir

const UNIT_A: &str = "aaaaaaaaaaaaaaaa";
const UNIT_B: &str = "bbbbbbbbbbbbbbbb";

/// `<debug>/build/<pkg>/<unit>/out`, with a sibling `fingerprint/` when
/// `fingerprint` is set (a unit dir without one is not a unit dir).
fn unit_out(debug: &Path, pkg: &str, unit: &str, fingerprint: bool) -> PathBuf {
    let unit_dir = debug.join("build").join(pkg).join(unit);
    let out = unit_dir.join("out");
    fs::create_dir_all(&out).unwrap();
    if fingerprint {
        fs::create_dir_all(unit_dir.join("fingerprint")).unwrap();
    }
    out
}

fn write_objects(dir: &Path, objects: &[&str]) {
    for name in objects {
        touch(&dir.join(format!("{name}.cgu0.rcgu.o")));
    }
}

fn rcgu(name: &str) -> String {
    format!("{name}.cgu0.rcgu.o")
}

fn oso_binary(path: &Path, objects: &[String]) {
    let symbols: Vec<(u8, &str)> = objects.iter().map(|o| (N_OSO, o.as_str())).collect();
    fs::write(path, macho(&symbols)).unwrap();
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|n| n.to_string()).collect()
}

fn rcgu_names(dir: &Path) -> BTreeSet<String> {
    names(dir).into_iter().filter(|n| n.ends_with(".rcgu.o")).collect()
}

fn stdout_lines(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect()
}

/// A target holding only cargo 1.100 unit dirs (no `deps/`):
/// - pkg `app`, unit A: `kept1` (named by `debug/app`), `kept2` (named by the
///   binary `tool` that sits in this out dir), `stale1`, `stale2`, plus files
///   that are not `.rcgu.o` and so never touched;
/// - pkg `lib`, unit B: `kept3` (named by the example `ex`), `gone`.
fn new_layout_target(root: &Path) -> PathBuf {
    let target = root.join("target");
    let debug = target.join("debug");
    fs::create_dir_all(debug.join("examples")).unwrap();
    let a = unit_out(&debug, "app", UNIT_A, true);
    let b = unit_out(&debug, "lib", UNIT_B, true);
    write_objects(&a, &["kept1", "kept2", "stale1", "stale2"]);
    touch(&a.join("plain.o"));
    touch(&a.join("generated.rs"));
    write_objects(&b, &["kept3", "gone"]);
    let in_a = |n: &str| format!("/elsewhere/target/debug/build/app/{UNIT_A}/out/{}", rcgu(n));
    let in_b = |n: &str| format!("/elsewhere/target/debug/build/lib/{UNIT_B}/out/{}", rcgu(n));
    oso_binary(&debug.join("app"), &[in_a("kept1")]);
    oso_binary(&a.join("tool"), &[in_a("kept2")]);
    oso_binary(&debug.join("examples/ex"), &[in_b("kept3")]);
    target
}

fn unit_label(target: &Path) -> String {
    target.join("debug/build/<pkg>/<unit>/out").display().to_string()
}

#[test]
fn the_new_layout_prunes_unit_out_dirs_and_keeps_what_a_binary_names() {
    let dir = tempfile::tempdir().unwrap();
    let target = new_layout_target(dir.path());
    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));

    let a = target.join(format!("debug/build/app/{UNIT_A}/out"));
    let b = target.join(format!("debug/build/lib/{UNIT_B}/out"));
    assert_eq!(
        names(&a),
        set(&["kept1.cgu0.rcgu.o", "kept2.cgu0.rcgu.o", "plain.o", "generated.rs", "tool"]),
        "{}",
        describe(&output)
    );
    assert_eq!(names(&b), set(&["kept3.cgu0.rcgu.o"]), "{}", describe(&output));
    // No debug/deps in this target, so the unit dirs' line is the only one.
    assert_eq!(
        stdout_lines(&output),
        vec![format!(
            "prune-stale-objects: 3 Mach-O files scanned, 6 .rcgu.o in {}: 3 referenced, 3 stale, 3 deleted",
            unit_label(&target)
        )],
        "{}",
        describe(&output)
    );
    assert!(target.join("debug/.cargo-lock").exists(), "the cargo lock file was not created");

    let again = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert!(
        String::from_utf8_lossy(&again.stdout).contains("3 referenced, 0 stale, 0 deleted"),
        "{}",
        describe(&again)
    );
}

#[test]
fn a_unit_out_object_is_matched_by_its_trailing_build_pkg_unit_out_name() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let debug = target.join("debug");
    let units = [("p", UNIT_A), ("p", UNIT_B), ("q", UNIT_A)];
    for (pkg, unit) in units {
        write_objects(&unit_out(&debug, pkg, unit, true), &["same"]);
    }
    // Named by a path in a moved target: only `build/p/<A>/out/same` is meant.
    oso_binary(&debug.join("app"), &[format!("/moved/elsewhere/build/p/{UNIT_A}/out/{}", rcgu("same"))]);

    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let left = |pkg: &str, unit: &str| rcgu_names(&debug.join(format!("build/{pkg}/{unit}/out")));
    assert_eq!(
        left("p", UNIT_A),
        set(&["same.cgu0.rcgu.o"]),
        "the named object was deleted:\n{}",
        describe(&output)
    );
    assert!(
        left("p", UNIT_B).is_empty(),
        "a same-named object in another unit was kept:\n{}",
        describe(&output)
    );
    assert!(
        left("q", UNIT_A).is_empty(),
        "a same-named object in another package was kept:\n{}",
        describe(&output)
    );
}

#[test]
fn directories_outside_the_unit_pattern_are_never_touched() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let debug = target.join("debug");
    let valid = unit_out(&debug, "p", UNIT_A, true);
    write_objects(&valid, &["kept", "stale"]);
    oso_binary(&debug.join("app"), &[format!("/x/build/p/{UNIT_A}/out/{}", rcgu("kept"))]);

    // An older cargo's build-script dir, a unit name that is not 16 lowercase
    // hex digits (twice), a unit without `fingerprint/`, and a plain file.
    let untouched = [
        debug.join("build/p-0123456789abcdef/out"),
        unit_out(&debug, "p", "ABCDEF0123456789", true),
        unit_out(&debug, "p", "abc123", true),
        unit_out(&debug, "p", "cccccccccccccccc", false),
    ];
    for out in &untouched {
        fs::create_dir_all(out).unwrap();
        write_objects(out, &["old"]);
    }
    touch(&debug.join("build/stray.cgu0.rcgu.o"));

    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(rcgu_names(&valid), set(&["kept.cgu0.rcgu.o"]), "{}", describe(&output));
    for out in &untouched {
        assert_eq!(
            rcgu_names(out),
            set(&["old.cgu0.rcgu.o"]),
            "{} was pruned:\n{}",
            out.display(),
            describe(&output)
        );
    }
    assert!(debug.join("build/stray.cgu0.rcgu.o").exists(), "{}", describe(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("2 .rcgu.o in")
            && String::from_utf8_lossy(&output.stdout).contains("1 referenced, 1 stale, 1 deleted"),
        "only the one valid unit dir is counted:\n{}",
        describe(&output)
    );
}

#[test]
fn a_mixed_target_prunes_both_layouts_and_binaries_of_either_keep_objects_of_both() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let debug = target.join("debug");
    let out = unit_out(&debug, "p", UNIT_A, true);
    write_objects(&out, &["kept-n", "stale-n"]);
    touch(&debug.join("deps/kept-d.cgu0.rcgu.o"));
    // A binary in deps names an out-dir object; a binary in the out dir names a deps object.
    oso_binary(
        &debug.join("deps/mixed-4444"),
        &[format!("/x/target/debug/build/p/{UNIT_A}/out/{}", rcgu("kept-n"))],
    );
    oso_binary(&out.join("ob"), &["/x/target/debug/deps/kept-d.cgu0.rcgu.o".to_owned()]);

    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let mut deps = all_deps();
    deps.insert("kept-d.cgu0.rcgu.o".to_owned());
    deps.insert("mixed-4444".to_owned());
    for stale in ["stale-old", "stale-symbol", "stale-member", "stale-notdeps"] {
        deps.remove(&rcgu(stale));
    }
    assert_eq!(names(&debug.join("deps")), deps, "{}", describe(&output));
    assert_eq!(rcgu_names(&out), set(&["kept-n.cgu0.rcgu.o"]), "{}", describe(&output));

    // Five Mach-O files: the three of fake_target, mixed-4444 and ob.
    let lines = stdout_lines(&output);
    let deps_line = format!(
        "prune-stale-objects: 5 Mach-O files scanned, 8 .rcgu.o in {}: 4 referenced, 4 stale, 4 deleted",
        debug.join("deps").display()
    );
    let out_line = format!(
        "prune-stale-objects: 5 Mach-O files scanned, 2 .rcgu.o in {}: 1 referenced, 1 stale, 1 deleted",
        unit_label(&target)
    );
    assert_eq!(lines.len(), 2, "{}", describe(&output));
    assert!(lines.contains(&deps_line), "{}", describe(&output));
    assert!(lines.contains(&out_line), "{}", describe(&output));
}

#[test]
fn the_nothing_to_do_cases_of_each_layout_delete_nothing_and_exit_0() {
    let dir = tempfile::tempdir().unwrap();
    // debug/build with no unit dirs and no deps/.
    let target = dir.path().join("target");
    let old_script_out = target.join("debug/build/p-0123456789abcdef/out");
    fs::create_dir_all(&old_script_out).unwrap();
    write_objects(&old_script_out, &["old"]);
    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("<pkg>/<unit>/out, nothing to do"), "{}", describe(&output));
    assert_eq!(rcgu_names(&old_script_out), set(&["old.cgu0.rcgu.o"]), "{}", describe(&output));
}

/// Holds an exclusive lock on `dir/name` (created with its parents), as a
/// running cargo does.
fn hold_lock(dir: &Path, name: &str) -> fs::File {
    fs::create_dir_all(dir).unwrap();
    let file =
        fs::File::options().read(true).write(true).create(true).truncate(false).open(dir.join(name)).unwrap();
    file.lock().unwrap();
    file
}

#[test]
fn while_cargo_holds_the_target_lock_nothing_is_deleted_and_the_exit_is_0() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let debug = target.join("debug");
    let out = unit_out(&debug, "p", UNIT_A, true);
    write_objects(&out, &["stale-n"]);
    let path_env = uname_path(dir.path(), "Darwin");

    let lock = hold_lock(&debug, ".cargo-lock");
    let output = prune(&path_env, &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("a cargo build is using")
            && stdout.contains("(.cargo-lock is held), nothing deleted"),
        "{}",
        describe(&output)
    );
    assert_eq!(names(&debug.join("deps")), all_deps(), "{}", describe(&output));
    assert_eq!(rcgu_names(&out), set(&["stale-n.cgu0.rcgu.o"]), "{}", describe(&output));

    // The lock is the only thing that held the prune back.
    drop(lock);
    let output = prune(&path_env, &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(rcgu_names(&out).is_empty(), "{}", describe(&output));
    assert!(!names(&debug.join("deps")).contains("stale-old.cgu0.rcgu.o"), "{}", describe(&output));
}

/// The shapes of a build dir separate from the target, in a copy of the
/// script's repo layout so `{workspace-root}` is a temp dir:
/// `<root>/ws/scripts/prune-stale-objects.sh`, build dir `<root>/ws/bd`.
struct Split {
    script: PathBuf,
    target: PathBuf,
    build_debug: PathBuf,
}

fn split_fixture(root: &Path) -> Split {
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("scripts")).unwrap();
    let script = ws.join("scripts/prune-stale-objects.sh");
    fs::copy(repo_root().join("scripts/prune-stale-objects.sh"), &script).unwrap();
    let target = root.join("target");
    let debug = target.join("debug");
    let build_debug = ws.join("bd/debug");
    fs::create_dir_all(debug.join("examples")).unwrap();
    fs::create_dir_all(build_debug.join("deps")).unwrap();
    write_objects(&build_debug.join("deps"), &["kept-s", "kept-e", "stale-s"]);
    let out = unit_out(&build_debug, "p", UNIT_A, true);
    write_objects(&out, &["kept-o", "stale-o"]);
    // Artifacts are linked into the target dir; their objects live in the build dir.
    oso_binary(
        &debug.join("app"),
        &[
            "/x/bd/debug/deps/kept-s.cgu0.rcgu.o".to_owned(),
            format!("/x/bd/debug/build/p/{UNIT_A}/out/{}", rcgu("kept-o")),
        ],
    );
    oso_binary(&debug.join("examples/ex"), &["/x/bd/debug/deps/kept-e.cgu0.rcgu.o".to_owned()]);
    // The target's own deps/ is not the script's business in a split layout.
    fs::create_dir_all(debug.join("deps")).unwrap();
    write_objects(&debug.join("deps"), &["stale-t"]);
    Split { script, target, build_debug }
}

fn prune_split(path_env: &str, split: &Split, build_dir: &str) -> Output {
    Command::new("bash")
        .arg(&split.script)
        .env("PATH", path_env)
        .env("CARGO_TARGET_DIR", &split.target)
        .env("CARGO_BUILD_BUILD_DIR", build_dir)
        .output()
        .expect("failed to run bash")
}

#[test]
fn a_split_build_dir_with_workspace_root_is_pruned_and_the_target_deps_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let split = split_fixture(dir.path());
    let output = prune_split(&uname_path(dir.path(), "Darwin"), &split, "{workspace-root}/bd");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        rcgu_names(&split.build_debug.join("deps")),
        set(&["kept-s.cgu0.rcgu.o", "kept-e.cgu0.rcgu.o"]),
        "{}",
        describe(&output)
    );
    let out = split.build_debug.join(format!("build/p/{UNIT_A}/out"));
    assert_eq!(rcgu_names(&out), set(&["kept-o.cgu0.rcgu.o"]), "{}", describe(&output));
    assert_eq!(
        rcgu_names(&split.target.join("debug/deps")),
        set(&["stale-t.cgu0.rcgu.o"]),
        "the target's deps/ was pruned:\n{}",
        describe(&output)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("2 Mach-O files scanned, 3 .rcgu.o in")
            && stdout.contains("/bd/debug/deps: 2 referenced, 1 stale, 1 deleted"),
        "{}",
        describe(&output)
    );
    assert!(
        stdout.contains("2 Mach-O files scanned, 2 .rcgu.o in")
            && stdout.contains("<pkg>/<unit>/out: 1 referenced, 1 stale, 1 deleted"),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_split_build_dir_is_not_pruned_while_either_cargo_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let split = split_fixture(dir.path());
    let path_env = uname_path(dir.path(), "Darwin");
    let unchanged = |output: &Output| {
        assert_eq!(output.status.code(), Some(0), "{}", describe(output));
        assert_eq!(rcgu_names(&split.build_debug.join("deps")).len(), 3, "{}", describe(output));
        let out = split.build_debug.join(format!("build/p/{UNIT_A}/out"));
        assert_eq!(rcgu_names(&out).len(), 2, "{}", describe(output));
    };

    // The artifact dir's lock.
    let lock = hold_lock(&split.target.join("debug"), ".cargo-lock");
    let output = prune_split(&path_env, &split, "{workspace-root}/bd");
    unchanged(&output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("(.cargo-lock is held), nothing deleted"),
        "{}",
        describe(&output)
    );
    drop(lock);

    // The build dir's lock, which only a separate build dir has.
    let lock = hold_lock(&split.build_debug, ".cargo-build-lock");
    let output = prune_split(&path_env, &split, "{workspace-root}/bd");
    unchanged(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("a cargo build is using")
            && stdout.contains("(.cargo-build-lock is held), nothing deleted"),
        "{}",
        describe(&output)
    );
    drop(lock);

    // Both free: the prune runs, and both lock files now exist.
    let output = prune_split(&path_env, &split, "{workspace-root}/bd");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(rcgu_names(&split.build_debug.join("deps")).len(), 2, "{}", describe(&output));
    assert!(split.target.join("debug/.cargo-lock").exists());
    assert!(split.build_debug.join(".cargo-build-lock").exists());
}

#[test]
fn an_unresolvable_build_dir_template_or_an_empty_build_dir_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let split = split_fixture(dir.path());
    let path_env = uname_path(dir.path(), "Darwin");
    let unchanged = |output: &Output| {
        assert_eq!(output.status.code(), Some(0), "{}", describe(output));
        assert_eq!(rcgu_names(&split.build_debug.join("deps")).len(), 3, "{}", describe(output));
        assert_eq!(rcgu_names(&split.target.join("debug/deps")).len(), 1, "{}", describe(output));
    };

    for template in ["{cargo-cache-home}/bd", "{workspace-root}/{workspace-path-hash}"] {
        let output = prune_split(&path_env, &split, template);
        unchanged(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("cannot resolve CARGO_BUILD_BUILD_DIR=") && stdout.contains("nothing deleted"),
            "{template}:\n{}",
            describe(&output)
        );
    }

    // A build dir with neither deps/ nor build/.
    fs::create_dir_all(dir.path().join("ws/empty/debug")).unwrap();
    let output = prune_split(&path_env, &split, "{workspace-root}/empty");
    unchanged(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("nothing to do"), "{}", describe(&output));
}

#[test]
fn a_fat_file_in_a_unit_out_dir_keeps_that_units_objects_and_warns() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let debug = target.join("debug");
    let fat = unit_out(&debug, "gen", UNIT_A, true);
    let other = unit_out(&debug, "lib", UNIT_B, true);
    write_objects(&fat, &["unnamed"]);
    write_objects(&other, &["unnamed"]);
    // 0xcafebabe starts a universal binary and a Java class file alike.
    let class = fat.join("Gen.class");
    fs::write(&class, [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0]).unwrap();

    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        rcgu_names(&fat),
        set(&["unnamed.cgu0.rcgu.o"]),
        "the protected unit was pruned:\n{}",
        describe(&output)
    );
    assert!(
        rcgu_names(&other).is_empty(),
        "an unprotected unit kept its stale object:\n{}",
        describe(&output)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: skipped universal or class file")
            && stderr.contains(&class.display().to_string())
            && stderr.contains(&format!("keeping every object in {}", fat.display())),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_fat_file_in_deps_aborts_with_exit_1_even_when_unit_dirs_exist() {
    let dir = tempfile::tempdir().unwrap();
    let target = new_layout_target(dir.path());
    let debug = target.join("debug");
    fs::create_dir_all(debug.join("deps")).unwrap();
    write_objects(&debug.join("deps"), &["stale-d"]);
    fs::write(debug.join("deps/Gen-6666"), [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0]).unwrap();

    let output = prune(&uname_path(dir.path(), "Darwin"), &target, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(String::from_utf8_lossy(&output.stderr).contains("universal binary"), "{}", describe(&output));
    assert_eq!(rcgu_names(&debug.join("deps")), set(&["stale-d.cgu0.rcgu.o"]), "{}", describe(&output));
    assert_eq!(rcgu_names(&debug.join(format!("build/app/{UNIT_A}/out"))).len(), 4, "{}", describe(&output));
}

// ---------------------------------------------------------------------------
// scripts/test-sections.sh run

/// A `PATH` with the `uname` stub and a `cargo` that records each call and
/// whether `probe` existed at that moment, in `<dir>/cargo-called`.
fn probing_cargo(dir: &Path, probe: &Path) -> String {
    let path_env = uname_path(dir, "Darwin");
    let bin = dir.join("cargo-bin");
    fs::create_dir_all(&bin).unwrap();
    write_exec(
        &bin.join("cargo"),
        &format!(
            "#!/bin/sh\nif [ -e '{probe}' ]; then s=present; else s=absent; fi\necho \"$s $*\" >> '{log}'\nexit 0\n",
            probe = probe.display(),
            log = dir.join("cargo-called").display()
        ),
    );
    format!("{}:{path_env}", bin.display())
}

fn sections_run(path_env: &str, target: &Path) -> Output {
    Command::new("bash")
        .arg(repo_root().join("scripts/test-sections.sh"))
        .args(["run", "wire"])
        .env("PATH", path_env)
        .env("CARGO_TARGET_DIR", target)
        .env_remove("GITHUB_STEP_SUMMARY")
        .output()
        .expect("failed to run bash")
}

#[test]
fn sections_run_prunes_before_the_first_cargo_nextest_run() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    let stale = target.join("debug/deps/stale-old.cgu0.rcgu.o");
    let output = sections_run(&probing_cargo(dir.path(), &stale), &target);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));

    let log = fs::read_to_string(dir.path().join("cargo-called")).unwrap();
    let runs: Vec<&str> = log.lines().filter(|l| l.contains("nextest run")).collect();
    assert_eq!(runs.len(), 1, "{log}");
    assert!(runs[0].starts_with("absent "), "cargo nextest run saw the stale object:\n{log}");
    assert!(target.join("debug/deps/kept-a.cgu0.rcgu.o").exists(), "{log}");
}

#[test]
fn sections_run_stops_before_cargo_when_the_prune_fails() {
    let dir = tempfile::tempdir().unwrap();
    let target = fake_target(dir.path());
    fs::write(target.join("debug/fat"), [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0]).unwrap();
    let stale = target.join("debug/deps/stale-old.cgu0.rcgu.o");
    let output = sections_run(&probing_cargo(dir.path(), &stale), &target);
    assert!(!output.status.success(), "{}", describe(&output));
    let log = fs::read_to_string(dir.path().join("cargo-called")).unwrap_or_default();
    assert!(!log.contains("nextest run"), "cargo ran after a failed prune:\n{log}");
}

// ---------------------------------------------------------------------------
// A real crate, built twice

#[cfg(target_os = "macos")]
mod real_crate {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn cargo_build(krate: &Path, target: &Path) {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let output = Command::new(cargo)
            .args(["build", "--quiet", "--offline"])
            .current_dir(krate)
            .env("CARGO_TARGET_DIR", target)
            // Incremental on whatever the caller's env or config says: only an
            // incremental rustc gives a rebuild's objects new names, so only it
            // leaves stale first-build objects behind for the prune to remove.
            .env("CARGO_INCREMENTAL", "1")
            // No wrapper: sccache refuses to run with `CARGO_INCREMENTAL` set.
            .env("RUSTC_WRAPPER", "")
            .env("RUSTC_WORKSPACE_WRAPPER", "")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("CARGO_BUILD_RUSTFLAGS")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", describe(&output));
    }

    /// The directories that can hold a unit's objects: cargo before 1.100
    /// writes `debug/deps`, 1.100 writes `debug/build/<pkg>/<unit>/out`.
    fn object_dirs(target: &Path) -> Vec<PathBuf> {
        let debug = target.join("debug");
        let mut dirs = vec![debug.join("deps")];
        if let Ok(pkgs) = fs::read_dir(debug.join("build/tiny")) {
            for unit in pkgs.flatten() {
                dirs.push(unit.path().join("out"));
            }
        }
        dirs.retain(|d| d.is_dir());
        dirs
    }

    /// Every `.rcgu.o` file name under `object_dirs`, and which of the two
    /// layouts holds them: exactly one must.
    fn rcgu_objects(target: &Path) -> (BTreeSet<String>, bool) {
        let mut all = BTreeSet::new();
        let (mut in_deps, mut in_units) = (false, false);
        for dir in object_dirs(target) {
            let found: BTreeSet<String> =
                names(&dir).into_iter().filter(|n| n.ends_with(".rcgu.o")).collect();
            if dir.ends_with("deps") {
                in_deps |= !found.is_empty();
            } else {
                in_units |= !found.is_empty();
            }
            all.extend(found);
        }
        assert!(
            in_deps != in_units,
            "objects must sit in debug/deps or in unit out dirs, not both or neither"
        );
        (all, in_units)
    }

    /// The loose objects `nm` reads from the binary's debug map: an oracle
    /// independent of the script's own Mach-O reader.
    fn nm_oso(binary: &Path) -> BTreeSet<String> {
        let output = Command::new("nm").arg("-ap").arg(binary).output().unwrap();
        assert!(output.status.success(), "{}", describe(&output));
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|l| l.split_once(" OSO ").map(|(_, p)| p.to_owned()))
            .filter(|p| !p.contains('('))
            .map(|p| Path::new(&p).file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn panic_backtrace(binary: &Path) -> String {
        let output = Command::new(binary).arg("panic").env("RUST_BACKTRACE", "1").output().unwrap();
        assert!(!output.status.success(), "{}", describe(&output));
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    #[test]
    fn a_rebuild_leaves_the_old_objects_and_the_prune_removes_only_them() {
        let dir = tempfile::tempdir().unwrap();
        let krate = dir.path().join("tiny");
        let target = dir.path().join("target");
        fs::create_dir_all(krate.join("src")).unwrap();
        fs::write(
            krate.join("Cargo.toml"),
            "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
        )
        .unwrap();
        let main = krate.join("src/main.rs");
        fs::write(
            &main,
            "fn main() {\n    if std::env::args().count() > 1 {\n        explode();\n    }\n}\n\n\
             #[inline(never)]\nfn explode() {\n    panic!(\"boom\");\n}\n",
        )
        .unwrap();
        let binary = target.join("debug/tiny");

        cargo_build(&krate, &target);
        let (first, unit_layout) = rcgu_objects(&target);
        // Touch: a later mtime, so cargo recompiles the same source.
        let later = SystemTime::now() + Duration::from_secs(5);
        fs::File::options().write(true).open(&main).unwrap().set_modified(later).unwrap();
        cargo_build(&krate, &target);
        let (both, unit_layout_again) = rcgu_objects(&target);
        assert_eq!(unit_layout, unit_layout_again, "the layout changed between builds");
        let referenced = nm_oso(&binary);

        assert!(!referenced.is_empty(), "the binary names no loose objects");
        assert!(referenced.is_subset(&both), "nm names objects that do not exist");
        assert!(
            referenced.is_disjoint(&first),
            "the rebuild reused a first-build object name; the fixture no longer shows growth"
        );
        let second: BTreeSet<String> = both.difference(&first).cloned().collect();
        assert_eq!(second, referenced, "the rebuild wrote objects the binary does not name");

        let output = prune(&std::env::var("PATH").unwrap_or_default(), &target, &[]);
        assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
        assert_eq!(rcgu_objects(&target), (referenced.clone(), unit_layout), "{}", describe(&output));
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!(
                "{} referenced, {} stale, {} deleted",
                referenced.len(),
                first.len(),
                first.len()
            )),
            "{}",
            describe(&output)
        );

        // The objects the debug map names are where file:line comes from.
        let trace = panic_backtrace(&binary);
        assert!(trace.contains("src/main.rs:9:"), "the backtrace lost file:line after the prune:\n{trace}");
    }
}
