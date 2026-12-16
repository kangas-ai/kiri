#![cfg(unix)]
use cargo_kiri::session_adapter::{Decision, SessionAdapter};
use std::{
    ffi::OsStr,
    fs,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
};

fn wrapper() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_kiri-session-rustc"))
}
fn cmd(adapter: &SessionAdapter, exe: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(wrapper());
    cmd.arg(exe).args(args);
    adapter.configure(&mut cmd).unwrap();
    cmd
}
#[test]
fn delegates_verbatim_without_forking_and_preserves_signal_exit() {
    let a = SessionAdapter::start(wrapper(), |o| {
        assert_eq!(o.tool, "/bin/sh");
        Ok(Decision::Local)
    })
    .unwrap();
    let out = cmd(&a, "/bin/sh", &["-c", "printf x; printf y >&2; exit 97"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(97));
    assert_eq!(out.stdout, b"x");
    assert_eq!(out.stderr, b"y");
    let mut child = cmd(&a, "/bin/sh", &["-c", "kill -TERM $$"])
        .spawn()
        .unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(15));
    a.shutdown().unwrap();
}
#[test]
fn no_delegation_on_refusal_disconnect_nested_wrapper_or_recursive_next() {
    let d = tempfile::tempdir().unwrap();
    let marker = d.path().join("ran");
    let a = SessionAdapter::start(wrapper(), |_| anyhow::bail!("unverified")).unwrap();
    let mut refused = cmd(&a, "/usr/bin/touch", &[marker.to_str().unwrap()]);
    assert!(!refused.status().unwrap().success());
    assert!(!marker.exists());
    let a_cmd = cmd(&a, "/usr/bin/touch", &[marker.to_str().unwrap()]);
    a.shutdown().unwrap();
    let mut a_cmd = a_cmd;
    assert!(!a_cmd.status().unwrap().success());
    assert!(!marker.exists());
    let a = SessionAdapter::start(wrapper(), |_| Ok(Decision::Local)).unwrap();
    let blocked = cmd(&a, wrapper().to_str().unwrap(), &[]).status().unwrap();
    assert!(!blocked.success());
    let mut c = Command::new("cargo");
    c.env("RUSTC_WORKSPACE_WRAPPER", "other");
    assert!(a.configure(&mut c).is_err());
    a.shutdown().unwrap();
}
#[test]
fn ordinary_stock_cargo_keeps_filters_fresh_verdicts_and_failure_status() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir(d.path().join("src")).unwrap();
    fs::write(
        d.path().join("Cargo.toml"),
        "[package]\nname='stock-probe'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    )
    .unwrap();
    fs::write(d.path().join("src/lib.rs"),"#[test] fn selected(){assert!(std::env::var_os(\"FIXTURE_RED\").is_none());} #[test] fn unselected(){panic!()}\n").unwrap();
    let offers = Arc::new(Mutex::new(Vec::new()));
    let events = offers.clone();
    let a = SessionAdapter::start(wrapper(), move |o| {
        events.lock().unwrap().push(o.args.clone());
        Ok(Decision::Local)
    })
    .unwrap();
    for (red, expected) in [(false, 0), (true, 101)] {
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .current_dir(d.path())
            .arg("test")
            .args(["--offline", "--lib", "--", "selected", "--exact"])
            .env("CARGO_TARGET_DIR", d.path().join("target"))
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env_remove("FIXTURE_RED");
        if red {
            cargo.env("FIXTURE_RED", "1");
        }
        a.configure(&mut cargo).unwrap();
        let out = cargo.output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains(if red {
            "test selected ... FAILED"
        } else {
            "test selected ... ok"
        }));
        assert!(stdout.contains("1 filtered out"));
    }
    a.shutdown().unwrap();
    assert!(offers
        .lock()
        .unwrap()
        .iter()
        .any(|args| args.iter().any(|a| a == OsStr::new("--test"))));
}
