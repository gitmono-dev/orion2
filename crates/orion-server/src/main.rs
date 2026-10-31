#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = orion_server::load_config(|name| std::env::var(name).ok())?;
    let lock = orion_db::acquire_advisory_lock(
        config.database_url(),
        config.advisory_lock_key(),
        std::time::Duration::from_secs(10),
    )
    .await?;
    let state = orion_server::AppState::from_config(&config).await?;
    let watchdog = orion_server::spawn_advisory_lock_watchdog(lock, state.shutdown().clone());
    state.migrate(config.migration_timeout()).await?;
    state.preflight_readiness().await?;
    let boot_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    state
        .preflight_roundtrip(&format!("boot-{}-{boot_nanos}", std::process::id()))
        .await?;
    if state.shutdown().is_cancelled() {
        return Err(std::io::Error::other("advisory lock lost").into());
    }
    let listener = tokio::net::TcpListener::bind(config.listen()).await?;
    orion_server::serve_with_advisory_lock(listener, state, watchdog).await?;
    Ok(())
}
