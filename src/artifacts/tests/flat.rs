//! A session generation and a populated Cargo deps directory are NOT interchangeable.
//! Use real compiler artifacts: the same consumer succeeds when explicitly bound
//! to the committed generation, but the original, unowned flat path stays unbound.
use super::*;
use std::{io, process::Command};

fn rustc() -> Command {
    Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
}

#[test]
fn a_scratch_install_cannot_satisfy_flat_cargo_operands() -> Result<()> {
    let private = tempfile::tempdir()?;
    let root = private.path();
    let producer = root.join("producer");
    let deps = root.join("target/debug/deps");
    fs::create_dir(&producer)?;
    fs::create_dir_all(&deps)?;
    let leaf = root.join("leaf.rs");
    fs::write(&leaf, "pub const ANSWER: u64 = 70;")?;
    assert!(rustc()
        .args([
            "--crate-name",
            "leaf",
            "--crate-type=rlib",
            "--emit=dep-info,metadata,link",
            "--out-dir"
        ])
        .arg(&producer)
        .arg(&leaf)
        .status()?
        .success());
    let unrelated = root.join("unrelated.rs");
    fs::write(&unrelated, "pub const OTHER: u64 = 3;")?;
    assert!(rustc()
        .args([
            "--crate-name",
            "unrelated",
            "--crate-type=rlib",
            "--out-dir"
        ])
        .arg(&deps)
        .arg(unrelated)
        .status()?
        .success());
    let other_path = deps.join("libunrelated.rlib");
    let other = Blob::read(File::open(&other_path)?)?;

    let mut blobs = std::collections::BTreeMap::new();
    let mut members = vec![];
    for name in ["leaf.d", "libleaf.rmeta", "libleaf.rlib"] {
        let bytes = fs::read(producer.join(name))?;
        let m = member(name, &bytes, Space::Output);
        blobs.insert(m.contents.clone(), bytes);
        members.push(m);
    }
    let expected = declarations(&members);
    let record = encode(action(), members, frames())?;
    let fresh = || {
        VerifiedGeneration::prepare(
            root,
            &Blob::bytes(&record),
            &record,
            &action(),
            &expected,
            |b| Ok(io::Cursor::new(blobs.get(b).context("unknown product")?)),
        )
    };
    // Refuse existing destination with zero new/overwritten slots. In particular
    // this failure cannot produce the receipt used for Cargo protocol completion.
    assert!(fresh()?.install_new(&deps).is_err());
    for d in &expected {
        assert!(!deps.join(&d.name).exists());
    }
    assert_eq!(deps.read_dir()?.count(), 1);
    let generation = root.join("bound-generation");
    let _installed = fresh()?.install_new(&generation)?;
    let main_rs = root.join("consumer.rs");
    fs::write(
        &main_rs,
        "fn main(){println!(\"{}\",leaf::ANSWER+unrelated::OTHER)}",
    )?;
    let consumer = |selected: &Path| {
        let mut cmd = rustc();
        cmd.arg(&main_rs)
            .arg("--edition=2021")
            .arg("--extern")
            .arg(format!("leaf={}", selected.join("libleaf.rlib").display()))
            .arg("--extern")
            .arg(format!("unrelated={}", other_path.display()))
            .arg("-o")
            .arg(root.join("consumer"));
        cmd
    };
    assert!(
        !consumer(&deps).output()?.status.success(),
        "scratch installation cannot satisfy flat Cargo argv"
    );
    // Explicit, different operand binding (positive control, NOT a flat-layout
    // success). An unrelated compiler is writing real outputs in deps at the same time.
    let sibling = root.join("sibling.rs");
    fs::write(&sibling, "pub const SIBLING: i64 = 1;")?;
    let mut sibling_child = rustc()
        .arg("--crate-type=rlib")
        .arg("--out-dir")
        .arg(&deps)
        .arg(sibling)
        .spawn()?;
    let result = consumer(&generation).status();
    assert!(sibling_child.wait()?.success());
    assert!(result?.success());
    assert_eq!(
        Command::new(root.join("consumer")).output()?.stdout,
        b"73\n"
    );
    assert_eq!(Blob::read(File::open(other_path)?)?, other);
    assert!(deps.join("libsibling.rlib").is_file());
    for d in &expected {
        assert!(!deps.join(&d.name).exists());
    }
    Ok(())
}
