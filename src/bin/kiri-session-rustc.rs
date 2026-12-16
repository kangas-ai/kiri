//! Stock Cargo's RUSTC_WRAPPER entry; never a standalone build front door.
fn main() -> std::process::ExitCode {
    #[cfg(unix)]
    match cargo_kiri::session_adapter::wrapper_entry() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("kiri-session-rustc: session request failed");
            std::process::ExitCode::FAILURE
        }
    }
    #[cfg(not(unix))]
    {
        eprintln!("kiri-session-rustc: session transport unavailable on this platform");
        std::process::ExitCode::FAILURE
    }
}
