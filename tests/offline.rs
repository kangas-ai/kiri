#![cfg(feature = "offline-proof")]
//! Every invocation is a fresh process. Only the private disk CAS and AC persist.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};
#[path = "common/fixture.rs"]
mod fixture;

#[cfg(unix)]
#[path = "../src/local.rs"]
mod local;

/// Isolate the placement + installed-path digest step; not CAS or publication wall time.
#[cfg(unix)]
#[test]
#[ignore = "manual local export I/O comparison; no SDK or guest required"]
fn compare_program_placement() -> Result<()> {
    use cargo_kiri::Blob;
    use std::time::Instant;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let bytes = vec![0xa7; 32 << 20];
    let key = Blob::bytes(&bytes);
    for consume in [false, true, true, false, false, true] {
        let src = local::vacant(&root, "program")?;
        let dest = local::vacant(&root, "staging/program")?;
        fs::write(&src, &bytes)?;
        let mut io = local::Io::default();
        let start = Instant::now();
        local::place(&src, &dest, &key, consume, !consume, &mut io)?;
        io.transfer(&mut local::regular(&dest)?, None, &key)?;
        let elapsed = start.elapsed();
        eprintln!(
            "consume={consume} {elapsed:?} {}",
            serde_json::to_string(&io)?
        );
        assert_eq!(io.read_bytes, if consume { key.size } else { key.size * 2 });
        assert_eq!(io.moved_files, u64::from(consume));
        assert_eq!(io.written_bytes, io.streamed_copies * key.size);
        assert_eq!(src.exists(), !consume);
        if !consume {
            fs::remove_file(src)?;
        }
        fs::remove_file(dest)?;
    }
    Ok(())
}

fn trial(root: &Path, case: &str, role: &str, expected: &str) -> Result<Value> {
    run(root, case, role, expected, false)
}
fn run(root: &Path, case: &str, role: &str, expected: &str, listing: bool) -> Result<Value> {
    let input = tempfile::tempdir_in(root)?;
    let src = input.path().join("source");
    fixture::fixture(&src, case)?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-kiri"));
    cmd.current_dir("/")
        .stdin(Stdio::null())
        .env_clear()
        .env("KIRI_PROOF_CACHE", root.join("store"))
        .env("KIRI_PROOF_SOURCE", src)
        .env("KIRI_PROOF_ROLE", role)
        .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
        .args(["kiri", "test", "--kiri-units", "-p", "app", "--lib"]);
    if expected == "uncached-cargo" {
        cmd.arg("--kiri-control");
    }
    if listing {
        cmd.args(["--", "--list", "--format", "terse"]);
    }
    let result = cmd.output()?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    let last = stderr
        .lines()
        .rev()
        .find_map(|s| s.strip_prefix("KIRI "))
        .context("missing Kiri metrics")?;
    let stats: Value = serde_json::from_str(last)?;
    println!("{case} {role} {stats}");
    ensure!(stats["outcome"] == expected, "wrong cache outcome");
    let stdout = String::from_utf8_lossy(&result.stdout);
    if expected == "failed" {
        ensure!(
            result.status.code() == Some(1) && !stdout.contains("test sum ..."),
            "refusal executed a test"
        );
    } else if listing {
        ensure!(
            result.status.success()
                && stdout.lines().any(|s| s == "sum: test")
                && !stdout.contains("test sum ..."),
            "inventory replay executed the test"
        );
    } else if matches!(
        case,
        "fail" | "leaf" | "vendor-leaf" | "dynamic-leaf" | "macro-leaf"
    ) {
        ensure!(
            result.status.code() == Some(101) && stdout.contains("test sum ... FAILED"),
            "no fresh failure"
        );
    } else {
        ensure!(
            result.status.success() && stdout.contains("test sum ... ok"),
            "no fresh pass"
        );
    }
    if expected == "hit" {
        ensure!(
            stats["compiles"] == 0
                && stats["probes"] == 0
                && stats["unit_reads"] == 0
                && stats["launched"] == 1
                && stats["storage"]["lookup_attempts"] == 1
                && stats["storage"]["read_attempts"] == 2
                && stats["storage"]["object_reads"] == 2
                && stats["storage"]["cas_upload_bytes"] == 0,
            "hit was not a single final lookup, manifest and executable"
        );
        let payload = stats["payload_bytes"]
            .as_u64()
            .context("missing payload size")?;
        let manifest = stats["manifest_bytes"]
            .as_u64()
            .context("missing manifest size")?;
        ensure!(
            stats["storage"]["cas_download_bytes"] == manifest + payload
                && stats["storage"]["transfer_read_bytes"] == manifest + payload
                && stats["storage"]["transfer_write_bytes"] == payload,
            "unexpected local object I/O"
        );
        ensure!(
            stats["materialize_io"]["read_bytes"] == 0
                && stats["materialize_io"]["written_bytes"] == 0
                && stats["materialize_io"]["moved_files"] == 1,
            "single verified test executable should move, not copy"
        );
    }
    Ok(stats)
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn compiler_watch_preserves_cargos_hyphenated_binary_path() -> Result<()> {
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let src = tmp.path().join("source");
    let cache = tmp.path().join("store");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&cache)?;
    fs::create_dir_all(src.join("src"))?;
    fs::create_dir(src.join("tests"))?;
    fs::write(
        src.join("Cargo.toml"),
        "[package]\nname='probe-name'\nversion='0.1.0'\nedition='2021'\n",
    )?;
    fs::write(
        src.join("Cargo.lock"),
        "version = 3\n[[package]]\nname='probe-name'\nversion='0.1.0'\n",
    )?;
    fs::write(
        src.join("src/main.rs"),
        r#"fn main() { println!("hyphenated helper ran"); }"#,
    )?;
    // No runtime lookup: the harness must use the path Cargo supplied to rustc.
    fs::write(
        src.join("tests/path.rs"),
        r#"#[test] fn cargo_binary_path() {
        let helper = option_env!("CARGO_BIN_EXE_probe-name").expect("Cargo helper path missing at compile time");
        assert!(option_env!("KIRI_HOST_SENTINEL").is_none());
        let output = std::process::Command::new(helper).output().expect("launch probe-name");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"hyphenated helper ran\n");
    }"#,
    )?;
    for role in ["writer", "reader"] {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-kiri"))
            .current_dir("/")
            .env_clear()
            .env("KIRI_HOST_SENTINEL", "not-for-the-sdk")
            .env("KIRI_PROOF_SOURCE", &src)
            .env("KIRI_PROOF_ROLE", role)
            .env("KIRI_PROOF_CACHE", &cache)
            .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
            .args(["test", "--test", "path"])
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success() && stdout.lines().any(|s| s == "test cargo_binary_path ... ok"),
            "{role}: {stdout}\n{stderr}"
        );
        let stats: Value = serde_json::from_str(
            stderr
                .lines()
                .rev()
                .find_map(|s| s.strip_prefix("KIRI "))
                .context("missing Kiri metrics")?,
        )?;
        ensure!(stats["outcome"] == if role == "writer" { "published" } else { "hit" });
        if role == "reader" {
            ensure!(stats["compiles"] == 0 && stats["launched"] == 1);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn no_fail_fast_is_a_fresh_harness_policy() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let src = tmp.path().join("source");
    let store = tmp.path().join("store");
    fs::create_dir(&store)?;
    for dir in [tmp.path(), &store] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    fixture::fixture(&src, "fail")?;
    fs::create_dir(src.join("app/tests"))?;
    fs::write(src.join("app/tests/second.rs"), "#[test] fn second() {}")?;

    let run = |role: &str, extra: Option<&str>| -> Result<_> {
        Ok(Command::new(env!("CARGO_BIN_EXE_cargo-kiri"))
            .current_dir("/")
            .env_clear()
            .env("KIRI_PROOF_SOURCE", &src)
            .env("KIRI_PROOF_ROLE", role)
            .env("KIRI_PROOF_CACHE", &store)
            .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
            .args(["test", "-p", "app", "--tests"])
            .args(extra)
            .output()?)
    };
    let no_fast = Some("--no-fail-fast");
    let refused = |role: &str| -> Result<()> {
        let output = run(role, no_fast)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stats: Value = serde_json::from_str(
            stderr
                .lines()
                .rev()
                .find_map(|s| s.strip_prefix("KIRI "))
                .context("missing metrics")?,
        )?;
        ensure!(
            !output.status.success() && stats["outcome"] == "failed",
            "{stderr}"
        );
        ensure!(!String::from_utf8_lossy(&output.stdout).contains("test second ..."));
        Ok(())
    };
    refused("reader")?; // A miss still refuses admission.
    let mut manifest = None;
    for (role, extra, launches) in [
        ("writer", None, 1),
        ("reader", no_fast, 2),
        ("reader", None, 1),
    ] {
        let output = run(role, extra)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stats: Value = serde_json::from_str(
            stderr
                .lines()
                .rev()
                .find_map(|s| s.strip_prefix("KIRI "))
                .context("missing metrics")?,
        )?;
        ensure!(
            output.status.code() == Some(101) && stats["passed"] == false,
            "{stderr}"
        );
        ensure!(
            stats["launched"] == launches && stats["harnesses"] == 2,
            "{stats}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        ensure!(stdout.contains("test sum ... FAILED"), "{stdout}");
        ensure!(
            stdout.contains("test second ... ok") == extra.is_some(),
            "{stdout}"
        );
        manifest = Some(
            store.join(
                stats["manifest"]["hash"]
                    .as_str()
                    .context("missing manifest")?,
            ),
        );
        if role == "reader" {
            ensure!(
                stats["outcome"] == "hit" && stats["compiles"] == 0,
                "{stats}"
            );
        }
    }
    fs::remove_file(manifest.context("no published record")?)?;
    refused("reader")?; // A bad AC reference is not a harness verdict.
    fs::write(src.join("app/src/lib.rs"), "compile_error!(\"stop\");")?;
    refused("writer")?;
    fs::write(
        src.join("app/src/lib.rs"),
        "#[test] fn interrupted() { std::process::abort() }",
    )?;
    refused("writer")?; // A signalled harness must not admit the next harness.
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn no_run_exports_test_programs_on_publish_and_hit() -> Result<()> {
    check_no_run_handoff(env!("CARGO_BIN_EXE_cargo-kiri"))
}

#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn standalone_reader_refuses_partial_export() -> Result<()> {
    check_no_run_handoff(option_env!("CARGO_BIN_EXE_kiri").context("standalone binary not built")?)
}

fn check_no_run_handoff(client: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeSet, os::unix::fs::PermissionsExt, path::Component};

    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let root = tmp.path();
    let src = root.join("source");
    let store = root.join("store");
    for dir in [root, &store] {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    fixture::fixture(&src, "fail")?; // The app unit test would fail if launched.
    let ws = src.join("Cargo.toml");
    fs::write(
        &ws,
        fs::read_to_string(&ws)? + "default-members=[\"app\"]\n",
    )?;
    fs::create_dir(src.join("app/src/bin"))?;
    fs::write(src.join("app/src/bin/helper.rs"), "fn main() {}\n")?;
    fs::create_dir(src.join("app/tests"))?;
    let integration = src.join("app/tests/handoff.rs");
    fs::write(&integration, "#[test] fn never_run() { panic!() }\n")?;

    let run = |role: &str, dest: &Path| -> Result<_> {
        let output = Command::new(client)
            .current_dir("/")
            .env_clear()
            .env("KIRI_PROOF_SOURCE", &src)
            .env("KIRI_PROOF_ROLE", role)
            .env("KIRI_PROOF_CACHE", &store)
            .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
            .args(["test", "--no-run", "--tests", "--kiri-out"])
            .arg(dest)
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let line = stderr.lines().rev().find_map(|s| s.strip_prefix("KIRI "));
        let stats: Value =
            serde_json::from_str(line.with_context(|| format!("no metrics: {stderr}"))?)?;
        ensure!(
            !String::from_utf8_lossy(&output.stdout).contains("test result:"),
            "harness ran"
        );
        Ok((output.status, stats, stderr))
    };
    let mut published = None;
    for (role, outcome) in [("writer", "published"), ("reader", "hit")] {
        let dest = root.join(role);
        let (status, stats, stderr) = run(role, &dest)?;
        ensure!(status.success() && stats["outcome"] == outcome, "{stderr}");
        ensure!(
            stats["launched"] == 0 && stats.get("passed") == Some(&Value::Null),
            "{stats}"
        );
        if role == "reader" {
            ensure!(stats["compiles"] == 0, "reader compiled: {stats}");
        }
        let doc: Value = serde_json::from_slice(&fs::read(dest.join("inventory.json"))?)?;
        let rows = doc["meta"]["test_programs"]
            .as_array()
            .context("missing test_programs")?;
        let outputs = doc["manifest"]["outputs"]
            .as_object()
            .context("missing outputs")?;
        let mut identities = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for row in rows {
            let package = row["package_id"].as_str().context("package_id")?;
            ensure!(package.contains("app"), "unexpected package: {row}");
            let kind = row["kind"].as_array().context("kind")?;
            ensure!(kind.len() == 1, "unexpected kinds: {row}");
            let kind = kind[0].as_str().context("kind name")?;
            let name = row["name"].as_str().context("name")?;
            let test = row["test"].as_bool().context("test flag")?;
            ensure!(
                identities.insert((kind, name, test)),
                "duplicate identity: {row}"
            );
            let path = row["path"].as_str().context("program path")?;
            ensure!(
                path.starts_with("target/")
                    && Path::new(path)
                        .components()
                        .all(|c| matches!(c, Component::Normal(_))),
                "invalid path: {row}"
            );
            ensure!(paths.insert(path), "duplicate program path: {row}");
            let filename = Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .context("program filename")?;
            if test {
                ensure!(
                    filename.starts_with(&format!("{name}-")),
                    "wrong harness path: {row}"
                );
            } else {
                ensure!(filename == name, "wrong helper path: {row}");
            }
            let file = dest.join(path);
            let meta = file.symlink_metadata()?;
            ensure!(
                meta.is_file() && meta.permissions().mode() & 0o7777 == 0o755,
                "bad mode: {path}"
            );
            let bytes = fs::read(file)?;
            let blob = outputs.get(path).context("program not in manifest")?;
            ensure!(
                blob["size"] == bytes.len() as u64
                    && blob["hash"] == format!("{:x}", Sha256::digest(&bytes)),
                "bad digest or size: {path}"
            );
        }
        assert_eq!(
            identities,
            BTreeSet::from([
                ("lib", "app", true),
                ("test", "handoff", true),
                ("bin", "helper", true),
                ("bin", "helper", false)
            ])
        );
        if let Some(writer_doc) = published.as_ref() {
            assert_eq!(writer_doc, &doc, "reader inventory differs from writer");
        } else {
            published = Some(doc);
        }
    }

    // A hit followed by a missing blob must not become a clean build or
    // replace an existing verified export. Only mutate this test's private store.
    let inventory = published.context("writer inventory absent")?;
    let member = inventory["meta"]["test_programs"][0]["path"]
        .as_str()
        .context("missing test executable path")?;
    let digest = inventory["manifest"]["outputs"][member]["hash"]
        .as_str()
        .context("missing test executable digest")?;
    ensure!(digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()));
    let prior = root.join("reader").join(member);
    let blob = store.join(digest);
    let bytes = fs::read(&blob)?;
    fs::remove_file(&blob)?;
    let partial = root.join("partial");
    let (rc, report, _) = run("reader", &partial)?;
    ensure!(rc.code() == Some(1) && report["outcome"] == "failed");
    ensure!(
        report["reason"]
            .as_str()
            .context("missing refusal reason")?
            != "reader-cache-miss"
    );
    ensure!(!partial.try_exists()? && !blob.try_exists()? && fs::read(prior)? == bytes);
    fs::write(blob, bytes)?;
    let (rc, report, _) = run("reader", &partial)?;
    ensure!(rc.success() && report["outcome"] == "hit" && report["launched"] == 0);

    fs::write(
        integration,
        "compile_error!(\"broken integration target\");\n",
    )?;
    let dest = root.join("broken");
    let (status, _, stderr) = run("writer", &dest)?;
    ensure!(
        status.code() == Some(101) && stderr.contains("broken integration target"),
        "expected compiler diagnostic: {stderr}"
    );
    ensure!(!dest.try_exists()?, "failed build installed an output");
    let (status, miss, _) = run("reader", &dest)?;
    ensure!(
        !status.success() && miss["reason"] == "reader-cache-miss",
        "{miss}"
    );
    ensure!(!dest.try_exists()?, "reader installed a failed build");
    Ok(())
}

// libtest prints a summary starting with `test result:` as well as one line per verdict.
fn named_verdicts(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| line.starts_with("test ") && !line.starts_with("test result:"))
        .collect()
}

fn build_ids(stats: &Value) -> Result<(cargo_kiri::Blob, cargo_kiri::Blob)> {
    let read = |key: &str| -> Result<cargo_kiri::Blob> {
        let id: cargo_kiri::Blob =
            serde_json::from_value(stats[key].clone()).with_context(|| format!("invalid {key}"))?;
        id.validate()?;
        Ok(id)
    };
    Ok((read("recipe")?, read("manifest")?))
}

#[test]
fn configured_gate_evidence_rejects_extra_verdicts_and_missing_identities() -> Result<()> {
    let green = "test sum ... ok";
    let red = "test deliberate_failure ... FAILED";
    assert_eq!(
        named_verdicts(&format!("running 1 test\n{red}\n\ntest result: FAILED.")),
        [red]
    );
    for stdout in [
        format!("{green}\n{red}"),
        format!("{red}\n{red}"),
        String::new(),
    ] {
        assert_ne!(named_verdicts(&stdout), [red]);
    }
    let id = cargo_kiri::Blob::bytes(b"fixture");
    let valid = serde_json::json!({"recipe":id,"manifest":id});
    assert_eq!(build_ids(&valid)?, (id.clone(), id));
    for key in ["recipe", "manifest"] {
        let mut bad = valid.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(build_ids(&bad).is_err());
        bad[key] = Value::Null;
        assert!(build_ids(&bad).is_err());
        bad[key] = serde_json::json!({"hash":"not a digest","size":0});
        assert!(build_ids(&bad).is_err());
    }
    Ok(())
}

// Each arm snapshots the same configured checkout into fresh private scratch.
#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn configured_source_is_preserved_and_bound() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let src = tmp.path().join("source");
    let store = tmp.path().join("store");
    fs::create_dir(&store)?;
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700))?;
    fixture::fixture(&src, "base")?;
    fs::create_dir(src.join(".cargo"))?;
    let path = src.join(".cargo/config.toml");
    let text = "[target.'cfg(all(target_os = \"windows\", target_env = \"msvc\"))']\nrustflags=['--invalid']\n[target.x86_64-unknown-linux-musl]\nrustflags=['--invalid']\n";
    fs::write(&path, text)?;
    // The clean arm and the replayed harness must actually see the reviewed
    // file at its original path; hashing it and then omitting it is not parity.
    fs::write(src.join("app/src/lib.rs"), format!("#[test] fn sum() {{ assert_eq!(std::fs::read_to_string(\"/src/.cargo/config.toml\").unwrap(), {text:?}); }}\n#[test] fn deliberate_failure() {{ panic!() }}"))?;
    // Linux ELF ignores trailing data outside its loadable segments. This
    // changes the client's file digest without changing any executable code.
    let original = Path::new(env!("CARGO_BIN_EXE_cargo-kiri"));
    let repacked = tmp.path().join("cargo-kiri");
    let size = fs::copy(original, &repacked)?;
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(&repacked)?
        .write_all(b"Kiri offline qualification\n")?;
    assert!(repacked.metadata()?.len() > size);
    let invoke = |client: &Path, role: &str, control: bool, test: &str| -> Result<_> {
        let mut cmd = Command::new(client);
        cmd.env_clear()
            .env("KIRI_PROOF_SOURCE", &src)
            .env("KIRI_PROOF_CACHE", &store)
            .env("KIRI_PROOF_ROLE", role)
            .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
            .args([
                "test",
                "-p",
                "app",
                "--lib",
                "--target",
                "aarch64-unknown-linux-gnu",
            ]);
        if control {
            cmd.arg("--kiri-control");
        }
        let out = cmd.args(["--", "--exact", test]).output()?;
        let log = String::from_utf8(out.stderr)?;
        let stats: Value = serde_json::from_str(
            log.lines()
                .rev()
                .find_map(|s| s.strip_prefix("KIRI "))
                .context("missing metrics")?,
        )?;
        Ok((out.status.code(), String::from_utf8(out.stdout)?, stats))
    };
    let (code, stdout, control) = invoke(original, "writer", true, "sum")?;
    let green = "test sum ... ok";
    assert_eq!(code, Some(0), "{control}");
    assert_eq!(named_verdicts(&stdout), [green]);
    assert_eq!(control["outcome"], "uncached-cargo");
    let (code, stdout, seed) = invoke(original, "writer", false, "sum")?;
    assert_eq!(code, Some(0), "{seed}");
    assert_eq!(named_verdicts(&stdout), [green]);
    assert_eq!(seed["outcome"], "published");
    let seed_ids = build_ids(&seed)?;
    for (role, test, expected_code, verdict) in [
        // Same role and arguments as the seed; only the client bytes differ.
        ("writer", "sum", 0, green),
        // The reader sees the configured file and freshly runs only the requested test.
        ("reader", "sum", 0, green),
        (
            "reader",
            "deliberate_failure",
            101,
            "test deliberate_failure ... FAILED",
        ),
    ] {
        let (code, stdout, replay) = invoke(&repacked, role, false, test)?;
        assert_eq!(code, Some(expected_code), "{replay}");
        assert_eq!(named_verdicts(&stdout), [verdict]);
        assert_eq!(replay["outcome"], "hit");
        assert_eq!(build_ids(&replay)?, seed_ids);
        assert_eq!(replay["compiles"], 0);
        assert_eq!(replay["launched"], 1);
    }
    fs::write(&path, format!("{text}# byte change\n"))?;
    let (code, stdout, stats) = invoke(&repacked, "reader", false, "sum")?;
    assert!(code == Some(1) && named_verdicts(&stdout).is_empty() && stats["outcome"] == "failed");
    assert_eq!(stats["reason"], "reader-cache-miss");
    fs::write(path, "[target.aarch64-unknown-linux-gnu]\nrustflags=[]\n")?;
    let (code, stdout, stats) = invoke(&repacked, "writer", false, "sum")?;
    assert!(code == Some(1) && named_verdicts(&stdout).is_empty() && stats["outcome"] == "failed");
    assert_eq!(stats["reason"], "unsupported root Cargo config");
    Ok(())
}

// Separate processes, real workspace recipe and disk counters. The only authority for
// the expected document remains AC/CAS, even when the payload is already present.
#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn warm_output_workspace_and_fresh_failed_verdict() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let root = tmp.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    let store = root.join("store");
    fs::create_dir(&store)?;
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700))?;
    let src = root.join("source");
    fixture::fixture(&src, "base")?;
    let run = |role: &str, args: &[&str], code: i32| -> Result<Value> {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-kiri"))
            .current_dir("/")
            .env_clear()
            .env("KIRI_PROOF_SOURCE", &src)
            .env("KIRI_PROOF_ROLE", role)
            .env("KIRI_PROOF_CACHE", &store)
            .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
            .args(args)
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let metrics = stderr
            .lines()
            .rev()
            .find_map(|s| s.strip_prefix("KIRI "))
            .context("missing metrics")?;
        println!("{role} {metrics}");
        ensure!(
            output.status.code() == Some(code),
            "unexpected exit: {metrics}"
        );
        if code == 101 {
            ensure!(
                String::from_utf8_lossy(&output.stdout).contains("test sum ... FAILED"),
                "not a fresh failure"
            );
        }
        Ok(serde_json::from_str(metrics)?)
    };
    let dest = root.join("retained");
    let d = dest.to_str().unwrap();
    let cold = run(
        "writer",
        &["build", "--workspace", "--kiri-retain-out", d],
        0,
    )?;
    let token = cold["retain_receipt"].as_str().context("missing receipt")?;
    let reuse = ["build", "--workspace", "--kiri-reuse-out", d, token];
    let hit = run("reader", &reuse, 0)?;
    let n = hit["payload_bytes"].as_u64().unwrap();
    ensure!(
        n > 0
            && hit["recipe"] == cold["recipe"]
            && hit["manifest"] == cold["manifest"]
            && hit["outcome"] == "hit"
            && hit["compiles"] == 0
            && hit["requested_bytes"] == 0
            && hit["warm_io"]["cas_payload_bytes_avoided"] == n
            && hit["warm_io"]["payload_verified_bytes"].as_u64().unwrap() >= n
            && hit["warm_io"]["payload_verified_bytes"] == hit["warm_io"]["io"]["read_bytes"]
            && hit["warm_io"]["inventory_verified_bytes"] == hit["manifest_bytes"]
            && hit["warm_io"]["io"]["written_bytes"] == 0
            && hit["warm_io"]["io"]["cloned_files"] == 0
            && hit["export_io"].is_null()
            && hit["storage"]["lookup_attempts"] == 1
            && hit["storage"]["object_reads"] == 1
            && hit["storage"]["cas_download_bytes"] == hit["manifest_bytes"]
            && hit["storage"]["cas_upload_bytes"] == 0,
        "misreported warm I/O"
    );
    run("reader", &["build", "--workspace", "--kiri-out", d], 1)?; // ordinary export never replaces
    run(
        "reader",
        &["build", "--workspace", "--kiri-retain-out", d],
        1,
    )?;
    let foreign = root.join("ordinary");
    let f = foreign.to_str().unwrap();
    run("reader", &["build", "--workspace", "--kiri-out", f], 0)?;
    run(
        "reader",
        &["build", "--workspace", "--kiri-reuse-out", f, token],
        1,
    )?;

    let doc: Value = serde_json::from_slice(&fs::read(dest.join("inventory.json"))?)?;
    let name = doc["manifest"]["outputs"]
        .as_object()
        .unwrap()
        .keys()
        .find(|k| k.starts_with("target/"))
        .unwrap();
    let p = dest.join(name);
    let original = fs::read(&p)?;
    let mode = p.metadata()?.permissions();
    let mtime = p.metadata()?.modified()?;
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600))?;
    let mut changed = original.clone();
    changed[0] ^= 1;
    fs::write(&p, changed)?;
    fs::File::open(&p)?.set_modified(mtime)?;
    fs::set_permissions(&p, mode.clone())?;
    run("reader", &reuse, 1)?; // same length, mode, mtime and inode
    fs::remove_file(&p)?;
    run("reader", &reuse, 1)?; // missing one member of a formerly complete tree
    fs::write(&p, &original[..1])?;
    fs::set_permissions(&p, mode.clone())?;
    run("reader", &reuse, 1)?;
    fs::remove_file(&p)?;
    symlink(foreign.join(name), &p)?;
    run("reader", &reuse, 1)?;
    fs::remove_file(&p)?;
    fs::write(&p, original)?;
    fs::set_permissions(&p, mode)?;
    fs::write(dest.join("extra"), b"not inventoried")?;
    run("reader", &reuse, 1)?;
    fs::remove_file(dest.join("extra"))?;
    run("reader", &reuse, 0)?;

    fs::remove_dir_all(&src)?;
    fixture::fixture(&src, "fail")?;
    let miss = run("reader", &reuse, 1)?;
    ensure!(
        miss["reason"] == "reader-cache-miss",
        "reader reused on recipe miss"
    );
    let other = root.join("edited");
    let edited = run(
        "writer",
        &[
            "build",
            "--workspace",
            "--kiri-out",
            other.to_str().unwrap(),
        ],
        0,
    )?;
    ensure!(edited["recipe"] != cold["recipe"], "edit not observed");
    run("reader", &reuse, 1)?; // even a valid AC hit for a different recipe isn't this receipt
    let test = root.join("retained-failure");
    let test = test.to_str().unwrap();
    let failed = run(
        "writer",
        &["test", "-p", "app", "--lib", "--kiri-retain-out", test],
        101,
    )?;
    let fresh = run(
        "reader",
        &[
            "test",
            "-p",
            "app",
            "--lib",
            "--kiri-reuse-out",
            test,
            failed["retain_receipt"].as_str().unwrap(),
        ],
        101,
    )?;
    ensure!(
        fresh["launched"] == 1
            && fresh["passed"] == false
            && fresh["compiles"] == 0
            && fresh["storage"]["object_reads"] == 1
            && fresh["warm_io"]["payload_verified_bytes"] == fresh["payload_bytes"],
        "test verdict not fresh"
    );
    Ok(())
}

#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn app_only_edit_reuses_both_libraries() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let root = tmp.path();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root.join("store"))?;
    let base = trial(root, "base", "writer", "published")?;
    // Only app/src/lib.rs changes: expect 8 instead of 7. A stale test would pass.
    let control = trial(root, "fail", "writer", "uncached-cargo")?;
    ensure!(control["compiles"] == 3, "unexpected fresh Cargo baseline");
    let miss = trial(root, "fail", "reader", "failed")?;
    ensure!(miss["reason"] == "reader-cache-miss", "not a cache miss");
    let edited = trial(root, "fail", "writer", "published")?;
    ensure!(
        edited["recipe"] != base["recipe"]
            && edited["manifest"] != base["manifest"]
            && edited["compiles"] == 1
            && edited["unit_reads"] == 2
            && edited["launched"] == 1,
        "expected one application compilation and two reused libraries"
    );
    let hit = trial(root, "fail", "reader", "hit")?;
    ensure!(
        hit["manifest"] == edited["manifest"],
        "wrong edited program"
    );
    ensure!(
        trial(root, "base", "reader", "hit")?["manifest"] == base["manifest"],
        "original revision lost after edit"
    );
    Ok(())
}

#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn cold_hit_leaf_failure_and_integrity() -> Result<()> {
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let root = tmp.path();
    let store = root.join("store");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&store)?;
    trial(root, "base", "writer", "uncached-cargo")?;
    trial(root, "base", "reader", "failed")?;
    let cold = trial(root, "base", "writer", "published")?;
    ensure!(
        cold["compiles"].as_u64().unwrap() >= 3,
        "missing cold rustc evidence"
    );
    let hit = trial(root, "base", "reader", "hit")?;
    ensure!(
        cold["manifest"] == hit["manifest"] && cold["recipe"] == hit["recipe"],
        "different keys"
    );
    let manifest = store.join(hit["manifest"]["hash"].as_str().unwrap());
    let bytes = fs::read(&manifest)?;
    let doc: Value = serde_json::from_slice(&bytes)?;
    let path = doc["meta"]["launch"][0]["args"][0]
        .as_str()
        .context("missing executable")?;
    let payload = store.join(
        doc["manifest"]["outputs"][&path[1..]]["hash"]
            .as_str()
            .unwrap(),
    );
    // A completely separate cache containing just the final AC row, metadata
    // and executable. Not even the graph blueprint survives this transfer.
    let pruned = tempfile::tempdir_in(root)?;
    let only = pruned.path().join("store");
    fs::DirBuilder::new().mode(0o700).create(&only)?;
    let ac = store.join(format!("ac-{}", hit["recipe"]["hash"].as_str().unwrap()));
    for from in [&ac, &manifest, &payload] {
        fs::copy(from, only.join(from.file_name().unwrap()))?;
    }
    ensure!(
        fs::read_dir(&store)?.count() > 3 && fs::read_dir(&only)?.count() == 3,
        "not pruned"
    );
    let inventory = run(pruned.path(), "base", "reader", "hit", true)?;
    let final_only = trial(pruned.path(), "base", "reader", "hit")?;
    ensure!(
        inventory["inventory"] == final_only["inventory"]
            && inventory["recipe"] == final_only["recipe"],
        "listing used a distinct Cargo compilation"
    );
    ensure!(
        final_only["manifest"] == cold["manifest"],
        "different final artifact"
    );
    trial(root, "leaf", "writer", "uncached-cargo")?;
    trial(root, "leaf", "reader", "failed")?;
    let leaf = trial(root, "leaf", "writer", "published")?;
    ensure!(
        leaf["compiles"] == 2 && leaf["unit_reads"] == 1 && leaf["recipe"] != cold["recipe"],
        "leaf should rebuild itself and parent, fetching only the right library"
    );
    trial(root, "leaf", "reader", "hit")?;
    trial(root, "sibling", "reader", "failed")?;
    let fail = trial(root, "fail", "writer", "published")?;
    ensure!(
        fail["manifest"] == trial(root, "fail", "reader", "hit")?["manifest"],
        "failure identity mismatch"
    );
    let mut executable = fs::read(&payload)?;
    fs::remove_file(&payload)?;
    trial(root, "base", "reader", "failed")?;
    executable[0] ^= 1;
    fs::write(&payload, &executable)?;
    trial(root, "base", "reader", "failed")?;
    executable[0] ^= 1;
    fs::write(&payload, &executable)?;
    fs::remove_file(&manifest)?;
    trial(root, "base", "reader", "failed")?;
    let mut corrupt = bytes.clone();
    corrupt[0] ^= 1;
    fs::write(&manifest, corrupt)?;
    trial(root, "base", "reader", "failed")?;
    fs::write(&manifest, bytes)?;
    trial(root, "base", "reader", "hit")?;
    Ok(())
}

#[test]
#[ignore = "requires verified mounted ARM64 SDK with vendored itoa 1.0.19"]
fn locked_vendor_and_dynamic_boundaries() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    for (base, leaf, missing, dynamic) in [
        ("vendor-base", "vendor-leaf", "vendor-missing", false),
        ("dynamic-base", "dynamic-leaf", "dynamic-missing", true),
        ("macro-base", "macro-leaf", "macro-missing", true),
    ] {
        let tmp = tempfile::tempdir_in("/var/tmp")?;
        let root = tmp.path();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join("store"))?;
        let control = trial(root, base, "writer", "uncached-cargo")?;
        let cold = trial(root, base, "writer", "published")?;
        ensure!(
            cold["cargo_boundary"] == dynamic && cold["inventory"] == control["inventory"],
            "wrong capture boundary or Cargo inventory"
        );
        let hit = trial(root, base, "reader", "hit")?;
        ensure!(
            hit["manifest"] == cold["manifest"],
            "different base artifact"
        );
        let changed = trial(root, leaf, "writer", "uncached-cargo")?;
        ensure!(
            trial(root, leaf, "reader", "failed")?["reason"] == "reader-cache-miss",
            "changed input must miss, not fail setup"
        );
        let edit = trial(root, leaf, "writer", "published")?;
        ensure!(
            edit["recipe"] != cold["recipe"]
                && edit["manifest"] != cold["manifest"]
                && edit["inventory"] == changed["inventory"]
                && edit["cargo_boundary"] == dynamic,
            "stale artifact or wrong changed inventory"
        );
        if dynamic {
            ensure!(
                edit["unit_reads"] == 0 && edit["storage"]["lookup_attempts"] == 2,
                "dynamic build must not consume unit actions"
            );
        } else {
            ensure!(
                cold["compiles"] == 8 && edit["compiles"] == 2 && edit["unit_reads"] == 2,
                "expected four capture + four replay, then rebuild left and app only"
            );
            trial(root, "vendor-bad-lock", "reader", "failed")?;
            trial(root, "vendor-bad-lock", "writer", "failed")?;
        }
        let hit = trial(root, leaf, "reader", "hit")?;
        ensure!(
            edit["manifest"] == hit["manifest"],
            "different changed artifact"
        );
        ensure!(
            trial(root, missing, "reader", "failed")?["reason"] == "reader-cache-miss",
            "missing input must invalidate the result"
        );
        trial(root, missing, "writer", "failed")?;
        trial(root, base, "reader", "hit")?;
    }
    Ok(())
}

#[test]
#[ignore = "requires isolated Linux ARM64 runner with the verified pilot SDK mounted"]
fn ordinary_workspace_build_reuses_parent_leaves() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let tmp = tempfile::tempdir_in("/var/tmp")?;
    let root = tmp.path();
    let src = root.join("source");
    fixture::fixture(&src, "base")?;
    // Force a single first producer without changing Cargo's job count. The
    // right library is required by left; it does not have a libtest target.
    let right = src.join("right/Cargo.toml");
    fs::write(
        &right,
        fs::read_to_string(&right)? + "\n[lib]\ntest=false\n",
    )?;
    let left = src.join("left/Cargo.toml");
    fs::write(
        &left,
        fs::read_to_string(&left)? + "right={path='../right'}\n",
    )?;
    let lock = src.join("Cargo.lock");
    fs::write(
        &lock,
        fs::read_to_string(&lock)?.replace(
            "name = \"left\"\nversion = \"0.1.0\"",
            "name = \"left\"\nversion = \"0.1.0\"\ndependencies = [\"right\"]",
        ),
    )?;
    let manifest = src.join("Cargo.toml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)? + "\n[profile.smol]\ninherits='dev'\ncodegen-units=1\n",
    )?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root.join("store"))?;
    let build = |name: &str, control: bool| -> Result<(Value, Value)> {
        let dest = root.join(name);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-kiri"));
        cmd.env_clear()
            .env("KIRI_PROOF_SOURCE", &src)
            .env("KIRI_PROOF_CACHE", root.join("store"))
            .env("KIRI_PROOF_ROLE", "writer")
            .env("KIRI_PROOF_SDK", std::env::var("KIRI_PROOF_SDK")?)
            .args([
                "build",
                "--workspace",
                "--tests",
                "--profile",
                "smol",
                "--kiri-out",
            ])
            .arg(&dest);
        if control {
            cmd.arg("--kiri-control");
        }
        let output = cmd.output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(output.status.success(), "{stderr}");
        let stats = serde_json::from_str(
            stderr
                .lines()
                .rev()
                .find_map(|s| s.strip_prefix("KIRI "))
                .context("metrics")?,
        )?;
        let doc = serde_json::from_slice(&fs::read(dest.join("inventory.json"))?)?;
        Ok((stats, doc))
    };
    build("parent", false)?;
    let app = src.join("app/src/lib.rs");
    fs::write(
        &app,
        "// edited app\n".to_owned() + &fs::read_to_string(&app)?,
    )?;
    #[path = "common/libtest.rs"]
    mod libtest;
    for (name, hits, verdict) in [("comment", 1, "ok"), ("leaf", 0, "FAILED")] {
        if name == "leaf" {
            fs::write(src.join("right/src/lib.rs"), fixture::left_source(6))?;
        }
        let control_name = format!("oracle-{name}");
        let (fresh, oracle) = build(&control_name, true)?;
        let (edited, doc) = build(name, false)?;
        for field in ["build_targets", "diagnostics", "executable", "inventory"] {
            assert_eq!(doc["meta"][field], oracle["meta"][field]);
        }
        let payloads = |d: &Value| {
            let mut rows = d["manifest"]["outputs"].as_object().unwrap().clone();
            // Inventory includes statistics for deliberately unexported Cargo files.
            rows.remove("kiri.inventory");
            rows
        };
        assert_eq!(payloads(&doc), payloads(&oracle));
        assert_eq!(edited["outcome"], "published");
        assert_eq!(edited["leaf_hits"], hits);
        assert_eq!(
            edited["compiles"].as_u64().unwrap() + hits,
            fresh["compiles"].as_u64().unwrap()
        );
        println!("{name}: fresh={fresh} parent-seeded={edited}");
        for (export, d) in [(name, &doc), (control_name.as_str(), &oracle)] {
            let mut executed = 0;
            let mut programs = 0;
            for row in d["meta"]["build_targets"].as_array().context("targets")? {
                if row["profile"]["test"] != true {
                    continue;
                }
                let exe = row["exe"]
                    .as_str()
                    .context("test executable")?
                    .strip_prefix("/target/")
                    .context("workspace executable")?;
                let output = Command::new(root.join(export).join("target").join(exe))
                    .env_clear()
                    .current_dir(&src)
                    .args(["--test-threads", "1"])
                    .output()?;
                let stdout = std::str::from_utf8(&output.stdout)?;
                let rows = libtest::verdicts(stdout)?;
                if row["name"] == "app" {
                    assert_eq!(rows, [("sum", verdict)]);
                    assert_eq!(
                        output.status.code(),
                        Some(if verdict == "ok" { 0 } else { 101 })
                    );
                    executed += rows.len();
                } else {
                    assert!(rows.is_empty() && output.status.success());
                }
                programs += 1;
            }
            assert_eq!((programs, executed), (2, 1));
        }
    }
    Ok(())
}
