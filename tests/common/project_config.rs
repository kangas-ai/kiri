use super::{fixture, Trial, TEST, WRAPPER};
use anyhow::{ensure, Result};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};

fn project(t: &Trial) -> Result<PathBuf> {
    let src = t.root.path().join("project");
    fixture::fixture(&src, "base")?;
    fs::set_permissions(&src, fs::Permissions::from_mode(0o700))?;
    Ok(src)
}

// Invoke with Cargo's external-subcommand argv. No PATH shim or installation.
fn kiri(t: &Trial, project: &Path, op: &str) -> Command {
    let mut cmd = t.command(Path::new(env!("CARGO_BIN_EXE_cargo-kiri")));
    cmd.current_dir(project).args(["kiri", op]);
    cmd
}

fn invoke(cmd: &mut Command, ok: bool) -> Result<String> {
    let out = cmd.output()?;
    ensure!(
        out.status.success() == ok,
        "unexpected status {}: {}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires isolated offline unprivileged Linux with no runner policy"]
fn enable_ordinary_build_and_test_then_disable() -> Result<()> {
    let t = Trial::new()?;
    let src = project(&t)?;
    fs::write(src.join("app/src/lib.rs"), TEST)?;
    // Exercise actual `cargo kiri ...` discovery without altering PATH. The
    // only registration lives in this fixture's disposable Cargo home.
    let bin = t.root.path().join("cargo-home/bin");
    fs::create_dir(&bin)?;
    symlink(env!("CARGO_BIN_EXE_cargo-kiri"), bin.join("cargo-kiri"))?;
    let manage = |op: &str, ok| {
        invoke(
            t.command(&t.tools.join("cargo"))
                .current_dir(&src)
                .args(["kiri", op]),
            ok,
        )
    };
    for (op, state) in [
        ("status", "disabled"),
        ("enable", "enabled"),
        ("status", "enabled"),
    ] {
        let msg = manage(op, true)?;
        assert!(msg.contains(state) && msg.contains("pass-through only; no cache speedup"));
    }
    let config = src.join(".cargo/config.toml");
    let original = fs::read(&config)?;
    manage("enable", false)?;
    assert_eq!(fs::read(&config)?, original);

    let runs = t.root.path().join("runs");
    let cargo = |op: &str, target: &str, sum: &str, ok: bool| -> Result<String> {
        // Unlike the per-command wrapper fixture, the cwd is the project and
        // *only* its generated Cargo config selects the wrapper.
        let out = t
            .command(&t.tools.join("cargo"))
            .current_dir(&src)
            .env("RUSTC", t.tools.join("rustc"))
            .env("RUSTDOC", t.tools.join("rustdoc"))
            .env("CARGO_TARGET_DIR", t.root.path().join(target))
            .env("KIRI_FIXTURE_RUNS", &runs)
            .env("KIRI_FIXTURE_SUM", sum)
            .args([
                op,
                "-p",
                "app",
                "--lib",
                "--verbose",
                "--locked",
                "--offline",
            ])
            .output()?;
        let log = String::from_utf8(out.stderr)?;
        ensure!(out.status.success() == ok, "ordinary cargo {op}: {log}");
        Ok(log)
    };
    assert!(cargo("build", "on", "7", true)?.contains(WRAPPER));
    assert!(cargo("test", "on", "7", true)?.contains(WRAPPER));
    cargo("test", "on", "8", false)?; // warm executable, new verdict
    assert_eq!(fs::read_to_string(&runs)?, "7/7\n7/8\n");
    let neighbor = src.join(".cargo/unrelated");
    fs::write(&neighbor, "keep")?;
    for op in ["disable", "status"] {
        assert!(manage(op, true)?.contains("disabled"));
    }
    assert!(!config.try_exists()?);
    assert_eq!(fs::read_to_string(neighbor)?, "keep");
    // Cold target so absence from Cargo's command log actually tests disable.
    assert!(!cargo("build", "off", "7", true)?.contains(WRAPPER));
    assert!(!cargo("test", "off", "7", true)?.contains(WRAPPER));
    assert_eq!(fs::read_to_string(runs)?, "7/7\n7/8\n7/7\n");
    Ok(())
}

#[test]
#[ignore = "requires isolated offline unprivileged Linux with no runner policy"]
fn conflicts_and_edits_are_not_overwritten_or_removed() -> Result<()> {
    let t = Trial::new()?;
    let src = project(&t)?;
    let base = t.root.path();
    let dir = src.join(".cargo");
    let config = dir.join("config.toml");
    let cargo_home = base.join("cargo-home");
    for key in [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        invoke(kiri(&t, &src, "enable").env(key, ""), false)?;
    }
    invoke(kiri(&t, &src, "enable").env("HOME", &src), false)?;
    invoke(kiri(&t, &src, "enable").env("CARGO_HOME", &dir), false)?;
    invoke(
        kiri(&t, &src, "enable").env("CARGO_HOME", "relative"),
        false,
    )?;
    fs::create_dir(base.join(".cargo"))?;
    for inherited in [base.join(".cargo/config"), cargo_home.join("config.toml")] {
        fs::write(&inherited, "[build]\nrustc-wrapper='other'\n")?;
        invoke(&mut kiri(&t, &src, "enable"), false)?;
        assert!(inherited.is_file());
        fs::remove_file(inherited)?;
    }
    assert!(!dir.try_exists()?);
    symlink(&cargo_home, &dir)?;
    invoke(&mut kiri(&t, &src, "enable"), false)?;
    assert!(!cargo_home.join("config.toml").try_exists()?);
    fs::remove_file(&dir)?;
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let foreign = base.join("unrelated");
    fs::write(&foreign, "belongs to user")?;
    symlink(&foreign, &config)?;
    for op in ["enable", "status", "disable"] {
        invoke(&mut kiri(&t, &src, op), false)?;
    }
    assert!(config.is_symlink());
    assert_eq!(fs::read_to_string(&foreign)?, "belongs to user");
    fs::remove_file(&config)?;
    for path in [dir.join("config"), config.clone()] {
        fs::write(&path, "# user config\n")?;
        for op in ["enable", "disable"] {
            invoke(&mut kiri(&t, &src, op), false)?;
        }
        assert_eq!(fs::read_to_string(&path)?, "# user config\n");
        fs::remove_file(path)?;
    }
    invoke(&mut kiri(&t, &src, "enable"), true)?;
    let original = fs::read_to_string(&config)?;
    let edited = format!("{original}# user edit\n");
    fs::write(&config, &edited)?;
    for op in ["status", "disable"] {
        invoke(&mut kiri(&t, &src, op), false)?;
    }
    assert_eq!(fs::read_to_string(&config)?, edited);
    // Identical bytes at a different inode are not authority to delete it.
    fs::rename(&config, base.join("saved"))?;
    fs::write(&config, &original)?;
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
    invoke(&mut kiri(&t, &src, "disable"), false)?;
    assert_eq!(fs::read_to_string(config)?, original);
    Ok(())
}
