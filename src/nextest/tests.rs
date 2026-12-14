use super::*;
use crate::cargo::TestProgram;
use serde_json::json;

fn fixture() -> (Value, Vec<TestProgram>) {
    let id = "path+file:///src#pkg@0.1.0";
    let metadata = json!({"version":1,"workspace_root":"/src","target_directory":"/target",
        "resolve":{"nodes":[{"id":id}]},"workspace_members":[id],"packages":[{"id":id,"name":"pkg",
        "manifest_path":"/src/Cargo.toml","targets":[{"kind":["test"],"crate_types":["bin"],"name":"smoke"}]}]});
    let rows = vec![TestProgram {
        package_id: id.into(),
        name: "smoke".into(),
        kind: vec!["test".into()],
        path: "target/debug/deps/smoke-1234567890abcdef".into(),
        test: true,
    }];
    (metadata, rows)
}

#[test]
fn exact_package_target_and_path_binding() {
    let (meta, mut rows) = fixture();
    assert!(summary(&meta, &rows).is_ok());
    rows[0].path = "target/debug/deps/other-1234567890abcdef".into();
    assert!(summary(&meta, &rows).is_err());
    let (mut meta, rows) = fixture();
    meta["packages"][0]["targets"][0]["name"] = json!("other");
    assert!(summary(&meta, &rows).is_err());
    let (mut meta, rows) = fixture();
    meta["workspace_members"] = json!([]);
    assert!(summary(&meta, &rows).is_err());
}

#[test]
fn reject_executable_borrowed_from_another_cargo_message() {
    let (meta, _) = fixture();
    let mut record = json!({"package_id":meta["packages"][0]["id"],"manifest_path":"/src/Cargo.toml",
        "target":meta["packages"][0]["targets"][0], "executable":"/target/a", "filenames":["/target/b"]});
    assert!(check_artifact(&meta, &record).is_err());
    record["filenames"] = json!(["/target/a"]);
    assert!(check_artifact(&meta, &record).is_ok());
    record["manifest_path"] = json!("/src/other/Cargo.toml");
    assert!(check_artifact(&meta, &record).is_err());
}

#[test]
fn reject_ambiguous_binary_and_build_script_closure() {
    let (mut meta, mut rows) = fixture();
    rows.push(rows[0].clone());
    assert!(summary(&meta, &rows).is_err());
    rows.pop();
    meta["packages"][0]["targets"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":["custom-build"],"name":"build-script-build"}));
    assert!(summary(&meta, &rows).is_err());
}

#[test]
fn missing_or_replaced_executable_cannot_publish_metadata() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (meta, rows) = fixture();
    let tmp = tempfile::tempdir()?;
    let work = tmp.path().canonicalize()?;
    let path = work.join(&rows[0].path);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, b"original")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    let built = crate::Built {
        files: BTreeSet::from([rows[0].path.clone()]),
        test_programs: rows,
        nextest_workspace: Some(meta),
        ..Default::default()
    };
    let key = Blob::bytes(b"test");
    let doc = crate::make_document(&work, built, key.clone(), key)?;
    let dest = work.join("export");
    fs::remove_file(&path)?;
    assert!(crate::export(&work, &dest, &doc).is_err() && !dest.exists());
    fs::write(&path, b"replaced")?;
    assert!(crate::export(&work, &dest, &doc).is_err() && !dest.exists());
    Ok(())
}

#[test]
fn nextest_recipe_rejects_non_native_and_runtime_options() {
    let parse = |s: &str| Request::parse(s.split_whitespace().map(str::to_owned).collect());
    let base = "test --workspace --tests --no-run --kiri-out /fresh";
    let req = parse(&format!("{base} --kiri-nextest")).unwrap();
    assert_ne!(
        Blob::of(&req).unwrap(),
        Blob::of(&parse(base).unwrap()).unwrap()
    );
    for suffix in [
        "--kiri-control",
        "--release",
        "--target aarch64-unknown-linux-gnu",
        "--kiri-units",
        "-- --ignored",
    ] {
        assert!(parse(&format!("{base} --kiri-nextest {suffix}")).is_err());
    }
}
