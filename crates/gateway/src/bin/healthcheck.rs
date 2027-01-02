use std::{env, process::ExitCode, time::Duration};

#[tokio::main]
async fn main() -> ExitCode {
    let port = env::var("PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8080);
    let token = env::var("ACCESS_TOKEN").ok();
    if gateway::diagnostics::health::check_gateway_health(
        &format!("ws://127.0.0.1:{port}/ws"),
        token.as_deref(),
        Duration::from_secs(8),
    )
    .await
    {
        ExitCode::SUCCESS
    } else {
        eprintln!("health check failed: websocket business probe");
        ExitCode::FAILURE
    }
}
