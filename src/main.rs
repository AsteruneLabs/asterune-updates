use std::net::SocketAddr;
use std::sync::Arc;

use asterune_updates::{App, Config, background, router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn,tower_http=warn".into()),
        )
        .init();
    let config = Config::from_env()?;
    let listen = config.listen;
    let app = App::new(config).await?;
    let read = app.refresh().await;
    tracing::info!("{read} channel manifests read from {}", app.config.source);
    let worker = tokio::spawn(background(Arc::clone(&app)));
    let listener = tokio::net::TcpListener::bind(listen).await?;
    tracing::info!("listening on {listen}");
    axum::serve(listener, router(Arc::clone(&app)).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    worker.abort();
    app.flush().await?;
    Ok(())
}
