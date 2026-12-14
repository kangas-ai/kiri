// Deliberately not a subcommand of cargo-kiri. No proof build may open a live connection.
#[cfg(feature = "offline-proof")]
fn main() -> std::process::ExitCode {
    eprintln!("remote execution is disabled in offline-proof builds");
    std::process::ExitCode::FAILURE
}

#[cfg(not(feature = "offline-proof"))]
#[tokio::main(worker_threads = 2)]
async fn main() -> std::process::ExitCode {
    use cargo_kiri::execution::{cargo_final, run, run_graph, Trial, Variant};
    use std::process::ExitCode;
    let mut args = std::env::args_os().skip(1);
    let result = match (args.next().as_deref().and_then(|a| a.to_str()), args.next()) {
        (Some("cargo-final-plan"), None) => cargo_final(false).await,
        (Some("cargo-final-execute"), None) => cargo_final(true).await,
        (Some("execute"), None) => run(Trial::Execute).await,
        (Some("warm"), None) => run(Trial::Warm).await,
        (Some("expect-cache-hit"), None) => run(Trial::ExpectCacheHit).await,
        (Some("graph-base"), None) => run_graph(Variant::Base).await,
        (Some("graph-warm"), None) => run_graph(Variant::Warm).await,
        (Some("graph-leaf"), None) => run_graph(Variant::Leaf).await,
        _ => {
            eprintln!("usage: kiri-rustc-re execute | warm | expect-cache-hit | graph-base | graph-warm | graph-leaf | cargo-final-plan | cargo-final-execute");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(receipt) => {
            println!("{receipt}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            // Top-level contexts are fixed phase names; never print remote messages, paths or credentials.
            let code = err
                .downcast_ref::<tonic::Status>()
                .map(|s| format!("{:?}", s.code()));
            eprintln!(
                "{}",
                serde_json::json!({"outcome":"failed", "phase":err.to_string(), "grpc_code":code})
            );
            ExitCode::FAILURE
        }
    }
}
