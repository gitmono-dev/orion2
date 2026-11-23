use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use orion_worker::mst2_fixture::Mst2Fixture;
use orion_worker::shutdown::wait_for_os_signal;
use tokio::net::TcpListener;

const USAGE: &str =
    "Usage: orion-mst2-fixture --root <dir> --commit-sha <sha> --scope <scope> --listen <addr>";

#[derive(Debug)]
struct CliArgs {
    root: PathBuf,
    commit_sha: String,
    scope: String,
    listen: SocketAddr,
}

fn parse_args<I>(args: I) -> Result<Option<CliArgs>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let _bin = iter.next();

    let mut root: Option<PathBuf> = None;
    let mut commit_sha: Option<String> = None;
    let mut scope: Option<String> = None;
    let mut listen: Option<SocketAddr> = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(None),
            "--root" => {
                let val = iter
                    .next()
                    .ok_or_else(|| format!("missing value for --root\n{USAGE}"))?;
                root = Some(PathBuf::from(val));
            }
            "--commit-sha" => {
                let val = iter
                    .next()
                    .ok_or_else(|| format!("missing value for --commit-sha\n{USAGE}"))?;
                commit_sha = Some(val);
            }
            "--scope" => {
                let val = iter
                    .next()
                    .ok_or_else(|| format!("missing value for --scope\n{USAGE}"))?;
                scope = Some(val);
            }
            "--listen" => {
                let val = iter
                    .next()
                    .ok_or_else(|| format!("missing value for --listen\n{USAGE}"))?;
                let parsed: SocketAddr = val
                    .parse()
                    .map_err(|err| format!("invalid --listen address '{val}': {err}\n{USAGE}"))?;
                listen = Some(parsed);
            }
            other => {
                return Err(format!("unknown argument '{other}'\n{USAGE}"));
            }
        }
    }

    let root = root.ok_or_else(|| format!("missing required --root\n{USAGE}"))?;
    let commit_sha = commit_sha.ok_or_else(|| format!("missing required --commit-sha\n{USAGE}"))?;
    let scope = scope.ok_or_else(|| format!("missing required --scope\n{USAGE}"))?;
    let listen = listen.ok_or_else(|| format!("missing required --listen\n{USAGE}"))?;

    Ok(Some(CliArgs {
        root,
        commit_sha,
        scope,
        listen,
    }))
}

async fn run(cli: CliArgs) -> Result<(), String> {
    let fixture = Mst2Fixture::from_directory(&cli.root, &cli.commit_sha, cli.scope)
        .map_err(|err| format!("failed building MST/2 fixture: {err}"))?;
    let listener = TcpListener::bind(cli.listen)
        .await
        .map_err(|err| format!("failed binding {}: {err}", cli.listen))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| format!("failed reading local_addr: {err}"))?;

    eprintln!(
        "orion-mst2-fixture listening on {local_addr} (scope={}, view_id={}, snapshot_id={})",
        fixture.scope(),
        fixture.view_id(),
        fixture.snapshot_id()
    );

    let router = Arc::new(fixture).router();
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            wait_for_os_signal().await;
        })
        .await
        .map_err(|err| format!("orion-mst2-fixture server error: {err}"))
}

#[tokio::main]
async fn main() -> ExitCode {
    let parsed = match parse_args(env::args()) {
        Ok(Some(cli)) => cli,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("orion-mst2-fixture error: {msg}");
            return ExitCode::from(2);
        }
    };

    if let Err(err) = run(parsed).await {
        eprintln!("orion-mst2-fixture error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
