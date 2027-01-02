use gateway::{app, config::Config, shutdown, state::AppState};
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!(
                "gateway-rust {} (Kotlin baseline {})",
                env!("CARGO_PKG_VERSION"),
                gateway::BASELINE_SHA
            );
            return ExitCode::SUCCESS;
        }
        Some(_) => {
            eprintln!("usage: gateway [--version]");
            return ExitCode::FAILURE;
        }
        None => {}
    }
    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(message) => {
            eprintln!("configuration error: {message}");
            return ExitCode::FAILURE;
        }
    };
    if tracing_subscriber::fmt()
        .with_max_level(cfg.log_level)
        .try_init()
        .is_err()
    {
        eprintln!("logging initialization failed");
        return ExitCode::FAILURE;
    }
    let listener = match tokio::net::TcpListener::bind((cfg.host.as_str(), cfg.port)).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(kind = ?error.kind(), "listener bind failed");
            return ExitCode::FAILURE;
        }
    };
    // Candidate runtime; work directory and explicitly configured storage paths only.
    tracing::info!(
        port = listener.local_addr().ok().map(|address| address.port()),
        "gateway runtime listening"
    );
    if !cfg.access.token_required() {
        tracing::warn!("access token is not configured");
    }
    let mut state = AppState::new(cfg.access, cfg.web_dist);
    state.rtc = gateway::rtc::Hub::new(cfg.rtc);
    state.accounts = gateway::account::runtime::Accounts::from_env();
    state.storage = gateway::storage::Storage::open(
        Some(cfg.chat_history),
        Some(cfg.banner_cache),
        cfg.auth_db,
    );
    let stop = state.shutdown.clone();
    let signal = tokio::spawn(async move {
        shutdown::signal().await;
        stop.cancel();
    });
    let result = app::serve(listener, state).await;
    signal.abort();
    let _ = signal.await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(kind = ?error.kind(), "gateway failed");
            ExitCode::FAILURE
        }
    }
}
