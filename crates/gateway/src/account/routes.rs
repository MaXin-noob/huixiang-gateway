use super::myts;
use crate::state::AppState;
use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use reqwest::Method;
pub fn cookie<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .filter_map(|s| s.trim().split_once('='))
        .find_map(|(k, v)| (k == name).then_some(v))
}
pub fn remember_id(h: &HeaderMap) -> Option<&str> {
    cookie(h, "huixiang_account")
        .filter(|s| (8..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
pub fn secure(h: &HeaderMap) -> &'static str {
    if h.get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"))
    {
        "; Secure"
    } else {
        ""
    }
}
pub fn resume_cookie(s: &AppState, h: &HeaderMap, id: &str) -> String {
    format!(
        "huixiang_account={id}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        if id.is_empty() {
            0
        } else {
            s.accounts.ttl.as_secs()
        },
        secure(h)
    )
}
pub fn with_cookie(mut r: Response, c: &str) -> Response {
    if let Ok(v) = c.parse() {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    r
}
pub fn current_username(s: &AppState, h: &HeaderMap) -> Option<String> {
    if let Some(v) = h.get("x-file-token") {
        return s
            .accounts
            .tab(v.to_str().ok()?)?
            .snapshot()
            .map(|a| a.username.clone());
    }
    s.accounts.get(remember_id(h)?).map(|a| a.username.clone())
}
pub async fn resume(State(s): State<AppState>, r: Request) -> Response {
    let (p, body) = r.into_parts();
    if !s.access.origin_allowed(&p.headers) {
        return s.access.rejected_origin();
    }
    if p.method == Method::DELETE {
        if let Some(id) = remember_id(&p.headers) {
            s.accounts.forget(id)
        }
        return with_cookie(
            StatusCode::NO_CONTENT.into_response(),
            &resume_cookie(&s, &p.headers, ""),
        );
    }
    if s.accounts.ttl.is_zero() {
        return (StatusCode::NOT_FOUND, "登录记忆已关闭").into_response();
    }
    let bytes = to_bytes(body, 256).await.unwrap_or_default();
    let id = std::str::from_utf8(&bytes).unwrap_or("").trim();
    if s.accounts.get(id).is_none() {
        return (StatusCode::NOT_FOUND, "登录已过期").into_response();
    }
    with_cookie(
        StatusCode::NO_CONTENT.into_response(),
        &resume_cookie(&s, &p.headers, id),
    )
}
pub async fn avatar(State(s): State<AppState>, r: Request) -> Response {
    let (p, b) = r.into_parts();
    if !s.access.origin_allowed(&p.headers) {
        return s.access.rejected_origin();
    }
    let Some(tab) = p
        .headers
        .get("x-file-token")
        .and_then(|v| v.to_str().ok())
        .and_then(|t| s.accounts.tab(t))
    else {
        return (StatusCode::UNAUTHORIZED, "会话已结束，刷新页面再连一次").into_response();
    };
    let delete = p.method == Method::DELETE;
    let n = if delete {
        0
    } else {
        let n = p
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        if n == 0 {
            return (StatusCode::LENGTH_REQUIRED, "缺少图片内容").into_response();
        }
        if n > 524288 {
            return (StatusCode::PAYLOAD_TOO_LARGE, "头像文件太大").into_response();
        }
        n
    };
    let (_permit, scope, saved) = match tab.avatar_lease() {
        Ok(lease) => lease,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                if e == "AVATAR_TIMEOUT" {
                    "头像上传超时，原头像仍保留"
                } else {
                    "账号会话已过期，请重新登录"
                },
            )
                .into_response();
        }
    };
    let png = if delete {
        None
    } else {
        tokio::select! {
            biased;
            _=scope.cancelled()=>return (StatusCode::BAD_REQUEST,"账号会话已过期，请重新登录").into_response(),
            bytes=tokio::time::timeout(std::time::Duration::from_secs(35),to_bytes(b,524288))=>match bytes{Ok(Ok(bytes)) if bytes.len()==n=>Some(bytes.to_vec()),_=>return (StatusCode::BAD_REQUEST,"缺少图片内容").into_response()}
        }
    };
    match tab.avatar(scope, saved, png).await {
        Ok(()) if delete => StatusCode::NO_CONTENT.into_response(),
        Ok(()) => "ok".into_response(),
        Err(e) => {
            let message = match e.as_str() {
                "MYTS_103" => "账号会话已过期，请重新登录".into(),
                "AVATAR_IMAGE" => "头像需要是 PNG，且不超过 320×320 / 512 KB".into(),
                "AVATAR_AUTH" | "AVATAR_REPLY" | "AVATAR_HOST" | "AVATAR_SAVE" => {
                    "myTeamSpeak 没有接受这次头像更新，原头像仍保留".into()
                }
                "AVATAR_TIMEOUT" => "头像上传超时，原头像仍保留".into(),
                "NETWORK" => "连不上 myTeamSpeak，稍后再试".into(),
                s if s.starts_with("AVATAR_HTTP_") => "头像上传失败，原头像仍保留".into(),
                _ => format!("头像更新失败（{e}）"),
            };
            (StatusCode::BAD_REQUEST, message).into_response()
        }
    }
}
pub fn quote(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
pub async fn cloud_avatar(State(s): State<AppState>, Path(id): Path<String>) -> Response {
    let miss = || (StatusCode::NOT_FOUND, "no avatar").into_response();
    if !myts::chat_id(&id) {
        return miss();
    }
    let d = id.split_once(':').unwrap().1;
    let net = &s.accounts.net;
    let Ok(r) = net
        .request(
            Method::GET,
            &format!(
                "https://{d}/_matrix/client/r0/profile/{}/avatar_url",
                quote(&id)
            ),
            HeaderMap::new(),
            None,
        )
        .await
    else {
        return miss();
    };
    let Ok(j) = serde_json::from_slice::<serde_json::Value>(&r.body) else {
        return miss();
    };
    let Some((server, media)) = j["avatar_url"]
        .as_str()
        .and_then(|m| m.strip_prefix("mxc://"))
        .and_then(|s| s.split_once('/'))
    else {
        return miss();
    };
    if r.status != 200
        || server.is_empty()
        || media.is_empty()
        || server.len() > 255
        || media.len() > 512
        || media.contains('/')
    {
        return miss();
    }
    let Ok(r) = net
        .request(
            Method::GET,
            &format!(
                "https://{d}/_matrix/media/r0/thumbnail/{}/{}?width=96&height=96&method=crop",
                quote(server),
                quote(media)
            ),
            HeaderMap::new(),
            None,
        )
        .await
    else {
        return miss();
    };
    let b = &*r.body;
    if r.status != 200 || b.len() > 2 * 1024 * 1024 {
        return miss();
    }
    let mime = if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if b.starts_with(&[255, 216, 255]) {
        "image/jpeg"
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        "image/gif"
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return miss();
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "public, max-age=86400"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        b.clone(),
    )
        .into_response()
}
