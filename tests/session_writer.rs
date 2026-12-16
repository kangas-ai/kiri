#![cfg(target_os = "linux")]
use anyhow::{ensure, Result};
use cargo_kiri::{
    artifacts::Stream,
    session_adapter::{Decision, Offer, SessionAdapter, Supervised},
    Blob,
};
use std::{
    ffi::OsString,
    fs::{self, File},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn wrapper() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_kiri-session-rustc"))
}
// Exercise actual wrapper observation and its compiler child. This is a fixed
// public pipe/diagnostic workload, not permission to hand a shell to the broker.
#[test]
fn only_successful_observed_compiler_and_cargo_can_publish() -> Result<()> {
    for arm in [
        "pass",
        "tool_fail",
        "bad_product",
        "session_fail",
        "disconnect",
        "unbound",
        "jobserver",
    ] {
        let d = tempfile::tempdir()?;
        let root = d.path().canonicalize()?;
        let shell = Path::new("/bin/sh").canonicalize()?;
        let image = Blob::read(File::open(&shell)?)?;
        let body=match arm {"tool_fail"=>"printf o; printf e >&2; exit 31", "disconnect"=>"touch alive; exec sleep 100", "jobserver"=>"test \"$LD_LIBRARY_PATH\" = \"$PWD/sealed/native:$PWD/toolchain/lib:$PWD/sealed/deps\" || exit 33; IFS= read -r token <&8; test \"$token\" = ticket || exit 32; printf o; printf e >&2; printf product > out", "bad_product"=>"printf o; printf e >&2; printf wrong > out", _=>"printf o; printf e >&2; printf product > out"};
        let args: Vec<OsString> = vec!["-c".into(), body.into()];
        let expected = Offer {
            tool: shell.clone().into_os_string(),
            cwd: root.clone().into_os_string(),
            args: args.clone(),
        }
        .command_pin()?;
        let sealed = root.join("sealed");
        let tc = root.join("toolchain");
        for p in [sealed.join("deps"), sealed.join("native"), tc.join("lib")] {
            fs::create_dir_all(p)?;
        }
        let root2 = root.clone();
        let approved_args = args.clone();
        let adapter = SessionAdapter::start(wrapper(), move |o| {
            ensure!(o.command_pin()? == expected);
            let root = root2.clone();
            let plan = Supervised::new_projected(
                expected.clone(),
                image.clone(),
                approved_args.clone(),
                move |frames| {
                    ensure!(fs::read(root.join("out"))? == b"product");
                    let mut out = vec![];
                    let mut err = vec![];
                    for f in frames {
                        match f.stream {
                            Stream::Stdout => out.extend(f.bytes),
                            Stream::Stderr => err.extend(f.bytes),
                        }
                    }
                    ensure!(out == b"o" && err == b"e");
                    // Equivalent to activating the staged product at its Cargo slot and
                    // translating its private notification to the original path.
                    fs::rename(root.join("out"), root.join("cargo-slot"))?;
                    let approved = vec![
                        cargo_kiri::artifacts::Frame {
                            stream: Stream::Stdout,
                            bytes: b"cargo-ready".to_vec(),
                        },
                        cargo_kiri::artifacts::Frame {
                            stream: Stream::Stderr,
                            bytes: b"mapped-notice".to_vec(),
                        },
                    ];
                    Ok((
                        approved,
                        Box::new(move || {
                            fs::write(root.join("published"), b"verified")?;
                            Ok(())
                        }),
                    ))
                },
            )?;
            let plan = if arm == "jobserver" {
                plan.with_loader_paths(
                    &sealed,
                    &tc,
                    &[sealed.join("native"), tc.join("lib"), sealed.join("deps")],
                )?
            } else {
                plan
            };
            Ok(Decision::Supervised(plan))
        })?;
        let mut c = Command::new(wrapper());
        c.current_dir(&root)
            .env("LD_LIBRARY_PATH", root.join("target/debug/deps"))
            .arg(&shell)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        adapter.configure(&mut c)?;
        let mut pipe = [-1; 2];
        if arm == "jobserver" {
            unsafe {
                ensure!(libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) == 0);
                ensure!(libc::write(pipe[1], b"ticket\n".as_ptr().cast(), 7) == 7);
                c.pre_exec(move || {
                    if libc::dup2(pipe[0], 8) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        if arm != "unbound" {
            adapter.bind_cargo(std::process::id())?;
        } else {
            adapter.bind_cargo(2)?;
        }
        let mut child = c.spawn()?;
        if arm == "jobserver" {
            unsafe {
                libc::close(pipe[0]);
                libc::close(pipe[1]);
            }
        }
        if arm == "disconnect" {
            let t = Instant::now();
            while !root.join("alive").exists() {
                ensure!(t.elapsed() < Duration::from_secs(8));
                std::thread::sleep(Duration::from_millis(10));
            }
            child.kill()?;
        }
        let out = child.wait_with_output()?;
        ensure!(!root.join("published").exists());
        if matches!(arm, "pass" | "session_fail" | "jobserver") {
            ensure!(out.status.success(), "{arm}: {:?}", out.stderr);
            ensure!(
                out.stdout == b"cargo-ready"
                    && out.stderr == b"mapped-notice"
                    && root.join("cargo-slot").is_file()
            );
        } else {
            ensure!(!out.status.success(), "{arm}");
        }
        if arm == "tool_fail" {
            ensure!(out.status.code() == Some(31) && out.stdout == b"o" && out.stderr == b"e");
        }
        if arm == "bad_product" {
            ensure!(
                out.stdout.is_empty()
                    && !out.stderr.starts_with(b"e")
                    && !root.join("cargo-slot").exists(),
                "rejected preparation leaked private readiness"
            );
        }
        let parent = Command::new(if matches!(arm, "pass" | "jobserver") {
            "/bin/true"
        } else {
            "/bin/false"
        })
        .status()?;
        adapter.finish(parent)?;
        ensure!(
            root.join("published").exists() == matches!(arm, "pass" | "jobserver"),
            "{arm}"
        );
    }
    Ok(())
}

#[test]
fn loader_rejects_noncanonical_unqualified_or_interpreted_roots() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().canonicalize()?;
    let sealed = root.join("image");
    let tc = root.join("tc");
    let deps = sealed.join("deps");
    let lib = tc.join("lib");
    let triple = lib.join("rustlib/x86_64-unknown-linux-gnu/lib");
    let other = tc.join("other");
    for p in [&deps, &triple, &other] {
        fs::create_dir_all(p)?;
    }
    let link = root.join("symlink");
    std::os::unix::fs::symlink(&sealed, &link)?;
    let check = |s: &Path, t: &Path, ordered: &[std::path::PathBuf]| {
        Supervised::new(Blob::bytes(b"a"), Blob::bytes(b"b"), vec![], |_| {
            anyhow::bail!("not executing")
        })
        .unwrap()
        .with_loader_paths(s, t, ordered)
    };
    ensure!(check(&sealed, &tc, &[triple, lib.clone(), deps.clone()]).is_ok());
    for paths in [
        vec![],
        vec![deps.clone(), deps.clone()],
        vec![Path::new(".").into()],
        vec![sealed.join("./deps")],
        vec![sealed.join("deps/../deps")],
        vec![link.join("deps")],
        vec![other],
        vec![lib.join("absent")],
    ] {
        ensure!(check(&sealed, &tc, &paths).is_err());
    }
    ensure!(check(&link, &tc, std::slice::from_ref(&deps)).is_err());
    for name in ["root:bad", "root;bad", "$ORIGIN"] {
        let d = root.join(name);
        fs::create_dir_all(d.join("deps"))?;
        ensure!(check(&d, &tc, &[d.join("deps")]).is_err());
    }
    Ok(())
}
