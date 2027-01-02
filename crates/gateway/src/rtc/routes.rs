use crate::state::AppState;
use axum::{
    Json,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
pub async fn token(State(state): State<AppState>, req: Request) -> Response {
    action(state, req, true).await
}
pub async fn state(State(state): State<AppState>, req: Request) -> Response {
    action(state, req, false).await
}
async fn action(state: AppState, req: Request, token: bool) -> Response {
    let error = |s, msg| (s, Json(json!({"ok":false,"error":msg}))).into_response();
    if !state.access.origin_allowed(req.headers()) {
        return state.access.rejected_origin();
    }
    let lease = req
        .headers()
        .get("x-file-token")
        .and_then(|v| v.to_str().ok())
        .and_then(|t| state.sessions.file_session(t));
    let unauthorized = || error(StatusCode::UNAUTHORIZED, "会话已结束，刷新页面再连一次");
    let Some(lease) = lease else {
        return unauthorized();
    };
    let stamp = state.rtc.stamp(lease);
    let body = match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        to_bytes(req.into_body(), 64 * 1024),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return error(StatusCode::PAYLOAD_TOO_LARGE, "请求体过大或读取失败"),
        Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "读取请求超时"),
    };
    let v = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    if !state.sessions.current(lease) {
        return unauthorized();
    }
    let value = v
        .get(if token { "publish" } else { "active" })
        .and_then(Value::as_bool)
        == Some(true);
    match state.rtc.action(
        lease,
        stamp.as_ref(),
        state.sessions.lease_connected(lease),
        token,
        value,
    ) {
        Ok(v) => Json(v).into_response(),
        Err((s, msg)) => error(s, msg),
    }
}
