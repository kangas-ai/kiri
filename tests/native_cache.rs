//! Real Cargo in the pinned runner namespace; never use a host checkout or user config.
#![cfg(all(target_os = "linux", feature = "native-wrapper"))]

#[path = "common/libtest.rs"]
mod libtest;

use anyhow::{ensure, Context, Result};
use cargo_kiri::Blob;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};

struct Trial {
    root: tempfile::TempDir,
    pin: String,
}

impl Trial {
    fn new() -> Result<Self> {
        let pin = std::env::var("SDK_SHA256")
            .context("independently verify and supply the mounted pilot SDK SHA-256")?;
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        for path in [
            "src/leaf/src",
            "src/app/src",
            "target",
            "pilot",
            "tmp/cache",
            "tmp/home",
            "tmp/cargo",
        ] {
            fs::create_dir_all(root.path().join(path))?;
        }
        fs::set_permissions(
            root.path().join("tmp/cache"),
            fs::Permissions::from_mode(0o700),
        )?;
        fs::set_permissions(
            root.path().join("target"),
            fs::Permissions::from_mode(0o700),
        )?;
        fs::copy(
            env!("CARGO_BIN_EXE_kiri-rustc-wrapper"),
            root.path().join("pilot/wrapper"),
        )?;
        let src = root.path().join("src");
        fs::write(src.join("Cargo.toml"), "[workspace]\nresolver='2'\nmembers=['app','leaf']\n[profile.dev]\nincremental=false\ncodegen-units=1\n")?;
        for pkg in ["app", "leaf"] {
            let deps = if pkg == "app" {
                "[dependencies]\nleaf={path='../leaf'}\n"
            } else {
                ""
            };
            fs::write(
                src.join(pkg).join("Cargo.toml"),
                format!("[package]\nname='{pkg}'\nversion='0.1.0'\nedition='2021'\n{deps}"),
            )?;
        }
        fs::write(src.join("Cargo.lock"), "version=4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['leaf']\n[[package]]\nname='leaf'\nversion='0.1.0'\n")?;
        Ok(Self { root, pin })
    }

    fn clean(&self) -> Result<()> {
        let target = self.root.path().join("target");
        fs::remove_dir_all(&target)?;
        fs::create_dir(&target)?;
        Ok(fs::set_permissions(
            target,
            fs::Permissions::from_mode(0o700),
        )?)
    }

    fn run(&self, op: &str, cache: bool, success: bool) -> Result<Output> {
        self.run_jobs(op, cache, success, &["--jobs=1"])
    }

    fn run_jobs(&self, op: &str, cache: bool, success: bool, jobs: &[&str]) -> Result<Output> {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("/usr/bin/bwrap");
        // Make the stock-vs-default-ACL mode change observable on any runner.
        unsafe {
            cmd.pre_exec(|| {
                libc::umask(0o022);
                Ok(())
            });
        }
        cmd.env_clear().current_dir("/").args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--cap-drop",
            "ALL",
            "--hostname",
            "kiri",
            "--ro-bind",
            "/opt/gl-hermetic/sdk",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
        ]);
        for (dir, mode) in [
            ("src", "--ro-bind"),
            ("target", "--bind"),
            ("tmp", "--bind"),
            ("pilot", "--ro-bind"),
        ] {
            cmd.arg(mode)
                .arg(self.root.path().join(dir))
                .arg(format!("/{dir}"));
        }
        cmd.args([
            "--chdir",
            "/src",
            "--setenv",
            "PATH",
            "/opt/rust/bin:/usr/bin:/bin",
            "--setenv",
            "HOME",
            "/tmp/home",
            "--setenv",
            "CARGO_HOME",
            "/tmp/cargo",
            "--setenv",
            "CARGO_TARGET_DIR",
            "/target",
            "--setenv",
            "CARGO_BUILD_JOBS",
            "1",
            "--setenv",
            "RUSTC",
            "/opt/rust/bin/rustc",
        ]);
        if cache {
            cmd.args([
                "--setenv",
                "RUSTC_WRAPPER",
                "/pilot/wrapper",
                "--setenv",
                "KIRI_NATIVE_CACHE",
                "/tmp/cache",
                "--setenv",
                "KIRI_NATIVE_SDK_SHA256",
            ])
            .arg(&self.pin);
        }
        if cache && jobs == ["--jobs=1"] {
            cmd.args(["/pilot/wrapper", "--kiri-native-serial-cargo", op]);
        } else {
            cmd.args(["/opt/rust/bin/cargo", op]).args(jobs).args([
                "--locked",
                "--offline",
                "--message-format=json",
                "-p",
                "app",
                "--bin",
                "app",
            ]);
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success() == success,
            "unexpected status {}: {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        Ok(out)
    }

    fn products(&self) -> Result<BTreeMap<String, (u32, Blob)>> {
        let mut artifacts = BTreeMap::new();
        for entry in fs::read_dir(self.root.path().join("target/debug/deps"))? {
            let path = entry?.path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if name.starts_with("leaf-") || name.starts_with("libleaf-") {
                artifacts.insert(
                    name.to_owned(),
                    (
                        path.metadata()?.permissions().mode(),
                        Blob::read(fs::File::open(path)?)?,
                    ),
                );
            }
        }
        ensure!(artifacts.len() == 3, "expected dep-info, rmeta and rlib");
        Ok(artifacts)
    }

    fn ac(&self) -> Result<Vec<PathBuf>> {
        Ok(fs::read_dir(self.root.path().join("tmp/cache"))?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"ac-"))
            .map(|e| e.path())
            .collect())
    }
}

fn leaf_messages(out: &Output, fresh: bool) -> Result<Vec<Value>> {
    let mut messages = vec![];
    let mut artifacts = 0;
    for line in std::str::from_utf8(&out.stdout)?
        .lines()
        .filter(|s| s.starts_with('{'))
    {
        let value: Value = serde_json::from_str(line)?;
        if value["target"]["name"] == "leaf" {
            if value["reason"] == "compiler-artifact" {
                assert_eq!(value["fresh"], fresh);
                artifacts += 1;
            }
            messages.push(value);
        }
    }
    assert_eq!(artifacts, 1);
    ensure!(
        messages.iter().any(|v| v["reason"] == "compiler-message"
            && v["message"]["message"]
                .as_str()
                .is_some_and(|s| s.contains("spare"))),
        "missing leaf warning"
    );
    Ok(messages)
}

#[test]
#[ignore = "requires offline unprivileged Linux ARM64 runner, verified pilot SDK, bubblewrap"]
fn clean_target_hit_changed_leaf_miss_fresh_verdict_and_corruption() -> Result<()> {
    let t = Trial::new()?;
    let root = t.root.path();
    let leaf = root.join("src/leaf/src/lib.rs");
    let app = root.join("src/app/src/main.rs");
    let hit = root.join("tmp/cache/last-hit");
    let source = |n| format!("pub fn value() -> u32 {{ {n} }}\nfn spare() -> u32 {{ 1 }}\n");
    fs::write(&leaf, source(7))?;
    let main = "fn main() {}\n#[test] fn value() { use std::io::Write; let v=leaf::value(); writeln!(std::fs::OpenOptions::new().append(true).create(true).open(\"/tmp/runs\").unwrap(), \"{v}\").unwrap(); assert_eq!(v, 7); }\n";
    fs::write(&app, main)?;

    let direct = leaf_messages(&t.run("build", false, true)?, false)?;
    let products = t.products()?;
    t.clean()?;
    assert_eq!(leaf_messages(&t.run("build", true, true)?, false)?, direct);
    assert_eq!(t.products()?, products);
    let ac = t.ac()?;
    assert_eq!(ac.len(), 1, "cold leaf was not published");
    assert!(!hit.exists());

    t.clean()?;
    fs::write(&app, format!("{main}// application edit\n"))?;
    assert_eq!(leaf_messages(&t.run("build", true, true)?, false)?, direct);
    assert_eq!(t.products()?, products);
    assert_eq!(
        fs::read_to_string(&hit)?,
        ac[0]
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .trim_start_matches("ac-")
    );
    fs::remove_file(&hit)?;
    let warm = t.run("test", true, true)?;
    leaf_messages(&warm, true)?;
    assert!(!hit.exists(), "Cargo fresh must not consult wrapper");
    let exe = std::str::from_utf8(&warm.stdout)?
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .find(|v| {
            v["reason"] == "compiler-artifact"
                && v["profile"]["test"] == true
                && v["target"]["name"] == "app"
        })
        .context("missing Cargo test harness")?;
    let name = std::path::Path::new(exe["executable"].as_str().context("missing harness path")?)
        .strip_prefix("/target/debug/deps")?;
    let harness = root.join("target/debug/deps").join(name);
    ensure!(
        harness.metadata()?.permissions().mode() & 0o111 != 0,
        "harness not executable"
    );
    let executable = Blob::read(fs::File::open(&harness)?)?;
    let original = leaf.metadata()?;
    // Force Cargo dirtiness without sleeping or deleting the runnable harness.
    fs::write(&leaf, "compile_error!(\"warm native failure\");\n")?;
    fs::File::open(&leaf)?
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))?;
    let failure = t.run("test", true, false)?;
    assert!(String::from_utf8_lossy(&failure.stdout).contains("warm native failure"));
    assert_eq!(Blob::read(fs::File::open(harness)?)?, executable);
    assert_eq!(fs::read_to_string(root.join("tmp/runs"))?, "7\n");

    // Change only the library, with the original *valid* cache and exactly
    // the same build command. A corrupt cache or different profile isn't a miss proof.
    fs::write(&leaf, source(8))?;
    fs::set_permissions(&leaf, original.permissions())?;
    fs::File::open(&leaf)?.set_modified(original.modified()?)?;
    let edited = leaf.metadata()?;
    assert_eq!(edited.len(), original.len());
    assert_eq!(edited.modified()?, original.modified()?);
    assert_eq!(edited.permissions().mode(), original.permissions().mode());
    t.clean()?;
    let changed = leaf_messages(&t.run("build", true, true)?, false)?;
    let edited_products = t.products()?;
    assert_ne!(edited_products, products);
    assert_eq!(
        t.ac()?.len(),
        2,
        "changed leaf must publish a distinct action"
    );
    assert!(!hit.exists());
    leaf_messages(&t.run("test", true, false)?, true)?;
    assert_eq!(fs::read_to_string(root.join("tmp/runs"))?, "7\n8\n");

    t.clean()?;
    assert_eq!(
        leaf_messages(&t.run("build", false, true)?, false)?,
        changed
    );
    assert_eq!(t.products()?, edited_products);
    let compile = root.join("tmp/cache/last-compile");
    let edited_row = t
        .ac()?
        .into_iter()
        .find(|p| p != &ac[0])
        .context("missing edited key")?;
    let edited_key = edited_row
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .trim_start_matches("ac-");
    fs::remove_file(&compile)?;
    t.clean()?;
    assert_eq!(leaf_messages(&t.run("build", true, true)?, false)?, changed);
    assert_eq!(t.products()?, edited_products);
    assert_eq!(fs::read_to_string(&hit)?, edited_key);
    assert!(!compile.exists());
    fs::remove_file(&hit)?;
    // Damage an actual payload (not its name or length); no partial hit or replay.
    let rlib = edited_products
        .iter()
        .find(|(name, _)| name.ends_with(".rlib"))
        .unwrap()
        .1;
    let bad = root.join("tmp/cache").join(&rlib.1.hash);
    let mut bytes = fs::read(&bad)?;
    bytes[0] ^= 1;
    fs::write(bad, bytes)?;
    t.clean()?;
    assert_eq!(leaf_messages(&t.run("build", true, true)?, false)?, changed);
    assert_eq!(t.products()?, edited_products);
    assert!(!hit.exists());

    assert_eq!(
        fs::read_to_string(&compile)?,
        edited_key,
        "corrupt hit did not fall back to rustc for the same key"
    );
    fs::remove_file(&compile)?;
    fs::write(&leaf, "pub fn value(x: u8) -> u32 { x }\n")?;
    t.clean()?;
    let bad = t.run("build", true, false)?;
    let errors = |out: &Output| -> Result<Vec<Value>> {
        Ok(std::str::from_utf8(&out.stdout)?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|msg| msg["reason"] == "compiler-message" && msg["message"]["level"] == "error")
            .collect())
    };
    let diagnostics = errors(&bad)?;
    assert_eq!(
        diagnostics
            .iter()
            .filter(|msg| msg["message"]["code"]["code"] == "E0308")
            .count(),
        1
    );
    assert!(
        compile.is_file(),
        "type error did not exercise the admitted, post-spawn path"
    );
    assert!(!hit.exists());
    assert_eq!(t.ac()?.len(), 2);
    t.clean()?;
    assert_eq!(diagnostics, errors(&t.run("build", false, false)?)?);
    fs::remove_file(&compile)?;

    fs::write(leaf, "compile_error!(\"fresh native failure\");\n")?;
    t.clean()?;
    let out = t.run("test", true, false)?;
    assert!(String::from_utf8_lossy(&out.stdout).contains("fresh native failure"));
    assert_eq!(fs::read_to_string(root.join("tmp/runs"))?, "7\n8\n");
    assert!(!hit.exists());
    assert_eq!(t.ac()?.len(), 2);
    assert!(
        !compile.exists(),
        "unsupported source must exec, not enter capture"
    );
    Ok(())
}

// Compare Cargo's structured diagnostics and artifact identities, not its progress
// output or libtest timings. Read the actual harness named by this invocation.
#[derive(Debug, PartialEq)]
struct TestObservation {
    status: Option<i32>,
    messages: Vec<Value>,
    products: BTreeMap<String, (u32, Blob)>,
}

fn observe_test(
    t: &Trial,
    wrapped: bool,
    value: Option<u32>,
    fresh: bool,
) -> Result<TestObservation> {
    let witness = t.root.path().join("tmp/observed-value");
    if witness.try_exists()? {
        fs::remove_file(&witness)?;
    }
    let out = t.run("test", wrapped, value == Some(7))?;
    let messages = std::str::from_utf8(&out.stdout)?
        .lines()
        .filter(|s| s.starts_with('{'))
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let mut artifacts = vec![];
    let mut products = BTreeMap::new();
    for msg in messages
        .iter()
        .filter(|m| m["reason"] == "compiler-artifact")
    {
        assert_eq!(msg["fresh"], fresh);
        let name = msg["target"]["name"].as_str().context("missing target")?;
        artifacts.push(name);
        if name == "app" {
            assert_eq!(msg["profile"]["test"], true);
            let exe = msg["executable"].as_str().context("missing harness")?;
            let path = t
                .root
                .path()
                .join("target/debug/deps")
                .join(std::path::Path::new(exe).strip_prefix("/target/debug/deps")?);
            let mode = path.metadata()?.permissions().mode();
            ensure!(mode & 0o111 != 0, "harness not executable");
            products.insert(exe.to_owned(), (mode, Blob::read(fs::File::open(path)?)?));
        }
    }
    if let Some(v) = value {
        assert_eq!(artifacts, ["leaf", "app"]);
        products.extend(t.products()?);
        assert_eq!(fs::read_to_string(witness)?, v.to_string());
        assert_eq!(
            libtest::verdicts(std::str::from_utf8(&out.stdout)?)?,
            [("value", if v == 7 { "ok" } else { "FAILED" })]
        );
        assert_eq!(out.status.code(), Some(if v == 7 { 0 } else { 101 }));
    } else {
        assert!(artifacts.is_empty());
        assert!(libtest::verdicts(std::str::from_utf8(&out.stdout)?)?.is_empty());
        assert_eq!(out.status.code(), Some(101));
        assert!(!witness.try_exists()?);
        ensure!(
            messages.iter().any(|m| m["reason"] == "compiler-message"
                && m["target"]["name"] == "leaf"
                && m["message"]["level"] == "error"
                && m["message"]["message"]
                    .as_str()
                    .is_some_and(|s| s.contains("/tmp/external.rs") && s.contains("No such file"))),
            "missing include diagnostic"
        );
    }
    Ok(TestObservation {
        status: out.status.code(),
        messages,
        products,
    })
}

#[test]
#[ignore = "requires offline unprivileged Linux ARM64 runner, verified pilot SDK, bubblewrap"]
fn admitted_hit_then_external_include_bypasses_cache() -> Result<()> {
    let t = Trial::new()?;
    let root = t.root.path();
    let leaf = root.join("src/leaf/src/lib.rs");
    let external = root.join("tmp/external.rs");
    fs::write(
        &leaf,
        "pub fn value() -> u32 { 7 }\nfn spare() -> u32 { 1 }\n",
    )?;
    fs::write(
        root.join("src/app/src/main.rs"),
        r#"fn main() {}
#[test] fn value() {
    let n = leaf::value();
    std::fs::write("/tmp/observed-value", n.to_string()).unwrap();
    assert_eq!(n, 7);
}
"#,
    )?;
    let hit = root.join("tmp/cache/last-hit");
    let compile = root.join("tmp/cache/last-compile");
    let cold = |wrapped, value| {
        t.clean()?;
        observe_test(&t, wrapped, value, false)
    };
    let plain = cold(false, Some(7))?;
    assert_eq!(cold(true, Some(7))?, plain);
    let rows = t.ac()?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("expected one admitted row")
    };
    let key = row
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("ac-"))
        .context("invalid row name")?;
    let row_bytes = fs::read(row)?;
    assert_eq!(fs::read_to_string(&compile)?, key);
    assert!(!hit.try_exists()?);
    fs::remove_file(&compile)?;
    assert_eq!(cold(true, Some(7))?, plain);
    assert_eq!(fs::read_to_string(&hit)?, key);
    assert!(!compile.try_exists()?);
    fs::remove_file(&hit)?;

    fs::write(
        &leaf,
        "pub fn value() -> u32 { include!(\"/tmp/external.rs\") }\nfn spare() -> u32 { 1 }\n",
    )?;
    fs::write(&external, "7\n")?;
    let original = external.metadata()?;
    for value in [Some(7), Some(8), None] {
        match value {
            Some(8) => {
                fs::write(&external, "8\n")?;
                fs::File::open(&external)?.set_modified(original.modified()?)?;
                let m = external.metadata()?;
                assert_eq!(m.modified()?, original.modified()?);
                assert_eq!(m.len(), original.len());
                assert_eq!(m.permissions().mode(), original.permissions().mode());
            }
            None => fs::remove_file(&external)?,
            _ => (),
        }
        let reference = cold(false, value)?;
        let warm_reference = value
            .map(|_| observe_test(&t, false, value, true))
            .transpose()?;
        assert_eq!(cold(true, value)?, reference);
        if let Some(reference) = warm_reference {
            assert_eq!(observe_test(&t, true, value, true)?, reference);
        }
        assert!(
            !hit.try_exists()? && !compile.try_exists()?,
            "include entered cache path: {value:?}"
        );
        assert_eq!(t.ac()?, rows);
        assert_eq!(fs::read(row)?, row_bytes);
    }
    Ok(())
}

fn install_default_acl(path: &std::path::Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    // Linux UAPI posix_acl_xattr_header (version 2), then user::rwx,
    // group::---, other::---. No host acl utility or unmapped user ID.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm) in [(1u16, 7u16), (4, 0), (32, 0)] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(u32::MAX.to_le_bytes());
    }
    let dir = fs::File::open(path)?;
    if unsafe {
        libc::fsetxattr(
            dir.as_raw_fd(),
            c"system.posix_acl_default".as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error())
            .context("gate needs local POSIX default ACL support");
    }
    Ok(())
}

#[test]
#[ignore = "requires offline Linux ARM64 runner, verified pilot SDK, bubblewrap, local POSIX ACLs"]
fn serial_launcher_lock_job_overrides_and_acl_drift() -> Result<()> {
    let t = Trial::new()?;
    let root = t.root.path();
    fs::write(
        root.join("src/leaf/src/lib.rs"),
        "pub fn value() -> u32 { 7 }\nfn spare() -> u32 { 0 }\n",
    )?;
    fs::write(
        root.join("src/app/src/main.rs"),
        "fn main() { assert_eq!(leaf::value(), 7); }\n",
    )?;
    let hit = root.join("tmp/cache/last-hit");
    let compile = root.join("tmp/cache/last-compile");
    let target = root.join("target");
    let lease = fs::File::open(&target)?;
    lease.try_lock()?;
    let denied = t.run("build", true, false)?;
    assert!(String::from_utf8_lossy(&denied.stderr).contains("target lease"));
    assert!(fs::read_dir(&target)?.next().is_none());
    drop(lease);
    t.run("build", true, true)?;
    let plain = t.products()?;
    assert_eq!(t.ac()?.len(), 1);
    fs::remove_file(&compile)?;
    for jobs in [&["-j2"][..], &["--config", "build.jobs=2"][..]] {
        t.clean()?;
        let out = t.run_jobs("build", true, true, jobs)?;
        leaf_messages(&out, false)?;
        assert_eq!(t.products()?, plain);
        assert!(
            !hit.exists() && !compile.exists(),
            "raw Cargo bypass required regardless of CARGO_BUILD_JOBS"
        );
    }
    for dir in ["debug/deps", "debug"] {
        let setup = || -> Result<()> {
            t.clean()?;
            // Pre-create deps before attaching ACL to debug: exercise both
            // checks independently instead of accidentally inheriting both.
            fs::create_dir_all(target.join("debug/deps"))?;
            install_default_acl(&target.join(dir))
        };
        setup()?;
        t.run("build", false, true)?;
        let stock = t.products()?;
        if dir == "debug/deps" {
            assert!(
                stock.iter().any(|(name, (mode, _))| *mode != plain[name].0),
                "ACL did not alter a stock output mode"
            );
        }
        setup()?;
        t.run("build", true, true)?;
        assert_eq!(t.products()?, stock);
        assert!(
            !hit.exists() && !compile.exists(),
            "ACL drift should exec before lookup"
        );
        let rows = t.ac()?;
        assert_eq!(rows.len(), 1);
        fs::remove_file(&rows[0])?;
        setup()?;
        t.run("build", true, true)?;
        assert_eq!(t.products()?, stock);
        assert!(t.ac()?.is_empty(), "published under default ACL");
        t.clean()?;
        t.run("build", true, true)?;
        assert_eq!(t.ac()?.len(), 1);
        fs::remove_file(&compile)?;
    }
    Ok(())
}
