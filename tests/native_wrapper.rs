//! Isolated Cargo fixtures; no user config, shared targets, Kiri policy or transport.
#![cfg(target_os = "linux")]

use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

#[path = "common/fixture.rs"]
mod fixture;

#[cfg(not(feature = "offline-proof"))]
#[path = "common/project_config.rs"]
mod project_config;

const WRAPPER: &str = env!("CARGO_BIN_EXE_kiri-rustc-wrapper");

struct Trial {
    root: tempfile::TempDir,
    tools: PathBuf,
}

impl Trial {
    fn new() -> Result<Self> {
        let tools = PathBuf::from(
            std::env::var_os("RUST_BIN")
                .context("set RUST_BIN to the verified native toolchain bin directory")?,
        );
        ensure!(tools.is_absolute(), "expected absolute toolchain path");
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        for dir in ["home", "cargo-home", "tmp"] {
            fs::create_dir(root.path().join(dir))?;
        }
        Ok(Self { root, tools })
    }

    fn command(&self, program: &Path) -> Command {
        let root = self.root.path();
        let mut cmd = Command::new(program);
        // Cargo discovers config from its *current directory*, not --manifest-path.
        cmd.env_clear()
            .current_dir("/")
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.join("home"))
            .env("CARGO_HOME", root.join("cargo-home"))
            .env("TMPDIR", root.join("tmp"));
        cmd
    }

    fn cargo_test(&self, expected: u32) -> Result<Output> {
        let root = self.root.path();
        Ok(self
            .command(&self.tools.join("cargo"))
            .env("RUSTC", self.tools.join("rustc"))
            .env("RUSTDOC", self.tools.join("rustdoc"))
            .env("RUSTC_WRAPPER", WRAPPER)
            .env("CARGO_TARGET_DIR", root.join("target"))
            .env("KIRI_FIXTURE_SUM", expected.to_string())
            .env("KIRI_FIXTURE_RUNS", root.join("runs"))
            .args([
                "test",
                "--locked",
                "--offline",
                "--verbose",
                "-p",
                "app",
                "--lib",
                "--message-format=json",
                "--manifest-path",
            ])
            .arg(root.join("src/Cargo.toml"))
            .output()?)
    }
}

#[test]
#[ignore = "requires isolated offline Linux runner and real native toolchain in RUST_BIN"]
fn probes_and_compiler_errors_match_direct_rustc() -> Result<()> {
    let t = Trial::new()?;
    let rustc = t.tools.join("rustc");
    let source = t.root.path().join("bad.rs");
    fs::write(
        &source,
        "compile_error!(\"intentional compiler failure\");\n",
    )?;
    let product = t.root.path().join("bad.rmeta");
    for (args, success) in [
        (vec![OsStr::new("-vV")], true),
        // Cargo probes rustc using stdin and --print, not only -vV.
        (
            vec![
                OsStr::new("-"),
                OsStr::new("--crate-name=___"),
                OsStr::new("--print=file-names"),
            ],
            true,
        ),
        (
            vec![
                source.as_os_str(),
                OsStr::new("--crate-type=lib"),
                OsStr::new("--emit=metadata"),
                OsStr::new("-o"),
                product.as_os_str(),
            ],
            false,
        ),
    ] {
        let direct = t.command(&rustc).args(&args).output()?;
        let wrapped = t
            .command(Path::new(WRAPPER))
            .arg(&rustc)
            .args(args)
            .output()?;
        assert_eq!(direct.status.success(), success);
        assert_eq!(wrapped.status, direct.status);
        assert_eq!(wrapped.stdout, direct.stdout);
        assert_eq!(wrapped.stderr, direct.stderr);
        if !success {
            assert!(
                String::from_utf8_lossy(&wrapped.stderr).contains("intentional compiler failure")
            );
        }
    }
    // A caller-supplied, closed jobserver pair must not suppress a real
    // compiler warning. The separate admission unit test closes a live pair
    // without changing its flag text. No reading/borrowing jobserver tokens.
    fs::write(&source, "pub fn value() -> u32 { 7 }\n")?;
    let run = |wrapped| -> Result<Output> {
        let mut c = if wrapped {
            t.command(Path::new(WRAPPER))
        } else {
            t.command(&rustc)
        };
        if wrapped {
            c.arg(&rustc).env("KIRI_NATIVE_CACHE", "/tmp/cache");
        }
        Ok(c.env(
            "CARGO_MAKEFLAGS",
            "-j --jobserver-fds=1000000,1000001 --jobserver-auth=1000000,1000001",
        )
        .arg(&source)
        .args(["--crate-type=lib", "--emit=metadata", "-o"])
        .arg(&product)
        .output()?)
    };
    let direct = run(false)?;
    let wrapped = run(true)?;
    assert!(direct.status.success());
    assert!(String::from_utf8_lossy(&direct.stderr).contains("jobserver"));
    assert_eq!(direct.status, wrapped.status);
    assert_eq!(direct.stdout, wrapped.stdout);
    assert_eq!(direct.stderr, wrapped.stderr);
    Ok(())
}

#[test]
#[ignore = "requires isolated offline Linux runner"]
fn exec_preserves_os_arguments() -> Result<()> {
    let t = Trial::new()?;
    // Controlled stand-in for the next executable. Don't assume rustc accepts
    // non-UTF8 itself; the wrapper must pass the bytes to the supplied program.
    let dir = t.root.path().join(OsStr::from_bytes(b"next \xff"));
    fs::create_dir(&dir)?;
    let next = dir.join("printf");
    std::os::unix::fs::symlink("/usr/bin/printf", &next)?;
    let out = t
        .command(Path::new(WRAPPER))
        .arg(&next)
        .arg("<%s>")
        .args([
            OsStr::from_bytes(b"a \xfe"),
            OsStr::new(""),
            OsStr::new("$x*;x"),
        ])
        .output()?;
    assert!(out.status.success());
    assert_eq!(out.stdout, b"<a \xfe><><$x*;x>");
    assert!(out.stderr.is_empty());
    Ok(())
}

// One test executable. The expected sum is read only at runtime and every actual
// launch appends its observed result, including on an assertion failure.
const TEST: &str = r#"#[test]
fn fresh_sum() {
    use std::{env, fs::OpenOptions, io::Write};
    let expected: u32 = env::var("KIRI_FIXTURE_SUM").unwrap().parse().unwrap();
    let sum = left::value() + right::value();
    let mut runs = OpenOptions::new().create(true).append(true).open(env::var_os("KIRI_FIXTURE_RUNS").unwrap()).unwrap();
    writeln!(runs, "{sum}/{expected}").unwrap();
    assert_eq!(sum, expected);
}
"#;

fn assert_run(out: Output, pass: bool, dirty: &[&str]) -> Result<()> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.success() == pass,
        "unexpected Cargo status {}: {stderr}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout)
    );
    let mut artifacts = BTreeMap::new();
    for line in std::str::from_utf8(&out.stdout)?
        .lines()
        .filter(|l| l.starts_with('{'))
    {
        let msg: Value = serde_json::from_str(line)?;
        if msg["reason"] == "compiler-artifact" {
            let name = msg["target"]["name"].as_str().context("missing target")?;
            let fresh = msg["fresh"].as_bool().context("missing freshness")?;
            ensure!(
                artifacts.insert(name.to_owned(), fresh).is_none(),
                "duplicate fixture target"
            );
        }
    }
    for name in ["app", "left", "right"] {
        assert_eq!(
            artifacts.get(name),
            Some(&!dirty.contains(&name)),
            "{name}: Cargo freshness"
        );
    }
    if !dirty.is_empty() {
        ensure!(
            stderr.contains(WRAPPER),
            "Cargo did not report running the selected wrapper"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires isolated offline Linux runner and real native toolchain in RUST_BIN"]
fn cargo_owns_freshness_and_test_verdicts() -> Result<()> {
    let t = Trial::new()?;
    let src = t.root.path().join("src");
    fixture::fixture(&src, "base")?;
    fs::write(src.join("app/src/lib.rs"), TEST)?;
    let runs = t.root.path().join("runs");

    assert_run(t.cargo_test(7)?, true, &["left", "right", "app"])?;
    assert_run(t.cargo_test(7)?, true, &[])?;
    assert_run(t.cargo_test(8)?, false, &[])?;
    assert_eq!(fs::read_to_string(&runs)?, "7/7\n7/7\n7/8\n");

    // Cargo uses mtimes for source freshness; allow a tick on a coarse Linux fs.
    std::thread::sleep(Duration::from_millis(1100));
    let left = src.join("left/src/lib.rs");
    fs::write(&left, "pub fn value() -> u32 { 4 }\n")?;
    assert_run(t.cargo_test(8)?, true, &["left", "app"])?;
    let expected = "7/7\n7/7\n7/8\n8/8\n";
    assert_eq!(fs::read_to_string(&runs)?, expected);

    // The last green executable still exists. Cargo must report the compiler
    // error, not run it or return the old verdict.
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(left, "compile_error!(\"native wrapper fixture broke\");\n")?;
    let broken = t.cargo_test(8)?;
    assert!(!broken.status.success());
    assert!(String::from_utf8_lossy(&broken.stdout).contains("native wrapper fixture broke"));
    assert_eq!(fs::read_to_string(runs)?, expected);
    Ok(())
}
