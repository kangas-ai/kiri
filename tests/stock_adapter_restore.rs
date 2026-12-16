//! Linux integration contract, not a generic input qualifier. One known pure
//! local crate. A verified generation is *not* a binding into the live Cargo deps tree.
#![cfg(target_os = "linux")]
use anyhow::{ensure, Context, Result};
use cargo_kiri::{
    artifacts::{encode, Declaration, Frame, Member, Space, Stream, VerifiedGeneration},
    session_adapter::{Decision, Offer, SessionAdapter},
    Blob,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::Cursor,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

fn argument<'a>(offer: &'a Offer, key: &str) -> Option<&'a OsStr> {
    offer
        .args
        .windows(2)
        .find(|a| a[0] == key)
        .map(|a| a[1].as_os_str())
}
fn leaf(o: &Offer) -> bool {
    argument(o, "--crate-name") == Some(OsStr::new("leaf"))
}
// Deliberately test-specific, not permission to cache ambient Rust compiles.
fn identity(o: &Offer, root: &Path) -> Result<Blob> {
    Blob::of(&(
        "fixture-leaf/1",
        &o.tool,
        &o.cwd,
        &o.args,
        Blob::bytes(&fs::read(root.join("leaf/src/lib.rs"))?),
    ))
}
fn slots(o: &Offer, root: &Path) -> Result<(PathBuf, Vec<String>)> {
    let out = PathBuf::from(argument(o, "--out-dir").context("out-dir")?);
    ensure!(
        out.starts_with(root.join("target")),
        "unexpected fixture output"
    );
    let suffix = o
        .args
        .iter()
        .find_map(|s| s.to_str()?.strip_prefix("extra-filename="))
        .context("suffix")?;
    ensure!(suffix.starts_with('-') && suffix[1..].bytes().all(|b| b.is_ascii_hexdigit()));
    Ok((
        out,
        vec![
            format!("leaf{suffix}.d"),
            format!("libleaf{suffix}.rmeta"),
            format!("libleaf{suffix}.rlib"),
        ],
    ))
}

const GUARD: &str = r#"#!/bin/sh
set -eu
leaf=0; last=''
for a do if test "$last:$a" = '--crate-name:leaf'; then leaf=1; fi; last=$a; done
if test "$leaf" = 1; then
 printf '%s\n' leaf >> "$FIX/starts"
 if test "$ARM" = replay || test "$ARM" = corrupt; then exit 87; fi
 "$REAL" "$@" > "$FIX/leaf.stdout" 2> "$FIX/leaf.stderr" || { rc=$?; cat "$FIX/leaf.stderr" >&2; exit "$rc"; }
 cat "$FIX/leaf.stdout"; cat "$FIX/leaf.stderr" >&2; exit 0
fi
exec "$REAL" "$@"
"#;
#[derive(Clone)]
struct Seed {
    pin: Blob,
    raw: Vec<u8>,
    decs: Vec<Declaration>,
    payload: BTreeMap<String, Vec<u8>>,
}
#[test]
fn unbound_flat_restore_and_corruption_never_acknowledge_or_delegate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    let fixture = root.join("ws");
    fs::create_dir_all(fixture.join("leaf/src"))?;
    fs::create_dir_all(fixture.join("tests"))?;
    fs::write(fixture.join("Cargo.toml"),"[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n[workspace]\n[dependencies]\nleaf={path='leaf'}\n")?;
    fs::write(
        fixture.join("leaf/Cargo.toml"),
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2021'\n",
    )?;
    fs::write(fixture.join("leaf/src/lib.rs"), "pub fn value()->u8{29}\n")?;
    let test =
        "#[test]fn named(){assert_eq!(leaf::value(),29)} #[test]fn ignored_by_filter(){panic!()}\n";
    fs::write(fixture.join("tests/check.rs"), test)?;
    let guard = root.join("rustc-guard");
    fs::write(&guard, GUARD)?;
    fs::set_permissions(&guard, fs::Permissions::from_mode(0o755))?;
    let real = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let wrapper = Path::new(env!("CARGO_BIN_EXE_kiri-session-rustc"));
    let mut seed: Option<Seed> = None;
    for arm in ["parent", "replay", "clean", "corrupt", "changed"] {
        if arm == "replay" {
            fs::write(
                fixture.join("tests/check.rs"),
                format!("{test}// child edit\n"),
            )?;
        }
        if arm == "changed" {
            fs::write(fixture.join("leaf/src/lib.rs"), "pub fn value()->u8{30}\n")?;
        }
        if root.join("target").exists() {
            fs::remove_dir_all(root.join("target"))?;
        }
        fs::write(root.join("starts"), "")?;
        let captured = Arc::new(Mutex::new(None));
        let c = captured.clone();
        let root2 = root.clone();
        let fx = fixture.clone();
        let record = seed.clone();
        let verified = Arc::new(Mutex::new(false));
        let ok = verified.clone();
        let adapter = SessionAdapter::start(wrapper, move |o| {
            if !leaf(o) {
                return Ok(Decision::Local);
            }
            let key = identity(o, &fx)?;
            let (out, names) = slots(o, &root2)?;
            *c.lock().unwrap() = Some((key.clone(), out.clone(), names.clone()));
            if !matches!(arm, "replay" | "corrupt" | "changed") {
                return Ok(Decision::Local);
            }
            let seed = record.as_ref().unwrap();
            if key != seed.decs[0].producer {
                return Ok(Decision::Local);
            }
            let generation = VerifiedGeneration::prepare(
                &root2,
                &seed.pin,
                &seed.raw,
                &key,
                &seed.decs,
                |blob| {
                    let mut data = seed.payload[&blob.hash].clone();
                    if arm == "corrupt" {
                        data[0] ^= 1;
                    }
                    Ok(Cursor::new(data))
                },
            )?;
            // Validate, but the native layout grants no exclusive destination.
            // Fail before installing anything: in particular, never hard-link
            // products one by one to simulate an all-or-nothing publication.
            *ok.lock().unwrap() = true;
            drop(generation);
            anyhow::bail!("native Cargo output slots are unbound")
        })?;
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .current_dir(&fixture)
            .args([
                "test",
                "--offline",
                "--message-format=json",
                "-j1",
                "--test",
                "check",
                "--",
                "named",
                "--exact",
            ])
            .env("CARGO_TARGET_DIR", root.join("target"))
            .env("CARGO_INCREMENTAL", "0")
            .env("RUSTC", &guard)
            .env("REAL", &real)
            .env("FIX", &root)
            .env("ARM", arm)
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER");
        adapter.configure(&mut cargo)?;
        let output = cargo.output()?;
        adapter.shutdown()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let starts = fs::read_to_string(root.join("starts"))?;
        let (key, out, names) = captured
            .lock()
            .unwrap()
            .take()
            .context(format!("no leaf offer: {stderr}"))?;
        if arm == "parent" {
            let mut payload = BTreeMap::new();
            let mut decs = vec![];
            let mut members = vec![];
            for n in names.clone() {
                let bytes = fs::read(out.join(&n))?;
                let contents = Blob::bytes(&bytes);
                let d = Declaration {
                    producer: key.clone(),
                    space: Space::Output,
                    name: n,
                    mode: 0o644,
                };
                members.push(Member {
                    declaration: d.clone(),
                    contents: contents.clone(),
                });
                decs.push(d);
                payload.insert(contents.hash, bytes);
            }
            ensure!(fs::read(root.join("leaf.stdout"))?.is_empty());
            let stderr = fs::read(root.join("leaf.stderr"))?;
            let raw = encode(
                key,
                members,
                vec![Frame {
                    stream: Stream::Stderr,
                    bytes: stderr,
                }],
            )?;
            seed = Some(Seed {
                pin: Blob::bytes(&raw),
                raw,
                decs,
                payload,
            });
        }
        if matches!(arm, "replay" | "corrupt") {
            ensure!(
                !output.status.success()
                    && starts.is_empty()
                    && *verified.lock().unwrap() == (arm == "replay")
                    && names.iter().all(|n| !out.join(n).exists())
                    && !stdout.contains("test named ..."),
                "{stdout}\n{stderr}"
            );
            continue;
        }
        if arm == "changed" {
            ensure!(
                output.status.code() == Some(101)
                    && starts == "leaf\n"
                    && stdout.contains("test named ... FAILED"),
                "{stdout}\n{stderr}"
            );
            continue;
        }
        ensure!(
            output.status.success()
                && stdout.contains("test named ... ok")
                && stdout.contains("1 filtered out"),
            "{stdout}\n{stderr}"
        );
        ensure!(starts == "leaf\n");
    }
    Ok(())
}
