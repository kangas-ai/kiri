//! Cargo supplies the next executable (rustc, or its workspace wrapper) as argv[1].
//! Do not inspect compiler arguments or load Kiri policy in an ambient build.
#[cfg(target_os = "linux")]
use std::io::ErrorKind;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::process::{Command, ExitCode};

// Use the very same checksum-verified private AC/CAS as the offline proof;
// do not load authenticated storage policy or acquire any network credentials.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../disk.rs"]
mod disk;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../local.rs"]
mod local;
#[cfg(target_os = "linux")]
mod native;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let Some(next) = args.next() else {
        eprintln!("usage: kiri-rustc-wrapper COMPILER [ARG ...]");
        return ExitCode::from(2);
    };
    let mut command = Command::new(&next);
    #[cfg(target_os = "linux")]
    if std::env::var_os("KIRI_NATIVE_CACHE").as_deref() == Some(std::ffi::OsStr::new("/tmp/cache"))
    {
        let raw: Vec<_> = args.collect();
        if next == "--kiri-native-serial-cargo"
            && std::env::current_exe().ok().as_deref()
                == Some(std::path::Path::new("/pilot/wrapper"))
        {
            return native::serial_cargo(&raw).unwrap_or_else(|e| {
                eprintln!("kiri native launcher: {e}");
                ExitCode::FAILURE
            });
        }
        if let Some(result) = native::attempt(&next, &raw) {
            return result;
        }
        command.args(raw);
    } else {
        command.args(args);
    }
    // Default and unsupported: preserve stdio, jobserver FDs, argv and status.
    let err = command.exec();
    eprintln!("kiri-rustc-wrapper: cannot exec compiler: {err}");
    ExitCode::from(if err.kind() == ErrorKind::NotFound {
        127
    } else {
        126
    })
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("native-wrapper requires Linux");
    std::process::ExitCode::FAILURE
}
