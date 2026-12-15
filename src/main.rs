#![recursion_limit = "256"]
//! Cargo-native local execution with storage-only REAPI. Experimental, no cutover.
mod checkout;
use serde_json::json;
use std::time::Instant;

async fn run(start: Instant) -> anyhow::Result<bool> {
    let argv: Vec<_> = std::env::args().skip(1).collect();
    let args = if argv.first().is_some_and(|s| s == "kiri") {
        &argv[1..]
    } else {
        &argv[..]
    };
    if args.first().is_some_and(|s| s == "local") {
        return checkout::run(&args[1..]).await;
    }
    #[cfg(target_os = "linux")]
    {
        linux_run(start, &argv, args).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = start;
        anyhow::bail!("only cargo kiri local is available on this platform")
    }
}

#[tokio::main(worker_threads = 4)]
async fn main() -> std::process::ExitCode {
    let start = Instant::now();
    #[cfg(unix)]
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    #[cfg(unix)]
    let result = tokio::select! {
        biased;
        _ = term.recv() => Err(anyhow::anyhow!("cancelled")),
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("cancelled")),
        result = run(start) => result,
    };
    #[cfg(not(unix))]
    let result = tokio::select! {
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("cancelled")),
        result = run(start) => result,
    };
    match result {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::from(101),
        Err(error)
            if error
                .downcast_ref::<std::process::ExitStatus>()
                .and_then(|s| s.code())
                == Some(101) =>
        {
            eprintln!(
                "KIRI {}",
                json!({"outcome":"failed", "reason":"Cargo failed; no publication", "total_ms":start.elapsed().as_millis()})
            );
            std::process::ExitCode::from(101)
        }
        Err(error) => {
            // Never print server diagnostics, request metadata or private key paths.
            let reason = if let Some(text) = error.downcast_ref::<&'static str>() {
                text.to_string()
            } else {
                "operation refused or failed".to_string()
            };
            #[cfg(target_os = "linux")]
            let reason = error
                .downcast_ref::<tonic::Status>()
                .map_or(reason, |s| format!("storage {:?}", s.code()));
            eprintln!(
                "KIRI {}",
                json!({"outcome":"failed", "reason":reason,
                                        "total_ms":start.elapsed().as_millis()})
            );
            std::process::ExitCode::FAILURE
        }
    }
}

// The proof runner and all authenticated/SDK operations are Linux-only.
#[cfg(target_os = "linux")]
include!("linux.rs");
