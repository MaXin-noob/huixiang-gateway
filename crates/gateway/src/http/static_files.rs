use crate::state::AppState;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};
use tokio::fs;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

pub async fn static_file(State(state): State<AppState>, request: Request) -> Response {
    let Ok(path) = percent_decode_str(request.uri().path().trim_start_matches('/')).decode_utf8()
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if unsafe_path(&path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Do not turn unimplemented API requests into an apparently successful SPA page.
    if reserved_api(&path) {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(root) = fs::canonicalize(&state.web_dist).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let requested = if path.is_empty() { "index.html" } else { &path };
    let candidate = confined_file(&root, requested).await;
    let (file, cache) = match candidate {
        Some(file) => (file, cache_control(requested)),
        None if !path.is_empty() && !path.contains('.') => {
            match confined_file(&root, "index.html").await {
                Some(file) => (file, "no-cache"),
                None => return not_found(),
            }
        }
        None => return not_found(),
    };
    serve(
        file,
        cache,
        request.method() == Method::HEAD,
        state.shutdown,
    )
    .await
}

fn unsafe_path(path: &str) -> bool {
    path.contains(['\\', ':', '\0']) || path.split('/').any(|part| matches!(part, "." | ".."))
}
async fn confined_file(root: &Path, name: &str) -> Option<PathBuf> {
    let path = fs::canonicalize(root.join(name)).await.ok()?;
    if !path.starts_with(root) || !fs::metadata(&path).await.ok()?.is_file() {
        return None;
    }
    Some(path)
}
fn cache_control(path: &str) -> &'static str {
    if matches!(path, "" | "index.html" | "sw.js" | "manifest.webmanifest") {
        "no-cache"
    } else if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=86400"
    }
}
async fn serve(
    path: PathBuf,
    cache: &'static str,
    head: bool,
    shutdown: CancellationToken,
) -> Response {
    let Ok(file) = fs::File::open(&path).await else {
        return not_found();
    };
    let Ok(meta) = file.metadata().await else {
        return not_found();
    };
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    let mut response = if head {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from_stream(
            ReaderStream::new(file).take_until(shutdown.cancelled_owned()),
        ))
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    let content_type = if mime.as_ref().starts_with("text/") {
        format!("{}; charset=UTF-8", mime.as_ref())
    } else {
        mime.to_string()
    };
    if let Ok(value) = HeaderValue::from_str(&content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&meta.len().to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    response
}

fn reserved_api(path: &str) -> bool {
    if matches!(
        path,
        "account/avatar"
            | "account/resume"
            | "auth/github/start"
            | "auth/github/callback"
            | "auth/github/bind/start"
            | "auth/github/bind/callback"
            | "auth/github/status"
            | "auth/github/unbind"
            | "auth/mapay/start"
            | "auth/mapay/bind/start"
            | "auth/mapay/status"
            | "auth/mapay/unbind"
            | "files/download"
            | "files/upload"
            | "files"
            | "files/mkdir"
            | "files/rename"
            | "rtc/token"
            | "rtc/state"
            | "server/banner"
            | "server/password"
    ) {
        return true;
    }
    let parts: Vec<_> = path.split('/').collect();
    matches!(
        parts.as_slice(),
        ["auth", "mapay", "callback", _]
            | ["server-banner" | "cloud-avatar", _]
            | ["avatar" | "icon", _, _]
    )
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found").into_response()
}
