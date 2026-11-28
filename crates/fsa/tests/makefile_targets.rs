//! DT-012: `make build`/`make test`/`make run` resolve to the documented scripts,
//! with no divergent flags (SPEC-0012, DR-001).

use std::process::Command;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

fn dry_run(target: &str) -> String {
    let out = Command::new("make")
        .args(["-n", target])
        .current_dir(repo_root())
        .output()
        .expect("run make -n");
    assert!(out.status.success(), "make -n {target} failed: {out:?}");
    String::from_utf8(out.stdout).expect("utf8 make output")
}

#[test]
fn make_build_invokes_build_sh() {
    assert!(dry_run("build").contains("build.sh"));
}

#[test]
fn make_test_invokes_test_sh() {
    assert!(dry_run("test").contains("test.sh"));
}

/// SPEC-0119 FR-NEW-017 (declared exception: this test pinned `run.sh`, which is removed).
#[test]
fn e2e_0119_020_make_run_builds_from_source_and_no_helper_script_remains() {
    let plan = dry_run("run");
    assert!(plan.contains("cargo run"), "{plan}");
    assert!(!plan.contains("run.sh"), "{plan}");
    assert!(!repo_root().join("run.sh").exists(), "run.sh must be gone");
    let with_args = Command::new("make")
        .args(["-n", "run", "ARGS=version"])
        .current_dir(repo_root())
        .output()
        .expect("make -n run ARGS");
    assert!(String::from_utf8_lossy(&with_args.stdout).contains("-- version"));
}

const BIN: &str = env!("CARGO_BIN_EXE_fsa");

/// `make <target> BINDIR=<dir>` with the build skipped and the test binary as the product.
fn make_in(target: &str, bindir: &std::path::Path) -> std::process::Output {
    Command::new("make")
        .args([target, "SKIP_BUILD=1"])
        .arg(format!("FSA_BIN={BIN}"))
        .arg(format!("BINDIR={}", bindir.display()))
        .current_dir(repo_root())
        .output()
        .expect("run make")
}

fn text(o: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn e2e_0119_001_install_puts_the_program_in_the_install_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let bin1 = tmp.path().join("bin1");
    let out = make_in("install", &bin1);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains(&format!("installed {}/fsa", bin1.display())), "{}", text(&out));
    let installed = bin1.join("fsa");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&installed).unwrap().permissions().mode() & 0o111, 0o111);
    let v = Command::new(&installed).arg("version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&v.stdout).trim(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn e2e_0119_002_uninstall_removes_only_the_program() {
    let tmp = tempfile::tempdir().unwrap();
    let bin1 = tmp.path().join("bin1");
    assert!(make_in("install", &bin1).status.success());
    let data1 = tmp.path().join("data1");
    std::fs::create_dir_all(&data1).unwrap();
    std::fs::write(data1.join("key"), "abc").unwrap();
    let out = make_in("uninstall", &bin1);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains(&format!("removed {}/fsa", bin1.display())), "{}", text(&out));
    assert!(!bin1.join("fsa").exists());
    assert_eq!(std::fs::read_to_string(data1.join("key")).unwrap(), "abc");
}

#[test]
fn e2e_0119_013_installing_twice_is_the_same_as_once() {
    let tmp = tempfile::tempdir().unwrap();
    let bin1 = tmp.path().join("bin1");
    assert!(make_in("install", &bin1).status.success());
    let again = make_in("install", &bin1);
    assert!(again.status.success(), "{}", text(&again));
    let names: Vec<_> = std::fs::read_dir(&bin1).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, vec![std::ffi::OsString::from("fsa")]);
}

/// Review finding: a failed install installs nothing and leaves no temporary file; a folder
/// with a space in its name works.
#[test]
fn e2e_0119_013_a_missing_binary_installs_nothing_and_a_path_with_a_space_works() {
    let tmp = tempfile::tempdir().unwrap();
    let spaced = tmp.path().join("my bin");
    let out = Command::new("make")
        .args(["install", "SKIP_BUILD=1", "FSA_BIN=/definitely/not/here"])
        .arg(format!("BINDIR={}", spaced.display()))
        .current_dir(repo_root())
        .output()
        .expect("run make");
    assert!(!out.status.success());
    assert!(text(&out).contains("error: cannot install /definitely/not/here"), "{}", text(&out));
    assert!(!spaced.join("fsa").exists() && !spaced.join("fsa.new").exists());
    assert!(make_in("install", &spaced).status.success());
    assert!(spaced.join("fsa").exists());
}

#[test]
fn e2e_0119_014_uninstall_with_nothing_installed_succeeds_and_refuses_a_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let bin2 = tmp.path().join("bin2");
    std::fs::create_dir_all(&bin2).unwrap();
    for _ in 0..2 {
        let out = make_in("uninstall", &bin2);
        assert!(out.status.success(), "{}", text(&out));
        assert!(
            text(&out).contains(&format!("nothing to remove: {}/fsa", bin2.display())),
            "{}",
            text(&out)
        );
    }
    let bin3 = tmp.path().join("bin3");
    std::fs::create_dir_all(bin3.join("fsa")).unwrap();
    let out = make_in("uninstall", &bin3);
    assert!(!out.status.success());
    assert!(
        text(&out).contains(&format!(
            "error: {}/fsa is a folder, not the installed program",
            bin3.display()
        )),
        "{}",
        text(&out)
    );
    assert!(bin3.join("fsa").is_dir());
}
