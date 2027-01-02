//! Server settings: authenticated session bridge, bounded body, sanitized responses.
//! Server banner uses the same generation-scoped file transfer as downloads.
use crate::{
    session::{
        pending_operations::BUSY,
        registry::ConnectionLease,
        server_settings::{DISCONNECTED, HttpCommand, WAIT_TIMEOUT},
    },
    state::AppState,
};
use axum::{
    Json,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use zeroize::Zeroizing;
const PASSWORD_MAX: usize = 64 * 1024;
const BANNER_MAX: usize = 5 * 1024 * 1024;
fn err(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"ok":false,"error":message}))).into_response()
}
fn authorize(state: &AppState, headers: &HeaderMap) -> Result<ConnectionLease, Response> {
    if !state.access.origin_allowed(headers) {
        return Err(err(StatusCode::FORBIDDEN, "请求来源不在允许列表"));
    }
    let token = headers
        .get("x-file-token")
        .and_then(|v| v.to_str().ok())
        .filter(|v| (16..=64).contains(&v.len()));
    token
        .and_then(|t| state.sessions.file_session(t))
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "会话已结束，刷新页面再连一次"))
}
fn declared_length(headers: &HeaderMap) -> Option<usize> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())?
        .parse()
        .ok()
}
async fn bounded(
    body: Body,
    max: usize,
    too_big: &str,
    read_error: &str,
) -> Result<Vec<u8>, Response> {
    let result = tokio::time::timeout(Duration::from_secs(5), async move {
        let mut stream = body.into_data_stream();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| err(StatusCode::BAD_REQUEST, read_error))?;
            if data.len().saturating_add(chunk.len()) > max {
                return Err(err(StatusCode::PAYLOAD_TOO_LARGE, too_big));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    })
    .await;
    result.unwrap_or_else(|_| Err(err(StatusCode::BAD_REQUEST, read_error)))
}
pub async fn password(State(state): State<AppState>, request: Request) -> Response {
    let lease = match authorize(&state, request.headers()) {
        Ok(x) => x,
        Err(e) => return e,
    };
    if declared_length(request.headers()).is_some_and(|v| v > PASSWORD_MAX) {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "请求内容太大");
    }
    let body = match bounded(
        request.into_body(),
        PASSWORD_MAX,
        "请求内容太大",
        "缺少 password 字段",
    )
    .await
    {
        Ok(x) => Zeroizing::new(x),
        Err(e) => return e,
    };
    // Borrow directly from the bounded payload, zeroize both owned buffers. No body/echo in error or logs.
    #[derive(serde::Deserialize)]
    struct Password<'a> {
        #[serde(borrow)]
        password: std::borrow::Cow<'a, str>,
    }
    let parsed = match serde_json::from_slice::<Password<'_>>(&body) {
        Ok(x) => x,
        Err(_) => return err(StatusCode::BAD_REQUEST, "缺少 password 字段"),
    };
    let password = Zeroizing::new(parsed.password.into_owned());
    let (reply, result) = oneshot::channel();
    let command = HttpCommand {
        lease,
        password,
        deadline: Instant::now() + Duration::from_secs(15),
        reply,
    };
    if !state.sessions.send_http(lease, command) {
        return err(
            StatusCode::CONFLICT,
            if state.sessions.current(lease) {
                BUSY
            } else {
                DISCONNECTED
            },
        );
    }
    match tokio::time::timeout(Duration::from_secs(16), result).await {
        Ok(Ok(Ok(()))) => Json(json!({"ok":true})).into_response(),
        Ok(Ok(Err(e))) => err(StatusCode::CONFLICT, &e),
        Ok(Err(_)) => err(StatusCode::CONFLICT, DISCONNECTED),
        Err(_) => err(StatusCode::CONFLICT, WAIT_TIMEOUT),
    }
}
pub fn banner_content_type(raw: Option<&str>) -> Option<&'static str> {
    match raw?.split(';').next()?.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}
pub fn banner_image_type(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}
pub async fn banner(State(state): State<AppState>, request: Request) -> Response {
    let lease = match authorize(&state, request.headers()) {
        Ok(x) => x,
        Err(e) => return e,
    };
    let mime = banner_content_type(
        request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    );
    let Some(mime) = mime else {
        return err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "服务器封面只支持 PNG、JPEG、WebP 或 GIF",
        );
    };
    if declared_length(request.headers()).is_some_and(|n| n > BANNER_MAX) {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "封面图片不能超过 5MB");
    }
    // Admit this generation before consuming a potentially 5 MiB body. Only one cover
    // per session may be buffered; waiting request bodies remain on the transport.
    let Some(f) = state.sessions.files(lease) else {
        return err(StatusCode::CONFLICT, "还没有连上服务器");
    };
    let Ok(_permit) = f.permit() else {
        return err(StatusCode::CONFLICT, "文件请求过多，请稍后重试");
    };
    let token = f.transfer.token();
    let Ok(_edit) = tokio::select!(biased;_=token.cancelled()=>return err(StatusCode::CONFLICT,DISCONNECTED),r=tokio::time::timeout(Duration::from_secs(15),f.banner_edit.lock())=>r)
    else {
        return err(StatusCode::CONFLICT, BUSY);
    };
    let read = bounded(
        request.into_body(),
        BANNER_MAX,
        "封面图片不能超过 5MB",
        "读取封面图片失败",
    );
    let data = match tokio::select! {
        biased;
        _ = token.cancelled() => return err(StatusCode::CONFLICT, DISCONNECTED),
        r = read => r,
    } {
        Ok(x) => x,
        Err(e) => return e,
    };
    if data.is_empty() {
        return err(StatusCode::BAD_REQUEST, "封面图片为空");
    }
    let Some(kind) = banner_image_type(&data) else {
        return err(StatusCode::UNSUPPORTED_MEDIA_TYPE, "封面图片格式不受支持");
    };
    if kind != mime {
        return err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "封面图片格式与 Content-Type 不一致",
        );
    }
    let old = f.banner();
    let target = banner_target(Some(&old));
    use rand_core::{OsRng, RngCore};
    let random = format!("{:016x}", OsRng.next_u64());
    let name = banner_file_name(
        mime,
        crate::storage::history::now_ms().max(0) as u64,
        &random,
    )
    .unwrap();
    let path = banner_path(&target.folder, &name).unwrap();
    let url = banner_url(&name, &target).unwrap();
    let bytes = bytes::Bytes::from(data);
    if let Err(e) =
        crate::session::files::upload_bytes(&f, target.cid, &path, bytes.clone(), false).await
    {
        return err(StatusCode::CONFLICT, &e.message());
    }
    if !state.sessions.lease_connected(lease) {
        return err(StatusCode::CONFLICT, DISCONNECTED);
    }
    match f
        .transfer
        .ack(
            "serveredit",
            &[("virtualserver_hostbanner_gfx_url", Some(&url))],
            false,
        )
        .await
    {
        Ok(()) if state.sessions.lease_connected(lease) => {
            // Public cache publication is part of the accepted edit, never upload staging.
            let key = f.banner_key(&url);
            let entry = crate::storage::banner::Entry {
                bytes,
                mime: mime.into(),
            };
            let current = state.sessions.clone();
            let _ = state
                .storage
                .banner
                .call(move |c| {
                    if current.lease_connected(lease) {
                        c.write(&key, entry);
                    }
                })
                .await;
            if !state.sessions.lease_connected(lease) {
                return err(StatusCode::CONFLICT, DISCONNECTED);
            }
            f.commit_banner(old, url);
            Json(json!({"ok":true})).into_response()
        }
        Ok(()) => err(StatusCode::CONFLICT, DISCONNECTED),
        Err(tsproto::file_transfer::Error::Refused(id, _)) => {
            // Definite refusal: remove only the unique file created by this operation, never the previous cover.
            let password = f.password(target.cid);
            let _ = f.transfer.delete(target.cid, &path, &password).await;
            err(
                StatusCode::CONFLICT,
                &server_edit_error(&id.to_string(), ""),
            )
        }
        Err(e) => err(StatusCode::CONFLICT, &e.message()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cover_admission_precedes_body_poll_and_disconnect_cancels_read() {
        let state = AppState::new(
            crate::security::Access::new(None, None, None).unwrap(),
            Default::default(),
        );
        let handle = state.sessions.register();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let request = || {
            let seen = seen.clone();
            let stream = futures_util::stream::poll_fn(move |_| {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::task::Poll::<Option<Result<bytes::Bytes, std::io::Error>>>::Pending
            });
            Request::builder()
                .header("x-file-token", handle.file_token())
                .header(header::CONTENT_TYPE, "image/png")
                .body(Body::from_stream(stream))
                .unwrap()
        };
        assert_eq!(
            banner(State(state.clone()), request()).await.status(),
            StatusCode::CONFLICT
        );
        let ft = state
            .sessions
            .transfer(std::net::Ipv4Addr::LOCALHOST.into(), |_| false);
        let files = crate::session::files::FileAccess::new(ft, "127.0.0.1");
        handle.attach_files(files.clone());
        handle.connected();
        let held: Vec<_> = std::iter::from_fn(|| files.permit().ok()).collect();
        assert_eq!(
            banner(State(state.clone()), request()).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(held);
        let reading = banner(State(state.clone()), request());
        tokio::pin!(reading);
        assert!(futures_util::poll!(&mut reading).is_pending());
        assert!(seen.load(std::sync::atomic::Ordering::SeqCst) > 0);
        assert!(files.banner_edit.try_lock().is_err());
        files.close().await;
        assert_eq!(reading.await.status(), StatusCode::CONFLICT);
        assert!(files.banner_edit.try_lock().is_ok());
        handle.unregister();
        state.storage.shutdown().await;
    }
    #[test]
    fn content_type_and_magic() {
        assert_eq!(
            banner_content_type(Some(" IMAGE/JPG; x=y")),
            Some("image/jpeg")
        );
        for (raw, expected) in [
            (Some("image/PNG; charset=binary"), Some("image/png")),
            (Some("image/jpeg"), Some("image/jpeg")),
            (Some("image/jpg"), Some("image/jpeg")),
            (Some("image/webp"), Some("image/webp")),
            (Some("image/gif"), Some("image/gif")),
            (Some("image/svg+xml"), None),
            (None, None),
        ] {
            assert_eq!(banner_content_type(raw), expected);
        }
        for (bytes, mime) in [
            (b"\xff\xd8\xff".as_slice(), "image/jpeg"),
            (b"\x89PNG\r\n\x1a\n", "image/png"),
            (b"GIF89a", "image/gif"),
            (b"RIFF1234WEBP", "image/webp"),
        ] {
            assert_eq!(banner_image_type(bytes), Some(mime));
        }
        assert!(banner_image_type(b"<svg></svg>").is_none());
        assert!(banner_image_type(b"not an image").is_none());
        assert_eq!(banner_image_type(b"\xff\xd8\xff\x00"), Some("image/jpeg"));
        assert_eq!(banner_image_type(b"RIFF0000WEBPVP8 "), Some("image/webp"));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerTarget {
    pub cid: u32,
    pub folder: String,
}
fn normalized_folder(raw: &str) -> Option<String> {
    let f = raw.trim();
    if f.is_empty() || f == "/" {
        return Some("/".into());
    }
    let f = f.trim_end_matches('/');
    if f.is_empty()
        || !f.starts_with('/')
        || f.len() > 200
        || f.contains('\\')
        || f.chars().any(char::is_control)
        || f.split('/').any(|p| matches!(p, "." | ".."))
    {
        return None;
    }
    Some(f.into())
}
fn plain_banner_name(name: &str) -> bool {
    (1..=150).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
fn decoded(s: &str) -> Option<String> {
    let plus = s.replace('+', " ");
    percent_encoding::percent_decode_str(&plus)
        .decode_utf8()
        .ok()
        .map(|v| v.into_owned())
}
pub fn banner_target(raw: Option<&str>) -> BannerTarget {
    fn parse(raw: &str) -> Option<BannerTarget> {
        let (scheme, rest) = raw.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("ts3image") {
            return None;
        }
        let (name, q) = rest.split_once('?')?;
        let name = decoded(name.trim())?;
        if name.is_empty()
            || name.len() > 150
            || matches!(name.as_str(), "." | "..")
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return None;
        }
        let mut cid = None;
        let mut folder = None;
        for item in q.split('&') {
            if let Some((k, v)) = item.split_once('=') {
                match k {
                    "channel" => cid = decoded(v)?.parse::<u32>().ok(),
                    "path" => folder = Some(decoded(v)?),
                    _ => {}
                }
            }
        }
        let cid = cid.filter(|v| *v > 0)?;
        let folder = normalized_folder(folder.as_deref().unwrap_or("/"))?;
        Some(BannerTarget { cid, folder })
    }
    raw.and_then(parse).unwrap_or_else(|| BannerTarget {
        cid: 1,
        folder: "/".into(),
    })
}
pub fn banner_file_name(mime: &str, now: u64, random: &str) -> Option<String> {
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    let suffix: String = random
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .collect();
    let suffix = if suffix.is_empty() {
        "cover"
    } else {
        suffix.as_str()
    };
    Some(format!("server-cover-{now}-{suffix}.{ext}"))
}
pub fn banner_path(folder: &str, name: &str) -> Option<String> {
    if !plain_banner_name(name) {
        return None;
    }
    let dir = normalized_folder(folder)?;
    Some(format!("{}/{}", dir.trim_end_matches('/'), name))
}
pub fn banner_url(name: &str, target: &BannerTarget) -> Option<String> {
    if !plain_banner_name(name) || target.cid == 0 {
        return None;
    }
    let folder = normalized_folder(&target.folder)?;
    const URL_SET: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'*');
    let path = if folder == "/" {
        folder
    } else {
        percent_encoding::utf8_percent_encode(&folder, URL_SET).to_string()
    };
    Some(format!(
        "ts3image://{name}?channel={}&path={path}",
        target.cid
    ))
}
pub fn server_edit_error(id: &str, message: &str) -> String {
    match id {
        "0" => String::new(),
        "2568" => "没有权限修改服务器设置".into(),
        _ => {
            if message.trim().is_empty() {
                format!("修改服务器设置失败（服务器错误 {id}）")
            } else {
                format!("修改服务器设置失败：{}", message.trim())
            }
        }
    }
}
#[cfg(test)]
mod helper_tests {
    use super::*;
    #[test]
    fn banner_target_or_default() {
        assert_eq!(
            banner_target(Some("ts3image://old-cover.png?channel=7&path=/PocketTS")),
            BannerTarget {
                cid: 7,
                folder: "/PocketTS".into()
            }
        );
        for bad in [
            None,
            Some(""),
            Some("https://example.com/cover.png"),
            Some("not-a-url"),
            Some("ts3image://x.png?channel=0&path=/"),
            Some("ts3image://x.png?channel=1&path=/../etc"),
        ] {
            assert_eq!(
                banner_target(bad),
                BannerTarget {
                    cid: 1,
                    folder: "/".into()
                }
            );
        }
    }
    #[test]
    fn banner_url_encodes_directory_roundtrip() {
        let name = "server-cover-123-abc123.png";
        assert_eq!(
            banner_url(
                name,
                &BannerTarget {
                    cid: 1,
                    folder: "/".into()
                }
            )
            .as_deref(),
            Some("ts3image://server-cover-123-abc123.png?channel=1&path=/")
        );
        let target = BannerTarget {
            cid: 7,
            folder: "/PocketTS/Cover Pics".into(),
        };
        let url = banner_url(name, &target).unwrap();
        assert!(url.contains("path=%2FPocketTS%2FCover%20Pics"));
        assert_eq!(banner_target(Some(&url)), target);
    }
    #[test]
    fn banner_filename_and_path_are_safe() {
        let n = banner_file_name("image/png", 123456789, "aZ09-!").unwrap();
        assert_eq!(n, "server-cover-123456789-aZ09.png");
        assert_eq!(banner_path("/", &n).unwrap(), format!("/{n}"));
        assert_eq!(
            banner_path("/PocketTS/", &n).unwrap(),
            format!("/PocketTS/{n}")
        );
        assert!(banner_path("/../etc", &n).is_none());
        assert!(banner_path("/", "../evil.png").is_none());
        assert!(
            banner_url(
                "../evil.png",
                &BannerTarget {
                    cid: 1,
                    folder: "/".into()
                }
            )
            .is_none()
        );
        assert!(
            banner_url(
                &n,
                &BannerTarget {
                    cid: 1,
                    folder: "/../etc".into()
                }
            )
            .is_none()
        );
        assert!(banner_file_name("image/svg+xml", 1, "abc").is_none());
    }
    #[test]
    fn serveredit_error_text_and_password_privacy() {
        assert_eq!(
            server_edit_error("2568", "permission"),
            "没有权限修改服务器设置"
        );
        assert_eq!(
            server_edit_error("1", "invalid parameter"),
            "修改服务器设置失败：invalid parameter"
        );
        assert_eq!(
            server_edit_error("99", ""),
            "修改服务器设置失败（服务器错误 99）"
        );
        assert_eq!(server_edit_error("0", "ok"), "");
        use crate::session::server_settings::password_error;
        assert_eq!(password_error("2568"), "没有权限修改服务器设置");
        assert_eq!(password_error("99"), "修改服务器密码失败（服务器错误 99）");
        assert_eq!(password_error("0"), "");
    }
}
