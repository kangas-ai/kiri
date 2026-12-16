// Standalone probe run by the packaged macOS and Windows local acceptance scripts.
// Cwd: disposable workspace; arguments: private cache and empty-target parent.
use std::{env, fs, path::Path, process::Command};

fn run(command: &mut Command, code: i32) -> String {
    let output = command.output().unwrap();
    let log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{command:?}\n{log}");
    assert_eq!(output.status.code(), Some(code));
    log
}

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [cache, base] = args.as_slice() else {
        panic!("expected cache and control parent")
    };
    fs::create_dir_all("app/tests").unwrap();
    fs::create_dir_all("member/src").unwrap();
    fs::write(
        "Cargo.toml",
        "[workspace]\nmembers=['app','member']\nresolver='2'\n",
    )
    .unwrap();
    for name in ["app", "member"] {
        let deps = if name == "app" {
            "[dependencies]\nmember={path='../member'}\n"
        } else {
            ""
        };
        fs::write(
            format!("{name}/Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{deps}"),
        )
        .unwrap();
    }
    fs::write(
        "member/src/lib.rs",
        "pub const VALUE: &str = include_str!(\"../value\");",
    )
    .unwrap();
    fs::write("app/tests/contract.rs", r#"#[test] fn matches_runtime() { assert_eq!(member::VALUE, std::fs::read_to_string("expected").unwrap()); }"#).unwrap();
    fs::write("member/value", "first").unwrap();
    fs::write("app/expected", "first").unwrap();
    run(
        Command::new("cargo").args(["generate-lockfile", "--offline"]),
        0,
    );

    let compare = |phase: &str, cargo_code, kiri_code| {
        let flags = ["test", "-p", "app", "--test", "contract", "--verbose"];
        let oracle = Path::new(base).join(format!("control-{phase}"));
        assert!(!oracle.exists());
        let control = run(
            Command::new("cargo")
                .args(flags)
                .args(["--locked", "--offline", "--target-dir"])
                .arg(oracle),
            cargo_code,
        );
        let kiri = run(
            Command::new("cargo")
                .args(["kiri", "local", "--cargo-owned"])
                .arg(cache)
                .args(flags),
            kiri_code,
        );
        (control, kiri)
    };
    let mut initial = None;
    let mut check = |phase: &str, code, verdict: &str, compile| {
        let (control, kiri) = compare(phase, code, code);
        let mode = if initial.is_none() {
            "cold"
        } else {
            "retained"
        };
        let prefix = format!("KIRI local cargo-owned {mode} target=");
        let targets: Vec<_> = kiri
            .lines()
            .filter_map(|line| line.strip_prefix(&prefix))
            .collect();
        assert_eq!(targets.len(), 1, "{phase}: expected one {mode} target");
        assert_eq!(
            initial.get_or_insert_with(|| targets[0].to_owned()),
            targets[0]
        );
        for log in [&control, &kiri] {
            assert!(log
                .lines()
                .any(|line| line == format!("test matches_runtime ... {verdict}")));
        }
        let activity = if compile { "Compiling" } else { "Fresh" };
        for name in ["member", "app"] {
            assert!(kiri.lines().any(|line| line
                .trim_start()
                .starts_with(&format!("{activity} {name} v"))));
        }
        if !compile {
            assert!(!kiri
                .lines()
                .any(|line| line.trim_start().starts_with("Compiling ")));
        }
    };
    check("baseline", 0, "ok", true);
    fs::write("member/value", "second").unwrap();
    check("dependency", 101, "FAILED", true);
    fs::write("app/expected", "second").unwrap();
    check("runtime", 0, "ok", false);
    // Leave both manifests pointing at the missing member after a green verdict.
    fs::rename("member", "removed-member").unwrap();
    let (control, kiri) = compare("missing-member", 101, 1);
    assert!(
        control.contains("failed to load manifest")
            && control.replace('\\', "/").contains("/member/Cargo.toml")
    );
    assert!(kiri.contains("locked offline workspace metadata unavailable"));
    assert!(!kiri
        .lines()
        .any(|line| line.starts_with("KIRI local ") && line.contains("target=")));
    for log in [&control, &kiri] {
        assert!(
            !log.contains("test matches_runtime ..."),
            "stale harness ran"
        );
    }
    fs::rename("removed-member", "member").unwrap();
    check("restored", 0, "ok", false);
}
