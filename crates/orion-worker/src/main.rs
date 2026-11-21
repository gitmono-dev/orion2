use std::process::ExitCode;

use orion_worker::WorkerConfig;

#[tokio::main]
async fn main() -> ExitCode {
    match WorkerConfig::from_env() {
        Ok(config) => {
            eprintln!("orion-worker skeleton initialized: {config:?}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("orion-worker configuration error: {err}");
            ExitCode::FAILURE
        }
    }
}
