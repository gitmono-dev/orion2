#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = orion_server::load_config(|name| std::env::var(name).ok())?;
    let state = orion_server::AppState::from_config(&config).await?;
    state.migrate(config.migration_timeout()).await?;
    let listener = tokio::net::TcpListener::bind(config.listen()).await?;
    orion_server::serve(listener, state).await?;
    Ok(())
}
