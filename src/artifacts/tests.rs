mod flat;
use super::*;
use std::io::Cursor;
use std::os::unix::fs::symlink;

fn member(name: &str, data: &[u8], space: Space) -> Member {
    Member {
        declaration: Declaration {
            producer: Blob::bytes(b"completed producer identity"),
            space,
            name: name.into(),
            mode: 0o644,
        },
        contents: Blob::bytes(data),
    }
}
fn outputs() -> Vec<Member> {
    vec![
        member("library.rmeta", b"metadata", Space::Output),
        member("library.rlib", b"archive", Space::Output),
    ]
}
fn action() -> Blob {
    Blob::bytes(b"pinned platform, executable, ordered operands, environment and scoped input view")
}
fn frames() -> Vec<Frame> {
    vec![
        Frame {
            stream: Stream::Stderr,
            bytes: b"metadata\n".to_vec(),
        },
        Frame {
            stream: Stream::Stdout,
            bytes: b"link\n".to_vec(),
        },
    ]
}
fn declarations(ms: &[Member]) -> Vec<Declaration> {
    ms.iter().map(|m| m.declaration.clone()).collect()
}
fn fetch(b: &Blob) -> Result<Cursor<&'static [u8]>> {
    for value in [b"metadata".as_slice(), b"archive", b"native"] {
        if &Blob::bytes(value) == b {
            return Ok(Cursor::new(value));
        }
    }
    anyhow::bail!("missing blob")
}
fn prepare(scratch: &Path) -> Result<VerifiedGeneration> {
    let ms = outputs();
    let d = declarations(&ms);
    let bytes = encode(action(), ms, frames())?;
    VerifiedGeneration::prepare(scratch, &Blob::bytes(&bytes), &bytes, &action(), &d, fetch)
}
#[test]
fn output_commit_releases_exact_frames_only_after_all_slots_installed() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let dest = scratch.path().join("generation");
    let g = prepare(scratch.path())?;
    assert!(!dest.exists());
    let r = g.install_new(&dest)?;
    assert_eq!(r.frames(), frames());
    assert_eq!(fs::read(dest.join("library.rmeta"))?, b"metadata");
    assert_eq!(fs::read(dest.join("library.rlib"))?, b"archive");
    assert_eq!(
        fs::metadata(dest.join("library.rlib"))?
            .permissions()
            .mode()
            & 0o7777,
        0o644
    );
    assert_eq!(dest.read_dir()?.count(), 2);
    Ok(())
}
#[test]
fn private_modes_are_part_of_identity_and_survive_install() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    for (mode, broader) in [(0o600, 0o644), (0o700, 0o755)] {
        let mut members = outputs();
        members[0].declaration.mode = mode;
        let expected = declarations(&members);
        let bytes = encode(action(), members, frames())?;
        let pin = Blob::bytes(&bytes);
        let mut wrong = expected.clone();
        wrong[0].mode = broader;
        assert!(VerifiedGeneration::prepare(
            scratch.path(),
            &pin,
            &bytes,
            &action(),
            &wrong,
            fetch
        )
        .is_err());
        let dest = scratch.path().join(format!("generation-{mode:o}"));
        VerifiedGeneration::prepare(scratch.path(), &pin, &bytes, &action(), &expected, fetch)?
            .install_new(&dest)?;
        assert_eq!(
            fs::metadata(dest.join("library.rmeta"))?
                .permissions()
                .mode()
                & 0o7777,
            mode
        );
    }
    Ok(())
}
#[test]
fn a_competing_directory_or_symlink_is_never_replaced() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let dest = scratch.path().join("slot");
    let competitor = prepare(scratch.path())?;
    fs::create_dir(&dest)?;
    assert!(competitor.install_new(&dest).is_err());
    assert_eq!(dest.read_dir()?.count(), 0);
    fs::remove_dir(&dest)?;
    symlink("missing", &dest)?;
    assert!(prepare(scratch.path())?.install_new(&dest).is_err());
    assert_eq!(fs::read_link(dest)?, Path::new("missing"));
    assert_eq!(scratch.path().read_dir()?.count(), 1);
    Ok(())
}
#[test]
fn changed_identity_pin_or_declarations_refuse_before_fetch() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let ms = outputs();
    let mut d = declarations(&ms);
    let bytes = encode(action(), ms, frames())?;
    let pin = Blob::bytes(&bytes);
    let refuse = |pin: &Blob, action: &Blob, d: &[Declaration]| {
        assert!(VerifiedGeneration::prepare::<Cursor<Vec<u8>>>(
            scratch.path(),
            pin,
            &bytes,
            action,
            d,
            |_| panic!("should not fetch")
        )
        .is_err())
    };
    let changed = Blob::bytes(b"different compile environment");
    refuse(&changed, &action(), &d);
    refuse(&pin, &changed, &d);
    d[0].producer = Blob::bytes(b"unrelated package");
    refuse(&pin, &action(), &d);
    d.remove(0);
    refuse(&pin, &action(), &d);
    assert_eq!(scratch.path().read_dir()?.count(), 0);
    Ok(())
}
#[test]
fn duplicates_aliases_mixed_roles_and_unbounded_records_are_rejected() {
    for name in ["../escape", "/not-a-slot", "nested/slot", "lib\\escape"] {
        assert!(encode(action(), vec![member(name, b"", Space::Output)], vec![]).is_err());
    }
    let mut m = outputs();
    m.push(m[0].clone());
    assert!(encode(action(), m, vec![]).is_err());
    let mut m = outputs();
    m[0].declaration.space = Space::Native;
    assert!(encode(action(), m, vec![]).is_err());
    let mut m = outputs();
    m[0].declaration.mode = 0o4755;
    assert!(encode(action(), m, vec![]).is_err());
    let mut m = outputs();
    m[0].contents.size = MAX_MEMBER + 1;
    assert!(encode(action(), m, vec![]).is_err());
    let m = vec![member("native.a", b"", Space::Native)];
    assert!(encode(action(), m, frames()).is_err());
}
#[test]
fn missing_substituted_truncated_or_oversized_last_payload_cleans_entire_stage() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let ms = outputs();
    let d = declarations(&ms);
    let last = ms[1].contents.clone();
    let bytes = encode(action(), ms, frames())?;
    for bad in [
        None,
        Some(b"corrupt".as_slice()),
        Some(b"arc"),
        Some(b"archive!"),
    ] {
        assert!(VerifiedGeneration::prepare(
            scratch.path(),
            &Blob::bytes(&bytes),
            &bytes,
            &action(),
            &d,
            |b| {
                if b == &last {
                    return Ok(Cursor::new(bad.context("missing CAS product")?));
                }
                fetch(b)
            }
        )
        .is_err());
        assert_eq!(scratch.path().read_dir()?.count(), 0);
    }
    Ok(())
}

#[test]
fn a_completed_input_slot_cannot_substitute_another_digest() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let issued = vec![member("library.rmeta", b"metadata", Space::Rust)];
    let mut stale = issued.clone();
    stale[0].contents = Blob::bytes(b"older cache bytes");
    let bytes = encode(action(), stale, vec![])?;
    let pin = Blob::bytes(&bytes);
    assert!(VerifiedGeneration::prepare_inputs::<Cursor<Vec<u8>>>(
        scratch.path(),
        &pin,
        &bytes,
        &action(),
        &issued,
        |_| panic!("must refuse before fetch")
    )
    .is_err());
    assert!(VerifiedGeneration::prepare(
        scratch.path(),
        &pin,
        &bytes,
        &action(),
        &declarations(&issued),
        fetch
    )
    .is_err());
    Ok(())
}

/// The explicitly requested external-tool test is not counted by ordinary
/// tests. No mount, loop device, credential or namespace change is needed.
#[test]
#[ignore = "requires the installed mksquashfs and unsquashfs tools"]
fn deterministic_sealed_image_survives_sibling_and_supplies_exact_members() -> Result<()> {
    use std::{os::fd::AsRawFd, process::Command};
    let scratch = tempfile::tempdir()?;
    let ms = vec![
        member("liba.rmeta", b"metadata", Space::Rust),
        member("liba.a", b"native", Space::Native),
    ];
    let bytes = encode(action(), ms.clone(), vec![])?;
    let pin = Blob::bytes(&bytes);
    let build = || {
        VerifiedGeneration::prepare_inputs(scratch.path(), &pin, &bytes, &action(), &ms, fetch)?
            .seal_dependencies(&Blob::read(File::open("/usr/bin/mksquashfs")?)?)
    };
    let a = build()?;
    fs::write(
        scratch.path().join("liba.rmeta"),
        b"unrelated mutable sibling",
    )?;
    let b = build()?;
    assert_eq!(a.digest(), b.digest());
    let path = format!("/proc/{}/fd/{}", std::process::id(), a.fd().as_raw_fd());
    let dest = scratch.path().join("unpacked");
    assert!(Command::new("/usr/bin/unsquashfs")
        .args(["-no-progress", "-processors", "1", "-d"])
        .arg(&dest)
        .arg(path)
        .status()?
        .success());
    super::image::verify_inventory(&dest, &ms)?;
    assert!(a.verify_mounted(&dest).is_err()); // extracted files aren't a mount
    fs::write(dest.join("deps/extra"), b"")?;
    assert!(super::image::verify_inventory(&dest, &ms).is_err());
    Ok(())
}
