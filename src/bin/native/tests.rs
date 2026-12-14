use super::shape::{call, simple_source};

#[test]
fn compiler_child_keeps_death_signal_across_exec() -> std::io::Result<()> {
    // Linux stores this setting per thread. Re-entering libtest would inspect
    // a newly spawned test thread, not the thread that survived exec.
    let mut child = std::process::Command::new("/usr/bin/python3");
    child.args([
        "-I",
        "-S",
        "-c",
        r#"
import ctypes as c
import signal
libc = c.CDLL(None, use_errno=True)
sig = c.c_int()
zero = c.c_ulong(0)
PR_GET_PDEATHSIG = 2
if libc.prctl(PR_GET_PDEATHSIG, c.byref(sig), zero, zero, zero) != 0:
    raise OSError(c.get_errno(), "PR_GET_PDEATHSIG")
if sig.value != signal.SIGKILL:
    raise SystemExit(f"unexpected parent death signal: {sig.value}")
"#,
    ]);
    super::bind_child_lifetime(&mut child);
    let out = child.output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn jobserver_text_is_not_evidence_of_live_handles() {
    use std::os::fd::{FromRawFd, OwnedFd};
    let mut pipe = [-1; 2];
    assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1])) };
    let pair = format!("{},{}", pipe[0], pipe[1]);
    let flags = format!("-j --jobserver-fds={pair} --jobserver-auth={pair}");
    assert!(super::identity::live_jobserver(&flags));
    assert!(!super::identity::live_jobserver(&format!(
        "-j --jobserver-auth={},{}",
        pipe[1], pipe[0]
    )));
    assert_eq!(
        unsafe { libc::fcntl(pipe[0], libc::F_SETFD, libc::FD_CLOEXEC) },
        0
    );
    assert!(!super::identity::live_jobserver(&flags));
    drop((read, write));
    assert!(!super::identity::live_jobserver(&flags));
}

#[test]
fn source_language_is_positive_not_a_macro_blacklist() {
    assert!(simple_source(
        b"pub fn add(x: u32, y: u32) -> u32 { (x + y) * 2 }\nfn spare() -> u32 { 0 }"
    ));
    for &source in &[
        &b"mod additional;"[..],
        b"#[path=\"side.rs\"] mod sub;",
        b"include!(\"side\");",
        b"pub fn v() -> u32 { env!(\"X\") }",
        b"extern crate any;",
        b"pub fn f() -> u32 { mod deeper; 3 }",
        b"#[link(name=\"a\")] extern {}",
        b"pub fn f() -> u32 { 1 /* nested */ }",
        b"pub fn f() -> u32 { other() }",
        b"pub fn f() -> u32 { 1 } trailing",
    ] {
        assert!(
            !simple_source(source),
            "{}",
            String::from_utf8_lossy(source)
        );
    }
}

#[test]
fn unknown_or_duplicate_arguments_never_hit() {
    let args = "--crate-name leaf --edition=2021 leaf/src/lib.rs --error-format=json --json=diagnostic-rendered-ansi,artifacts,future-incompat --crate-type lib --emit=dep-info,metadata,link -C embed-bitcode=no -C codegen-units=1 -C debuginfo=2 -C metadata=abcd -C extra-filename=-abcd --out-dir /target/debug/deps -L dependency=/target/debug/deps".split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    assert!(call(&args).is_some());
    for tail in [
        "@file",
        "--emit=llvm-ir",
        "--cfg=other",
        "--test",
        "--extern=other",
        "-C incremental=/tmp/i",
        "--out-dir /tmp",
        "--crate-type proc-macro",
        "-C metadata=efab",
        "-C target-cpu=native",
        "-L native=/tmp",
        "-Zunstable-options",
        "-o /tmp/x",
        "--sysroot=/tmp",
        "--print=file-names",
    ] {
        let mut bad = args.clone();
        bad.extend(tail.split_whitespace().map(str::to_owned));
        assert!(call(&bad).is_none(), "{tail}");
    }
}
