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
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let (reader, writer) = std::io::pipe().unwrap();
    let (r, w) = (reader.as_raw_fd(), writer.as_raw_fd());
    let path_only = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(format!("/proc/self/fd/{r}"))
        .unwrap();
    let p = path_only.as_raw_fd();
    for fd in [r, w, p] {
        // F_SETFD takes an int; the fixture owns each fd throughout the probe.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
    }
    let pair = format!("{r},{w}");
    let flags = format!("-j --jobserver-fds={pair} --jobserver-auth={pair}");
    assert!(super::identity::live_jobserver(&flags));
    assert!(!super::identity::live_jobserver(&format!(
        "-j --jobserver-auth={w},{r}"
    )));
    assert!(!super::identity::live_jobserver(&format!(
        "-j --jobserver-auth={p},{w}"
    )));
    assert_eq!(
        unsafe { libc::fcntl(r, libc::F_SETFD, libc::FD_CLOEXEC) },
        0
    );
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
    assert!(call(args.iter().map(String::as_str), super::OUT).is_ok());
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
        assert!(
            call(bad.iter().map(String::as_str), super::OUT).is_err(),
            "{tail}"
        );
    }
}
