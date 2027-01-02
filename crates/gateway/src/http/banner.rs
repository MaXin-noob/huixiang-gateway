use crate::{state::AppState, storage::banner};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
pub async fn get(
    State(state): State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !banner::valid_key(&key) {
        return (StatusCode::NOT_FOUND, "no banner").into_response();
    }
    let Ok(Some((entry, etag))) = state
        .storage
        .banner
        .call(move |c| {
            c.read(&key).map(|entry| {
                let etag = banner::etag(&entry.bytes);
                (entry, etag)
            })
        })
        .await
    else {
        return (StatusCode::NOT_FOUND, "no banner").into_response();
    };
    let mut resp = if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|h| h.to_str().ok())
        == Some(etag.as_str())
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, entry.mime)], entry.bytes).into_response()
    };
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        "public, max-age=3600".parse().unwrap(),
    );
    resp.headers_mut()
        .insert(header::ETAG, etag.parse().unwrap());
    resp.headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        "sandbox; default-src 'none'".parse().unwrap(),
    );
    resp
}
