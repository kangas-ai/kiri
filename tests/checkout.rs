//! Real Cargo in a private, unconfigured user environment. No SDK or server.
#![cfg(not(feature = "offline-proof"))]
use anyhow::{ensure, Result};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    process::Command,
};

fn invoke(root: &Path, cache: &Path, op: &str, code: i32, role: bool) -> Result<String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-kiri"));
    cmd.current_dir(root)
        .env_clear()
        .args(["kiri", "local"])
        .arg(cache)
        .args([op, "--verbose"])
        .env("KIRI_SENTINEL", "not-for-the-compiler");
    for key in ["PATH", "HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("CARGO_HOME", root.parent().unwrap().join("empty-home"));
    if role {
        cmd.env("KIRI_PROOF_ROLE", "reader");
    }
    let out = cmd.output()?;
    let log = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.code() == Some(code),
        "unexpected local status: {log}"
    );
    Ok(log.into_owned())
}

#[test]
#[ignore = "requires unprivileged user, host Cargo and no runner policy"]
fn checkout_dirty_retained_and_fallback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    let root = base.join("project");
    let cache = base.join("cache");
    fs::create_dir_all(root.join("src"))?;
    fs::create_dir(&cache)?;
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700))?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname='diskprobe'\nversion='0.1.0'\nedition='2021'\n",
    )?;
    fs::write(
        root.join("src/lib.rs"),
        r#"mod leaf;
        #[test] fn check() {
            assert!(std::env::var_os("KIRI_SENTINEL").is_none());
            assert!(std::fs::metadata("fail-now").is_err());
            assert_eq!(leaf::value(), 1);
        }"#,
    )?;
    let leaf = root.join("src/leaf.rs");
    let original = "pub fn value() -> u32 { 1 }";
    fs::write(&leaf, original)?;
    fs::write(root.join(".env"), "ignored")?;
    invoke(&root, &cache, "test", 1, true)?;
    ensure!(fs::read_dir(&cache)?.next().is_none());
    let test = |code| invoke(&root, &cache, "test", code, false);
    ensure!(test(0)?.contains("local cold"));
    fs::write(root.join(".env"), "also ignored")?;
    let warm = test(0)?;
    ensure!(
        warm.contains("local retained") && warm.contains("Fresh diskprobe"),
        "{warm}"
    );
    fs::write(root.join("fail-now"), "")?;
    ensure!(test(101)?.contains("local retained"));
    fs::remove_file(root.join("fail-now"))?;
    let old = leaf.metadata()?.modified()?;
    fs::write(&leaf, original.replace('1', "2"))?;
    fs::File::open(&leaf)?.set_modified(old)?;
    ensure!(test(101)?.contains("local cold"));
    fs::write(&leaf, original)?;
    ensure!(test(0)?.contains("local retained"));
    fs::remove_file(&leaf)?;
    test(101)?;
    fs::write(&leaf, original)?;
    ensure!(invoke(&root, &cache, "build", 0, false)?.contains("local retained"));
    ensure!(fs::read_dir(&cache)?
        .flatten()
        .any(|e| e.path().join("debug/libdiskprobe.rlib").is_file()));
    let check_reason = |code, reason: &str| -> Result<String> {
        let log = invoke(&root, &cache, "check", code, false)?;
        let prefix = format!("KIRI local uncached reason={reason} target=");
        ensure!(log.lines().any(|line| line.starts_with(&prefix)), "{log}");
        Ok(log)
    };
    let asset = root.join("src/private-project-name.txt");
    fs::write(&asset, "not a Rust source")?;
    check_reason(0, "nonstandard-source")?;
    fs::remove_file(asset)?;
    // Kiri cannot read this as Rust text, but Cargo need not read an unused module.
    let unreadable_text = root.join("src/private_project_name.rs");
    fs::write(&unreadable_text, [0xff])?;
    check_reason(0, "identity-unavailable")?;
    fs::remove_file(unreadable_text)?;
    fs::write(root.join("build.rs"), "fn main() {}")?;
    check_reason(0, "build-script")?;
    fs::write(
        root.join("build.rs"),
        "compile_error!(\"must execute\"); fn main() {}",
    )?;
    ensure!(check_reason(101, "build-script")?.contains("error: must execute"));
    fs::write(root.join("Cargo.toml"), "not valid toml")?;
    check_reason(101, "metadata-unavailable")?;
    let alias = base.join("alias");
    symlink(&cache, &alias)?;
    invoke(&root, &alias, "build", 1, false)?;
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o755))?;
    invoke(&root, &cache, "build", 1, false)?;
    Ok(())
}
