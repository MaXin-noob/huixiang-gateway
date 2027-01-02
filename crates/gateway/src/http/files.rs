//! HTTP file bytes never go through WebSocket or disk. Leases pin the transfer to the current authenticated session.
use crate::{
    security::validation::{file_path, is_plain_name},
    session::files::{FileAccess, media_type},
    state::AppState,
    storage::banner,
};
use axum::{
    body::Body,
    extract::{Path, RawQuery, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream};
use std::{collections::HashMap, time::Duration};
use tokio::sync::OwnedSemaphorePermit;
use tsproto::file_transfer::{
    Error, FILE_EXISTS, FILE_NOT_FOUND, INVALID_PATH, MAX_FILE, SMALL_FILE,
};
const IO: Duration = Duration::from_secs(120);
fn failure(e: Error) -> Response {
    let code = match e {
        Error::Timeout => StatusCode::GATEWAY_TIMEOUT,
        Error::Limit => StatusCode::PAYLOAD_TOO_LARGE,
        Error::Folder => StatusCode::BAD_REQUEST,
        Error::Refused(FILE_EXISTS, _) => StatusCode::CONFLICT,
        Error::Refused(FILE_NOT_FOUND | INVALID_PATH, _) => StatusCode::NOT_FOUND,
        _ => StatusCode::BAD_GATEWAY,
    };
    (code, e.message()).into_response()
}
fn access(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(FileAccess, OwnedSemaphorePermit), Response> {
    if !state.access.origin_allowed(headers) {
        return Err((StatusCode::FORBIDDEN, "origin not allowed").into_response());
    }
    let f = headers
        .get("x-file-token")
        .and_then(|v| v.to_str().ok())
        .and_then(|t| state.sessions.file_connection(t))
        .and_then(|lease| state.sessions.files(lease))
        .ok_or_else(|| {
            (StatusCode::UNAUTHORIZED, "会话已结束，刷新页面再连一次").into_response()
        })?;
    let permit = f.permit().map_err(failure)?;
    Ok((f, permit))
}
fn params(raw: Option<String>) -> HashMap<String, String> {
    fn decode(s: &str) -> Option<String> {
        percent_encoding::percent_decode_str(&s.replace('+', " "))
            .decode_utf8()
            .ok()
            .map(|s| s.into_owned())
    }
    raw.unwrap_or_default()
        .split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            Some((decode(k)?, decode(v)?))
        })
        .collect()
}
fn target(p: &HashMap<String, String>, msg: &str) -> Result<(u32, String), Response> {
    let cid = p
        .get("cid")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0);
    let path = file_path(p.get("path").map(String::as_str))
        .filter(|p| p != "/" && !p.chars().any(char::is_control));
    match (cid, path) {
        (Some(c), Some(p)) => Ok((c, p)),
        _ => Err((StatusCode::BAD_REQUEST, msg.to_owned()).into_response()),
    }
}
fn parent(path: &str) -> (&str, &str) {
    let (p, n) = path.rsplit_once('/').unwrap_or(("", path));
    (if p.is_empty() { "/" } else { p }, n)
}
fn response(size: u64, body: Body) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
        ],
        body,
    )
        .into_response()
}
pub async fn download(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (f, permit) = match access(&s, &headers) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let (cid, path) = match target(&params(query), "缺少文件路径") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let password = f.password(cid);
    let (dir, name) = parent(&path);
    let list = match f.transfer.list(cid, dir, &password).await {
        Ok(v) => v,
        Err(e) => return failure(e),
    };
    let Some(entry) = list.into_iter().find(|e| e.name == name) else {
        return failure(Error::Refused(FILE_NOT_FOUND, String::new()));
    };
    if entry.folder {
        return failure(Error::Folder);
    }
    let Some(size) = entry.size else {
        return failure(Error::InvalidMetadata);
    };
    if size > MAX_FILE {
        return failure(Error::Limit);
    }
    let down = match f
        .transfer
        .download(cid, &path, &password, MAX_FILE, Some(size))
        .await
    {
        Ok(v) => v,
        Err(e) => return failure(e),
    };
    if size <= SMALL_FILE {
        match down.collect(SMALL_FILE).await {
            Ok(data) if data.len() as u64 == size => response(size, Body::from(data)),
            Ok(_) => failure(Error::EarlyEof),
            Err(e) => failure(e),
        }
    } else {
        // If the client disconnects Hyper drops the body, dropping TCP and sending ftstop.
        // An error after headers aborts the fixed-length stream, never appends an error payload.
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(2);
        let token = f.transfer.token();
        f.tasks.spawn(async move{
            let _permit=permit;let mut down=down;
            loop {
                let next=tokio::select!{biased;_=token.cancelled()=>{let _=tx.try_send(Err(std::io::Error::other("session closed")));break;},_=tx.closed()=>break,r=down.read()=>r};
                match next {
                    Ok(Some(b))=>{let sent=tokio::select!{biased;_=token.cancelled()=>false,r=tokio::time::timeout(IO,tx.send(Ok(b)))=>matches!(r,Ok(Ok(())))};if !sent{break;}},
                    Ok(None)=>break,
                    Err(e)=>{tracing::warn!(reason=%e.message(),"file response interrupted");let _=tx.try_send(Err(std::io::Error::other(e.message())));break;}
                }
            }
        });
        let stream = stream::unfold(rx, |mut rx| async { rx.recv().await.map(|b| (b, rx)) });
        response(size, Body::from_stream(stream))
    }
}
pub async fn upload(
    State(s): State<AppState>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Response {
    let (f, _permit) = match access(&s, request.headers()) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let p = params(query);
    let (cid, path) = match target(&p, "缺少文件路径") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(size) = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<u64>().ok())
    else {
        return (StatusCode::LENGTH_REQUIRED, "缺少 Content-Length").into_response();
    };
    if size > MAX_FILE {
        return failure(Error::Limit);
    }
    let overwrite = p.get("overwrite").is_some_and(|s| s == "1" || s == "true");
    let token = f.transfer.token();
    let Ok(_mutation) = tokio::select!(biased;_=token.cancelled()=>return failure(Error::Closed),r=tokio::time::timeout(Duration::from_secs(15),f.mutations.lock())=>r)
    else {
        return failure(Error::Busy);
    };
    let password = f.password(cid);
    let mut up = match f
        .transfer
        .upload(cid, &path, &password, size, overwrite)
        .await
    {
        Ok(v) => v,
        Err(e) => return failure(e),
    };
    drop(_mutation);
    let mut body = request.into_body().into_data_stream();
    while up.remaining() > 0 {
        let next = tokio::select! {biased;_=token.cancelled()=>return failure(Error::Closed),r=tokio::time::timeout(IO,body.next())=>r};
        let b = match next {
            Ok(Some(Ok(b))) => b,
            Ok(Some(Err(_))) | Ok(None) => return failure(Error::EarlyEof),
            Err(_) => return failure(Error::Timeout),
        };
        if b.is_empty() {
            continue;
        }
        if let Err(e) = up.write(&b).await {
            return failure(e);
        }
    }
    match up.finish().await {
        Ok(()) => "ok".into_response(),
        Err(e) => failure(e),
    }
}
enum Mutation {
    Delete,
    Mkdir,
    Rename,
}
async fn mutate(
    s: AppState,
    query: Option<String>,
    headers: HeaderMap,
    action: Mutation,
) -> Response {
    let (f, _permit) = match access(&s, &headers) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let p = params(query);
    let (cid, path) = match target(
        &p,
        if matches!(action, Mutation::Mkdir) {
            "缺少目录路径"
        } else if matches!(action, Mutation::Rename) {
            "缺少文件路径或文件名不合法"
        } else {
            "缺少文件路径"
        },
    ) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let name = p.get("name").map(|s| s.trim()).unwrap_or("");
    if matches!(action, Mutation::Rename)
        && (!is_plain_name(name) || name.contains('\\') || name.chars().any(char::is_control))
    {
        return (StatusCode::BAD_REQUEST, "缺少文件路径或文件名不合法").into_response();
    }
    let token = f.transfer.token();
    let Ok(_mutation) = tokio::select!(biased;_=token.cancelled()=>return failure(Error::Closed),r=tokio::time::timeout(Duration::from_secs(15),f.mutations.lock())=>r)
    else {
        return failure(Error::Busy);
    };
    let password = f.password(cid);
    let result = match action {
        Mutation::Delete => f.transfer.delete(cid, &path, &password).await,
        Mutation::Mkdir => f.transfer.mkdir(cid, &path, &password).await,
        Mutation::Rename => {
            let (dir, _) = parent(&path);
            let entries = match f.transfer.list(cid, dir, &password).await {
                Ok(v) => v,
                Err(e) => return failure(e),
            };
            if entries.iter().any(|e| e.name == name) {
                return failure(Error::Refused(FILE_EXISTS, String::new()));
            }
            let to = format!("{}/{}", dir.trim_end_matches('/'), name);
            f.transfer.rename(cid, &path, &to, &password).await
        }
    };
    match result {
        Ok(()) => "ok".into_response(),
        Err(e) => failure(e),
    }
}
pub async fn delete(State(s): State<AppState>, RawQuery(q): RawQuery, h: HeaderMap) -> Response {
    mutate(s, q, h, Mutation::Delete).await
}
pub async fn mkdir(State(s): State<AppState>, RawQuery(q): RawQuery, h: HeaderMap) -> Response {
    mutate(s, q, h, Mutation::Mkdir).await
}
pub async fn rename(State(s): State<AppState>, RawQuery(q): RawQuery, h: HeaderMap) -> Response {
    mutate(s, q, h, Mutation::Rename).await
}
fn letters(raw: &[u8]) -> String {
    raw.iter()
        .flat_map(|b| [char::from(b'a' + (b >> 4)), char::from(b'a' + (b & 15))])
        .collect()
}
pub fn avatar_paths(uid: &str, server_name: &str) -> Vec<String> {
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    };
    use sha2::{Digest, Sha256};
    let mut names = vec![];
    let mut push = |name: String| {
        let name = format!("/avatar_{name}");
        if !names.contains(&name) {
            names.push(name);
        }
    };
    if (32..=128).contains(&server_name.len())
        && server_name.bytes().all(|b| (b'a'..=b'p').contains(&b))
    {
        push(server_name.into());
    }
    if (20..=90).contains(&uid.len())
        && uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        && let Ok(raw) = STANDARD
            .decode(uid)
            .or_else(|_| STANDARD_NO_PAD.decode(uid))
    {
        if raw.len() >= 16 {
            push(letters(&raw));
        }
        push(letters(&Sha256::digest(uid.as_bytes())));
        if raw.len() >= 16 {
            push(letters(&Sha256::digest(raw)));
        }
    }
    names
}
fn picture(e: banner::Entry) -> Response {
    let mut response = ([(header::CONTENT_TYPE, e.mime)], e.bytes).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "public, max-age=86400, immutable".parse().unwrap(),
    );
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        "sandbox; default-src 'none'".parse().unwrap(),
    );
    response
}
async fn media(s: AppState, token: String, id: String, icon: bool) -> Response {
    let missing = || {
        (
            StatusCode::NOT_FOUND,
            if icon { "no icon" } else { "no avatar" },
        )
            .into_response()
    };
    let Some(lease) = s
        .sessions
        .avatar_session(&token)
        .filter(|l| s.sessions.lease_connected(*l))
    else {
        return missing();
    };
    let Some(f) = s.sessions.files(lease) else {
        return missing();
    };
    let Ok(_permit) = f.permit() else {
        return missing();
    };
    let (key, paths, max) = if icon {
        let Some(id) = id.parse::<u32>().ok().filter(|v| *v >= 1000) else {
            return missing();
        };
        let path = format!("/icon_{id}");
        (format!("icon:{path}"), vec![path], 1024 * 1024)
    } else {
        let Some(a) = id.parse::<u32>().ok().and_then(|id| f.avatar(id)) else {
            return missing();
        };
        (
            format!("{}|{}", a.uid, a.flag),
            avatar_paths(&a.uid, &a.name),
            4 * 1024 * 1024,
        )
    };
    if let Some(e) = f.cached_media(&key) {
        return if s.sessions.lease_connected(lease) {
            picture(e)
        } else {
            missing()
        };
    }
    for p in paths {
        if !s.sessions.lease_connected(lease) {
            return missing();
        }
        let data = match f.transfer.download(0, &p, "", max, None).await {
            Ok(d) => match d.collect(max).await {
                Ok(b) => b,
                Err(_) => continue,
            },
            Err(_) => continue,
        };
        let Some(mime) = media_type(&data, icon) else {
            continue;
        };
        if !s.sessions.lease_connected(lease) {
            return missing();
        }
        let e = banner::Entry {
            bytes: data,
            mime: mime.into(),
        };
        f.remember_media(key, e.clone());
        return picture(e);
    }
    missing()
}
pub async fn avatar(
    State(s): State<AppState>,
    Path((token, id)): Path<(String, String)>,
) -> Response {
    media(s, token, id, false).await
}
pub async fn icon(
    State(s): State<AppState>,
    Path((token, id)): Path<(String, String)>,
) -> Response {
    media(s, token, id, true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avatar_filename_and_media_path_validation() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let raw = [0u8; 20];
        let uid = STANDARD.encode(raw);
        let names = avatar_paths(&uid, &"b".repeat(32));
        assert_eq!(names.len(), 4);
        assert_eq!(names[0], format!("/avatar_{}", "b".repeat(32)));
        assert_eq!(names[1], format!("/avatar_{}", "a".repeat(40)));
        assert!(avatar_paths("bad", "../invalid").is_empty());
        assert_eq!(
            crate::session::files::picture_path("ts3image://a%20b.png?channel=7&path=%2FPocketTS"),
            Some((7, "/PocketTS/a b.png".into()))
        );
        for invalid in [
            "ts3image://..%2Fevil?channel=1",
            "ts3image://file?channel=0",
            "ts3image://file?channel=1&path=/../etc",
            "https://example.com/a.png",
        ] {
            assert!(crate::session::files::picture_path(invalid).is_none());
        }
        assert_eq!(
            media_type(b"<svg xmlns='x'></svg>", true),
            Some("image/svg+xml")
        );
        assert!(media_type(b"<svg xmlns='x'></svg>", false).is_none());
        assert!(file_path(Some("/a\\..\\file")).is_none());
    }
}
