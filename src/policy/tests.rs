use super::*;
use std::os::unix::fs::symlink;

#[tokio::test]
async fn bounded_directory_link_is_not_a_copy() -> Result<()> {
    let source = tempfile::tempdir()?;
    let p = Policy {
        source: source.path().into(),
        epoch: 12345,
        jobs: 1,
        role: "writer".into(),
        scope: String::new(),
        sdk_sha256: String::new(),
        commit: String::new(),
        commit_env: None,
        comparison: None,
        test_cache: None,
        generated_dirs: vec![],
        #[cfg(not(feature = "offline-proof"))]
        endpoint: String::new(),
        #[cfg(not(feature = "offline-proof"))]
        domain: String::new(),
    };
    let req = crate::cargo::Request::parse(vec!["check".into()])?;
    let root = source.path();
    for name in ["Cargo.toml", "Cargo.lock"] {
        fs::write(root.join(name), "")?;
    }
    fs::create_dir_all(root.join("pkg/brew"))?;
    fs::create_dir_all(root.join("pkg/other"))?;
    let link = root.join("HomebrewFormula");
    let contents = root.join("pkg/brew/file");
    fs::write(&contents, "one")?;
    symlink("pkg/brew", &link)?;
    let work = tempfile::tempdir()?;
    let first = snapshot(&p, work.path(), &req).await?;
    let staged = work.path().join("src/HomebrewFormula");
    assert_eq!(fs::read_link(&staged)?, Path::new("pkg/brew"));
    assert_eq!(fs::read_to_string(staged.join("file"))?, "one");
    assert_eq!(
        first["HomebrewFormula"],
        (0o120000, Blob::bytes(b"pkg/brew"))
    );
    fs::write(&contents, "two")?;
    let next = snapshot(&p, tempfile::tempdir()?.path(), &req).await?;
    assert_ne!(first, next);
    fs::remove_file(&link)?;
    symlink("pkg/other", &link)?;
    assert_ne!(next, snapshot(&p, tempfile::tempdir()?.path(), &req).await?);
    for bad in [
        "/etc",
        "../outside",
        "pkg/../pkg/brew",
        "HomebrewFormula",
        "HomebrewFormula/sub",
        ".cargo",
        ".git",
        "target",
        "pkg/missing",
        "pkg/brew/file",
    ] {
        fs::remove_file(&link)?;
        symlink(bad, &link)?;
        assert!(
            snapshot(&p, tempfile::tempdir()?.path(), &req)
                .await
                .is_err(),
            "accepted {bad}"
        );
    }
    Ok(())
}
