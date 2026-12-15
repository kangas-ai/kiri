//! Linux behavior at the local transfer, materialization and fresh-export boundaries. No SDK needed.
use super::*;
use std::os::unix::fs::symlink;

#[test]
fn warm_output_is_explicit_and_not_a_recipe_input() -> Result<()> {
    let parse = |s: &str| Request::parse(s.split_whitespace().map(str::to_owned).collect());
    let key = Blob::of(&parse("build --workspace --kiri-out /ordinary")?)?;
    for args in [
        "build --workspace --kiri-retain-out /seed".to_owned(),
        format!(
            "build --workspace --kiri-reuse-out /seed {}",
            "0".repeat(64)
        ),
    ] {
        assert_eq!(Blob::of(&parse(&args)?)?, key);
    }
    for args in [
        "build --kiri-reuse-out /seed",
        "build --kiri-reuse-out /seed not-a-receipt",
        "build --kiri-out /ordinary --kiri-retain-out /seed",
        "check --kiri-retain-out /seed",
        "build --kiri-control --kiri-retain-out /seed",
        "test --lib --kiri-units --kiri-retain-out /seed",
    ] {
        assert!(parse(args).is_err(), "{args}");
    }
    Ok(())
}

fn at(root: &Path) -> Remote {
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    Remote::private(root.to_owned(), true).unwrap()
}
fn map(key: &Blob, path: &Path) -> BTreeMap<Blob, PathBuf> {
    BTreeMap::from([(key.clone(), path.to_owned())])
}
fn change_with_same_mtime(path: &Path, bytes: &[u8]) -> Result<()> {
    let before = path.metadata()?;
    let t = before.modified()?;
    assert_eq!(before.len(), bytes.len() as u64);
    fs::write(path, bytes)?;
    File::open(path)?.set_modified(t)?;
    assert_eq!(path.metadata()?.modified()?, t);
    Ok(())
}
fn document(names: &[&str], key: &Blob) -> Document {
    Document {
        manifest: Manifest {
            recipe: key.clone(),
            execution: key.clone(),
            outputs: names.iter().map(|n| (n.to_string(), key.clone())).collect(),
        },
        meta: Meta {
            launch: vec![],
            diagnostics: vec![],
            executable: BTreeSet::new(),
            cargo_units: 1,
            cargo_boundary: false,
            build_targets: vec![],
            test_programs: vec![],
            nextest_workspace: None,
            inventory: Blob::bytes(b"fixture"),
            omitted_bytes: 0,
        },
    }
}

#[test]
fn handoff_checks_installed_program_bytes_and_exact_mode() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let name = "target/program";
    let key = Blob::bytes(b"abcd");
    let mut doc = document(&[name], &key);
    doc.meta.test_programs.push(cargo::TestProgram {
        package_id: "unit".into(),
        name: "unit".into(),
        kind: vec!["lib".into()],
        path: name.into(),
        test: true,
    });
    let path = local::vacant(tmp.path(), name)?;
    assert!(doc
        .verify_installed_programs(tmp.path(), &mut local::Io::default())
        .is_err());
    fs::write(&path, b"abcd")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o775))?;
    assert!(doc
        .verify_installed_programs(tmp.path(), &mut local::Io::default())
        .is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    doc.verify_installed_programs(tmp.path(), &mut local::Io::default())?;
    doc.meta.executable.insert(name.into());
    let dest = tmp.path().join("export");
    change_with_same_mtime(&path, b"abce")?;
    assert!(export_tree(tmp.path(), &dest, &doc, ExportMode::ConsumePrivatePrograms).is_err());
    assert!(!dest.exists());
    fs::write(&path, b"abcd")?;
    let (io, _) = export_tree(tmp.path(), &dest, &doc, ExportMode::ConsumePrivatePrograms)?;
    assert_eq!((io.moved_files, io.read_bytes, io.written_bytes), (1, 4, 0));
    assert!(!path.exists());
    doc.verify_installed_programs(&dest, &mut local::Io::default())?;

    let alias = tmp.path().join("alias");
    fs::write(&alias, b"abcd")?;
    fs::hard_link(&alias, &path)?;
    let dest = tmp.path().join("aliased-export");
    let (io, _) = export_tree(tmp.path(), &dest, &doc, ExportMode::ConsumePrivatePrograms)?;
    assert_eq!(io.moved_files, 0);
    fs::write(alias, b"zzzz")?;
    doc.verify_installed_programs(&dest, &mut local::Io::default())?;

    // Opt in with an operator-provided directory on a second filesystem.
    if let Some(other_fs) = std::env::var_os("KIRI_TEST_CROSS_DEVICE_DIR") {
        let other = tempfile::tempdir_in(other_fs)?;
        assert_ne!(other.path().metadata()?.dev(), tmp.path().metadata()?.dev());
        fs::remove_file(&path)?;
        fs::write(&path, b"abcd")?;
        let dest = other.path().join("export");
        let (io, _) = export_tree(tmp.path(), &dest, &doc, ExportMode::ConsumePrivatePrograms)?;
        assert_eq!((io.moved_files, io.streamed_copies), (0, 1));
        fs::write(&path, b"zzzz")?;
        doc.verify_installed_programs(&dest, &mut local::Io::default())?;
    }
    Ok(())
}

#[tokio::test]
async fn disk_corruption_never_commits_a_requested_file() -> Result<()> {
    let root = tempfile::tempdir()?;
    let scratch = tempfile::tempdir()?;
    let disk = at(root.path());
    let key = Blob::bytes(b"abcd");
    let src = root.path().join(&key.hash);
    let dest = scratch.path().join("output");
    fs::write(&src, b"abcd")?;
    disk.fetch(&map(&key, &dest)).await?;
    fs::remove_file(&dest)?;
    change_with_same_mtime(&src, b"abce")?;
    assert!(disk.fetch(&map(&key, &dest)).await.is_err());
    assert!(
        dest.symlink_metadata().is_err(),
        "digest rejection exposed an unverified output"
    );
    fs::remove_file(&src)?;
    assert!(disk.fetch(&map(&key, &dest)).await.is_err());
    let outside = scratch.path().join("outside");
    fs::write(&outside, b"abcd")?;
    symlink(&outside, &src)?;
    assert!(disk.fetch(&map(&key, &dest)).await.is_err());
    assert!(!dest.exists());
    Ok(())
}

#[tokio::test]
async fn existing_digest_name_is_not_verification_and_links_are_not_upload_sources() -> Result<()> {
    let root = tempfile::tempdir()?;
    let scratch = tempfile::tempdir()?;
    let disk = at(root.path());
    let key = Blob::bytes(b"okay");
    let src = scratch.path().join("input");
    fs::write(&src, b"okay")?;
    disk.put(&map(&key, &src)).await?;
    let object = root.path().join(&key.hash);
    change_with_same_mtime(&object, b"nope")?;
    assert!(
        disk.put(&map(&key, &src)).await.is_err(),
        "wrong object silently counted as already present"
    );
    fs::remove_file(&object)?;
    let link = scratch.path().join("link");
    symlink(&src, &link)?;
    assert!(disk.put(&map(&key, &link)).await.is_err());
    assert!(!object.exists());
    Ok(())
}

#[tokio::test]
async fn disk_one_verification_pass_per_transfer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let tmp = tempfile::tempdir()?;
    let disk = at(root.path());
    let src = tmp.path().join("input");
    fs::write(&src, vec![42u8; 100_003])?;
    let key = Blob::read(File::open(&src)?)?;
    disk.put(&map(&key, &src)).await?;
    disk.fetch(&map(&key, &tmp.path().join("restored"))).await?;
    let s = disk.stats();
    assert_eq!(
        s["transfer_read_bytes"],
        2 * key.size,
        "count real object reads, including verification reads"
    );
    assert_eq!(
        s["transfer_write_bytes"],
        2 * key.size,
        "one independent destination per direction"
    );
    assert_eq!(s["cas_download_bytes"], key.size);
    Ok(())
}

#[test]
fn duplicate_outputs_and_fresh_export_have_no_writable_aliases() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let work = tmp.path();
    let key = Blob::bytes(b"same");
    let stage = work.join("private-object");
    fs::write(&stage, b"same")?;
    let doc = document(&["target/a", "target/b"], &key);
    doc.materialize(work, &map(&key, &stage), 1700000000)?;
    let a = work.join("target/a");
    let b = work.join("target/b");
    assert_ne!(
        a.metadata()?.ino(),
        b.metadata()?.ino(),
        "distinct mutable outputs share an inode"
    );
    let dest = work.join("new");
    export(work, &dest, &doc)?;
    assert!(export(work, &dest, &doc).is_err());
    fs::write(dest.join("target/a"), b"edit")?;
    assert_eq!(fs::read(dest.join("target/b"))?, b"same");
    // Consuming an exclusively owned source is fine. Never leave a writable alias behind.
    if a.exists() {
        assert_eq!(fs::read(a)?, b"same");
    }
    if stage.exists() {
        assert_eq!(fs::read(stage)?, b"same");
    }
    Ok(())
}

#[test]
fn warm_output_generation_is_bound_and_duplicates_are_not_free() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    let key = Blob::bytes(b"same");
    let doc = document(&["target/a", "target/b"], &key);
    let record = Blob::of(&doc)?;
    fs::create_dir(root.join("target"))?;
    for name in ["target/a", "target/b"] {
        fs::write(root.join(name), b"same")?;
    }
    let dest = root.join("retained");
    let token = export_tree(root, &dest, &doc, ExportMode::Retain(&record))?.1.unwrap();
    let check = |token: &str, stats: &mut warm::Stats| {
        warm::reuse(&dest, token, &record, &doc, None, 1, stats)
    };
    let mut stats = warm::Stats::default();
    check(&token, &mut stats)?;
    assert_eq!(stats.io.read_bytes, 8);
    assert_eq!(stats.payload_verified_bytes, 8);
    assert_eq!(stats.cas_payload_bytes_avoided, 4);
    assert_eq!(stats.io.written_bytes, 0);
    fs::rename(&dest, root.join("old-generation"))?;
    let replacement = export_tree(root, &dest, &doc, ExportMode::Retain(&record))?.1.unwrap();
    assert_ne!(replacement, token);
    assert!(check(&token, &mut warm::Stats::default()).is_err());
    let a = dest.join("target/a");
    fs::hard_link(&a, root.join("alias"))?;
    assert!(check(&replacement, &mut warm::Stats::default()).is_err());
    fs::remove_file(root.join("alias"))?;
    fs::set_permissions(&a, fs::Permissions::from_mode(0o600))?;
    assert!(check(&replacement, &mut warm::Stats::default()).is_err());
    change_with_same_mtime(&a, b"evil")?;
    fs::set_permissions(&a, fs::Permissions::from_mode(0o400))?;
    let mut rejected = warm::Stats::default();
    assert!(check(&replacement, &mut rejected).is_err());
    assert_eq!(rejected.io.read_bytes, 4);
    assert_eq!(rejected.payload_verified_bytes, 0);
    assert_eq!(rejected.cas_payload_bytes_avoided, 0);
    Ok(())
}

#[test]
fn export_rejects_changed_missing_and_linked_output_without_exposing_a_partial_tree() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let work = tmp.path();
    let key = Blob::bytes(b"good");
    let doc = document(&["target/a", "target/b"], &key);
    fs::create_dir(work.join("target"))?;
    let a = work.join("target/a");
    let b = work.join("target/b");
    fs::write(&a, b"good")?;
    fs::write(&b, b"good")?;
    change_with_same_mtime(&b, b"evil")?;
    let dest = work.join("new");
    assert!(export(work, &dest, &doc).is_err());
    assert!(!dest.exists());
    fs::remove_file(&b)?;
    assert!(export(work, &dest, &doc).is_err());
    assert!(!dest.exists());
    symlink(a, b)?;
    assert!(export(work, &dest, &doc).is_err());
    assert!(!dest.exists());
    Ok(())
}
