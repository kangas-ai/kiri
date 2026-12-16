//! Offline consumer for one trusted, immutable fixture export. No RE client.
use super::fixture;
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
};

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Link {
    action: Blob,
    operation_name_sha256: String,
    slot: String,
    output: Blob,
    mode: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    link: Link,
    inventory: Blob,
    client_ac: String,
    execute_calls: u32,
    server_cached_result: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    link: Link,
    starts: u32,
    successful_finishes: u32,
}

// A zero-test exact filter succeeds. A compiler failure can also exit 101.
// Neither is the deliberately failing `app --lib` test in the `fail` fixture.
fn named_failure(output: Output) -> Result<()> {
    let stdout = std::str::from_utf8(&output.stdout)?;
    let named: Vec<_> = stdout
        .lines()
        .filter(|s| s.starts_with("test ") && s.contains(" ... "))
        .collect();
    let summaries: Vec<_> = stdout
        .lines()
        .filter(|s| s.starts_with("test result:"))
        .collect();
    ensure!(
        output.status.code() == Some(101)
            && named == ["test sum ... FAILED"]
            && matches!(summaries.as_slice(), [s] if s.starts_with("test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out;")),
        "expected exactly the named failing test sum (exit 101)"
    );
    Ok(())
}

fn plain_cargo(root: &Path) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root).env_clear();
    for key in ["PATH", "HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("CARGO_HOME", root.join("cargo-home")).args([
        "test",
        "--locked",
        "--offline",
        "--color",
        "never",
        "-p",
        "app",
        "--lib",
    ]);
    cmd
}

pub(super) fn compare(scope: &str, export: &Path, install: &Path, worker: &Path) -> Result<Value> {
    ensure!(scope == "local-comparison", "only local-comparison is supported: supplied records cannot prove independent worker execution");
    let install: Install = serde_json::from_slice(&fs::read(install)?)?;
    let worker: Worker = serde_json::from_slice(&fs::read(worker)?)?;
    let link = &install.link;
    link.action.validate()?;
    ensure!(
        link.action.size > 0
            && link.operation_name_sha256.len() == 64
            && link
                .operation_name_sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "invalid action/operation identity"
    );
    ensure!(
        matches!(install.client_ac.as_str(), "miss" | "bypassed")
            && install.execute_calls == 1
            && !install.server_cached_result,
        "not one uncached Execute"
    );
    ensure!(
        worker.starts == 1 && worker.successful_finishes == 1 && worker.link == *link,
        "worker link mismatch"
    );
    let export = export.canonicalize()?;
    let bytes = fs::read(export.join("inventory.json"))?;
    ensure!(
        Blob::bytes(&bytes) == install.inventory,
        "stale install inventory"
    );
    let doc: Value = serde_json::from_slice(&bytes)?;
    safe(&link.slot)?;
    ensure!(link.slot.starts_with("target/"), "not a target slot");
    let slot = format!("/{}", link.slot);
    let targets = doc["meta"]["build_targets"]
        .as_array()
        .context("missing Cargo targets")?;
    let matches: Vec<_> = targets.iter().filter(|t| t["exe"] == slot).collect();
    ensure!(
        matches!(matches.as_slice(), [t] if t["manifest"] == "/src/app/Cargo.toml" && t["name"] == "app" && t["kind"] == json!(["lib"]) && t["profile"]["test"] == true && t["files"].as_array().is_some_and(|a| a.contains(&json!(slot)))),
        "not the fixture Cargo test executable"
    );
    ensure!(
        doc["meta"]["executable"]
            .as_array()
            .is_some_and(|a| a.contains(&json!(link.slot)))
            && doc["manifest"]["outputs"][&link.slot] == json!(link.output),
        "wrong exported artifact"
    );
    let exe = export.join(&link.slot);
    let meta = exe.symlink_metadata()?;
    ensure!(
        exe.canonicalize()? == exe
            && meta.is_file()
            && link.mode == 0o755
            && meta.permissions().mode() & 0o7777 == link.mode,
        "wrong installed executable path/mode"
    );
    ensure!(
        Blob::read(fs::File::open(&exe)?)? == link.output,
        "wrong installed executable digest"
    );

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("control");
    fixture(&root, "fail")?;
    let args = ["--exact", "sum", "--test-threads=1", "--color=never"];
    named_failure(plain_cargo(&root).arg("--").args(args).output()?)
        .context("plain Cargo control")?;
    named_failure(
        Command::new(exe)
            .env_clear()
            .current_dir(tmp.path())
            .stdin(Stdio::null())
            .args(args)
            .output()?,
    )
    .context("fresh installed harness")?;
    Ok(
        json!({"scope":"local-comparison", "worker_execution_verified":false,
              "case":"sum", "plain_exit":101, "installed_exit":101, "test_count":1,
              "output":link.output}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_workspace_link_records_real_local_harness() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?.join("producer");
        fixture(&root, "fail")?;
        let build = plain_cargo(&root)
            .args(["--no-run", "--message-format=json"])
            .output()?;
        ensure!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let exe = std::str::from_utf8(&build.stdout)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .find_map(|r| r["executable"].as_str().map(str::to_owned))
            .context("no harness")?;
        let zero = Command::new(&exe).args(["--exact", "absent"]).output()?;
        assert!(zero.status.success());
        assert!(named_failure(zero).is_err());

        let slot = Path::new(&exe).strip_prefix(&root)?.to_str().unwrap();
        let artifact = Blob::read(fs::File::open(&exe)?)?;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        let inventory = serde_json::to_vec(
            &json!({"manifest":{"outputs":{(slot):artifact}}, "meta":{"executable":[slot], "build_targets":[{"exe":format!("/{slot}"), "name":"app", "manifest":"/src/app/Cargo.toml", "kind":["lib"], "profile":{"test":true}, "files":[format!("/{slot}")]}]}}),
        )?;
        fs::write(root.join("inventory.json"), &inventory)?;
        let link = json!({"slot":slot,"output":artifact,"mode":0o755,"action":Blob::bytes(b"synthetic action"),"operation_name_sha256":Blob::bytes(b"synthetic operation").hash});
        let install = json!({"link":link,"inventory":Blob::bytes(&inventory),"client_ac":"miss","execute_calls":1,"server_cached_result":false});
        let worker = json!({"link":link,"starts":1,"successful_finishes":1});
        let attempt = |scope: &str, client: &Value, server: &Value| {
            let i = tmp.path().join("install.json");
            let w = tmp.path().join("worker.json");
            fs::write(&i, serde_json::to_vec(client)?)?;
            fs::write(&w, serde_json::to_vec(server)?)?;
            compare(scope, &root, &i, &w)
        };
        assert!(attempt("worker-proof", &install, &worker)
            .unwrap_err()
            .to_string()
            .contains("cannot prove independent worker execution"));
        let comparison = attempt("local-comparison", &install, &worker)?;
        assert_eq!(comparison["worker_execution_verified"], false);
        assert_eq!(comparison["scope"], "local-comparison");
        for (field, value) in [
            ("server_cached_result", json!(true)),
            ("client_ac", json!("hit")),
            ("execute_calls", json!(0)),
        ] {
            let mut cached = install.clone();
            cached[field] = value;
            assert!(attempt("local-comparison", &cached, &worker)
                .unwrap_err()
                .to_string()
                .contains("uncached Execute"));
        }
        let mut unrelated = worker.clone();
        unrelated["link"]["action"] = json!(Blob::bytes(b"other"));
        assert!(attempt("local-comparison", &install, &unrelated)
            .unwrap_err()
            .to_string()
            .contains("worker link mismatch"));
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o644))?;
        assert!(attempt("local-comparison", &install, &worker)
            .unwrap_err()
            .to_string()
            .contains("path/mode"));
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        fs::write(&exe, b"other artifact")?;
        assert!(attempt("local-comparison", &install, &worker)
            .unwrap_err()
            .to_string()
            .contains("executable digest"));
        Ok(())
    }
}
