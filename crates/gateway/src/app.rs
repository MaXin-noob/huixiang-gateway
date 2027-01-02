use crate::{http, state::AppState, websocket::connection};
use axum::{
    Router,
    http::{HeaderName, Method, header},
    routing::{delete, get, post},
};
use std::{io, net::SocketAddr};
use tokio::net::TcpListener;
use tower_http::cors::{AllowOrigin, CorsLayer};

pub fn router(state: AppState) -> Router {
    let origins = state.access.origins().to_vec();
    let router = Router::new()
        .route("/rtc/token", post(crate::rtc::routes::token))
        .route("/rtc/state", post(crate::rtc::routes::state))
        .route("/healthz", get(http::health::healthz))
        .route(
            "/account/avatar",
            post(crate::account::routes::avatar).delete(crate::account::routes::avatar),
        )
        .route(
            "/account/resume",
            post(crate::account::routes::resume).delete(crate::account::routes::resume),
        )
        .route(
            "/cloud-avatar/{id}",
            get(crate::account::routes::cloud_avatar),
        )
        .route("/auth/github/start", get(crate::account::oauth::start))
        .route("/auth/github/bind/start", get(crate::account::oauth::start))
        .route("/auth/github/status", get(crate::account::oauth::status))
        .route("/auth/github/unbind", post(crate::account::oauth::unbind))
        .route(
            "/auth/github/callback",
            get(crate::account::oauth::callback),
        )
        .route(
            "/auth/github/bind/callback",
            get(crate::account::oauth::callback),
        )
        .route("/auth/mapay/start", get(crate::account::oauth::start))
        .route("/auth/mapay/bind/start", get(crate::account::oauth::start))
        .route("/auth/mapay/status", get(crate::account::oauth::status))
        .route("/auth/mapay/unbind", post(crate::account::oauth::unbind))
        .route(
            "/auth/mapay/callback/{state}",
            get(crate::account::oauth::callback),
        )
        .route("/auth", get(http::auth::auth))
        .route("/ws", get(connection::upgrade))
        .route("/server/password", post(http::server_settings::password))
        .route("/server/banner", post(http::server_settings::banner))
        .route("/server-banner/{key}", get(http::banner::get))
        .route("/files/download", get(http::files::download))
        .route("/files/upload", post(http::files::upload))
        .route("/files", delete(http::files::delete))
        .route("/files/mkdir", post(http::files::mkdir))
        .route("/files/rename", post(http::files::rename))
        .route("/avatar/{token}/{id}", get(http::files::avatar))
        .route("/icon/{token}/{id}", get(http::files::icon))
        .fallback(http::static_files::static_file)
        .with_state(state);
    if origins.is_empty() {
        return router;
    }
    router.layer(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_credentials(true)
            .allow_methods([Method::GET, Method::POST, Method::DELETE])
            .allow_headers([
                header::CONTENT_TYPE,
                HeaderName::from_static("x-file-token"),
            ]),
    )
}

pub async fn serve(listener: TcpListener, state: AppState) -> io::Result<()> {
    let stop = state.shutdown.clone();
    let connections = state.connections.clone();
    let storage = state.storage.clone();
    let result = axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stop.clone().cancelled_owned())
    .await;
    // The upgrade tasks are also tracked, not just the HTTP accept loop.
    stop.cancel();
    connections.close();
    connections.wait().await;
    storage.shutdown().await;
    result
}
