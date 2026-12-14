//! Final-link admission limits (payload bytes, not a process RSS estimate).
use anyhow::{ensure, Context, Result};

pub(super) const FILE_BYTES: usize = 128 << 20;
const INPUT_BYTES: usize = 512 << 20;
const GENERATED_BYTES: usize = 4 << 20;

pub(super) fn counts(target: usize, host: usize, rooted: bool) -> Result<()> {
    ensure!(target != 0 || host != 0, "empty dependency set");
    ensure!(
        if rooted {
            target <= 576 && host <= 192
        } else {
            target <= 512 && host == 0
        },
        "invalid dependency count"
    );
    Ok(())
}

pub(super) struct Budget {
    remaining: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            remaining: INPUT_BYTES,
        }
    }
}

impl Budget {
    fn allowance(&self) -> Result<usize> {
        ensure!(self.remaining != 0, "input budget exhausted");
        Ok(self.remaining.min(FILE_BYTES))
    }

    fn charge(&mut self, size: usize) -> Result<()> {
        ensure!(
            (1..=self.allowance()?).contains(&size),
            "input byte budget exceeded"
        );
        self.remaining -= size;
        Ok(())
    }

    pub(super) fn load(&mut self, read: impl FnOnce(usize) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
        let bytes = read(self.allowance()?)?;
        self.charge(bytes.len())?;
        Ok(bytes)
    }
}

/// Separate reserve for encoded directories, command and action. Count before upload.
pub(super) fn generated(sizes: impl IntoIterator<Item = usize>) -> Result<()> {
    sizes.into_iter().try_fold(GENERATED_BYTES, |left, size| {
        left.checked_sub(size)
            .context("generated CAS payload budget exceeded")
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_shape_has_independent_limits() {
        assert!(counts(519, 158, true).is_ok());
        assert!(counts(576, 192, true).is_ok());
        assert!(counts(577, 1, true).is_err());
        assert!(counts(1, 193, true).is_err());
        assert!(counts(512, 0, false).is_ok());
        assert!(counts(513, 0, false).is_err());
        assert!(counts(0, 0, true).is_err());
    }

    #[test]
    fn reviewed_roots_drive_admission_before_file_io() {
        use super::super::{cargo_final::Observation, wire};
        use serde_json::json;
        use std::collections::BTreeMap;
        let sdk = "1".repeat(64);
        let observed = |target, host| {
            let deps: BTreeMap<_, _> = (0..target)
                .map(|i| format!("/t/libtarget{i}.rlib"))
                .chain((0..host).map(|i| format!("/h/libhost{i}.rlib")))
                .map(|p| (p, &sdk))
                .collect();
            serde_json::from_value::<Observation>(json!({
                "sdk_sha256": sdk, "target": "aarch64-unknown-linux-gnu", "source_sha256": sdk,
                "roots": {"target":"/t", "host":"/h", "native":"/n"}, "deps": deps,
                "native": {"/n/libring_core_0_17_14_.a": sdk, "/n/libring_core_0_17_14__test.a": sdk},
                "argv": ["--crate-name", "error_tests", "--edition=2024", "tests/error_tests.rs", "--test",
                    "--target", "aarch64-unknown-linux-gnu", "--emit=link", "--out-dir", "/out",
                    "-Ldependency=/t", "-Ldependency=/h", "-Lnative=/n", "--extern", "nativelink_error=/t/libtarget0.rlib"]
            })).unwrap()
        };
        assert!(observed(519, 158).arguments(&sdk).is_ok());
        for (target, host) in [(577, 1), (1, 193)] {
            assert!(observed(target, host)
                .build_bounded(&wire::Platform::sdk(&sdk), &sdk, |_, _| panic!(
                    "loaded a file for an over-budget root"
                ))
                .is_err());
        }
    }

    #[test]
    fn source_archives_and_objects_share_the_dependency_allowance() {
        let mut budget = Budget::default();
        // Account for entries, not unique hashes. Exercise a large closure without allocating it.
        for size in std::iter::once(1024)
            .chain([4096; 519 + 158])
            .chain([8192; 2])
            .chain([512; 24])
        {
            budget.charge(size).unwrap();
        }
        assert_eq!(
            budget.remaining,
            INPUT_BYTES - 1024 - 677 * 4096 - 2 * 8192 - 24 * 512
        );
        assert_eq!(budget.allowance().unwrap(), FILE_BYTES);
        assert!(budget.charge(FILE_BYTES + 1).is_err());
        assert!(budget.charge(0).is_err());
    }

    #[test]
    fn read_admission_shrinks_before_loading_the_next_blob() {
        let mut budget = Budget { remaining: 7 };
        let bytes = budget
            .load(|cap| {
                assert_eq!(cap, 7);
                Ok(vec![0; 6])
            })
            .unwrap();
        assert_eq!(bytes.len(), 6);
        assert!(budget
            .load(|cap| {
                assert_eq!(cap, 1);
                Ok(vec![0; 2])
            })
            .is_err());
        budget.charge(1).unwrap();
        assert!(budget.load(|_| panic!("read after exhaustion")).is_err());
    }

    #[test]
    fn generated_cas_payloads_are_not_free() {
        assert!(generated([GENERATED_BYTES - 2, 1, 1]).is_ok());
        assert!(generated([GENERATED_BYTES, 1]).is_err());
        assert!(generated([1, usize::MAX]).is_err());
    }
}
