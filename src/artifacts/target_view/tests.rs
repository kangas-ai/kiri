use super::*;
use crate::artifacts::{encode, Member};
use std::io::Cursor;

// Real unprivileged mount: supply the helper built from tools/target-view/main.c.
// This gate is independent of the timing machine and must be requested explicitly.
#[test]
#[ignore = "requires /dev/fuse, fusermount3 and KIRI_TEST_TARGET_VIEW"]
fn original_paths_and_revocation_before_and_after_binding() -> Result<()> {
    let helper =
        PathBuf::from(std::env::var_os("KIRI_TEST_TARGET_VIEW").context("helper not provided")?);
    let pin = Blob::read(File::open(&helper)?)?;
    for phase in ["pre", "post", "cancel"] {
        let root = tempfile::tempdir_in("/tmp")?;
        fs::set_permissions(
            root.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let scratch = tempfile::tempdir_in("/tmp")?;
        fs::set_permissions(
            scratch.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let slot = "libfixture.rlib";
        let action = Blob::bytes(b"actual command");
        let view = TargetView::start(
            root.path(),
            scratch.path(),
            &helper,
            &pin,
            action.clone(),
            vec![(slot.into(), 0o600)],
        )?;
        let logical = root.path().join("debug/deps").join(slot);
        assert!(!logical.try_exists()?);
        assert!(fs::write(&logical, b"bad").is_err());
        let sibling = root.path().join("debug/deps/sibling");
        fs::write(&sibling, b"fresh")?;
        let d = Declaration {
            producer: action.clone(),
            space: Space::Output,
            name: slot.into(),
            mode: 0o600,
        };
        let rec = encode(
            action.clone(),
            vec![Member {
                declaration: d.clone(),
                contents: Blob::bytes(b"verified"),
            }],
            vec![],
        )?;
        let gen = VerifiedGeneration::prepare(
            scratch.path(),
            &Blob::bytes(&rec),
            &rec,
            &action,
            &[d],
            |_| Ok(Cursor::new(b"verified")),
        )?;
        let kill = || -> Result<()> {
            let mut rt = view.rt.lock().unwrap();
            rt.daemon.kill()?;
            rt.daemon.wait()?;
            Ok(())
        };
        if phase == "pre" {
            kill()?;
            assert!(view.bind(&action, gen).is_err());
            assert!(view.live().is_err());
        } else {
            let notice = view.bind(&action, gen)?;
            assert!(notice.frames_for(&action)?.is_empty());
            assert!(notice
                .frames_for(&Blob::bytes(b"wrong occurrence"))
                .is_err());
            assert!(fs::rename(&sibling, &logical).is_err());
            assert_eq!(fs::read(&sibling)?, b"fresh");
            let cat = Command::new("/bin/cat").arg(&logical).output()?;
            assert!(cat.status.success());
            assert_eq!(cat.stdout, b"verified");
            assert!(view.observed_opens()?.contains(slot));
            if phase == "cancel" {
                view.revoke();
            } else {
                kill()?;
            }
            assert!(notice.frames_for(&action).is_err());
            assert!(view.live().is_err());
            drop(notice);
        }
        drop(view);
        assert!(id(root.path())?.is_none());
        assert!(root.path().read_dir()?.next().is_none());
    }
    Ok(())
}
