//! Shared process lifecycle for the standalone and Cargo subcommand entry points.
use serde_json::json;
use std::time::Instant;

#[cfg(unix)]
mod native;

#[cfg(unix)]
pub(crate) fn allow_tool_entry() -> anyhow::Result<()> {
    anyhow::ensure!(
        !native::managed(std::path::Path::new("/etc/gl-hermetic"))?,
        "managed installation forbids native tool entry"
    );
    crate::checkout::allow_checkout()
}

async fn dispatch(start: Instant, argv: Vec<String>) -> anyhow::Result<bool> {
    let args = if argv.first().is_some_and(|s| s == "kiri") {
        &argv[1..]
    } else {
        &argv[..]
    };
    if args.first().is_some_and(|s| s == "local") {
        anyhow::ensure!(
            !cfg!(feature = "managed-runner"),
            "managed runner forbids local mode"
        );
        return crate::checkout::run(&args[1..]).await;
    }
    #[cfg(unix)]
    if matches!(
        args.first().map(String::as_str),
        Some("build" | "test" | "check")
    ) && !native::managed(std::path::Path::new("/etc/gl-hermetic"))?
    {
        return native::run(args).await;
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_run(start, &argv, args).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = start;
        anyhow::bail!("only cargo kiri local is available on this platform")
    }
}

pub fn run() -> std::process::ExitCode {
    #[cfg(unix)]
    if let Some(result) = crate::session_adapter::self_entry() {
        return match result {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("kiri: session tool request failed");
                std::process::ExitCode::FAILURE
            }
        };
    }
    run_session()
}

#[tokio::main(worker_threads = 4)]
async fn run_session() -> std::process::ExitCode {
    let start = Instant::now();
    #[cfg(unix)]
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    #[cfg(unix)]
    let result = tokio::select! {
        biased;
        _ = term.recv() => Err(anyhow::anyhow!("cancelled")),
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("cancelled")),
        result = dispatch(start, std::env::args().skip(1).collect()) => result,
    };
    #[cfg(not(unix))]
    let result = tokio::select! {
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("cancelled")),
        result = dispatch(start, std::env::args().skip(1).collect()) => result,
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
