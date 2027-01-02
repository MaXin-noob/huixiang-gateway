use super::{keys, net::Net, proto::*};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE},
};
use reqwest::{Method, header::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use zeroize::{ZeroizeOnDrop, Zeroizing};
#[derive(Clone, Serialize, Deserialize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub token: String,
    pub username: String,
    #[serde(default)]
    pub email: String,
    pub sync_key: Option<String>,
    pub bookmark_key_error: Option<String>,
    pub voice_material: Option<String>,
    pub voice_material_error: Option<String>,
}
impl Saved {
    pub fn valid_shape(&self) -> bool {
        !self.token.trim().is_empty()
            && self.token.len() <= 8192
            && self.username.len() <= 1024
            && self.email.len() <= 320
            && self
                .sync_key
                .as_ref()
                .is_none_or(|k| k.len() <= 4096 && STANDARD.decode(k).is_ok())
    }
}
pub async fn login(
    net: &Net,
    email: String,
    pwd: Zeroizing<String>,
    otp: Zeroizing<String>,
    device: String,
) -> R<Saved> {
    let email = email.trim().to_owned();
    if email.is_empty() || pwd.is_empty() {
        return Err("INPUT_REQUIRED".into());
    }
    if email.len() > 320 || pwd.len() > 4096 || otp.len() > 64 {
        return Err("INPUT_INVALID".into());
    }
    let permit = net
        .kdf
        .clone()
        .try_acquire_owned()
        .map_err(|_| "MYTS_UNAVAILABLE")?;
    let addr = email.clone();
    let (digest, key) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        (
            Zeroizing::new(STANDARD.encode(&*keys::derive(&addr, &pwd, "ts3Login", 48))),
            keys::derive(&addr, &pwd, "ts3Encryption", 32),
        )
    })
    .await
    .map_err(|_| "MYTS_UNAVAILABLE")?;
    let f = net
        .rpc(
            "authentication",
            "login",
            [
                string(1, &email),
                string(2, &digest),
                int(3, 0),
                int(4, 0),
                int(5, 1),
                string(6, otp.trim()),
                string(7, &device),
                string(9, "回响 Android"),
            ]
            .concat(),
        )
        .await?;
    if f.n(5) != Some(200) {
        return Err(format!("MYTS_{}", f.n(5).unwrap_or(0)));
    }
    if f.s(2).trim().is_empty() || f.s(2).len() > 8192 {
        return Err("MYTS_NO_SESSION".into());
    }
    let key = f
        .b(1)
        .filter(|b| !b.is_empty())
        .ok_or_else(|| "BOOKMARK_KEY_MISSING".to_string())
        .and_then(|v| keys::unlock(&key, v));
    let material = (|| -> R<Option<String>> {
        let mut out = Zeroizing::new(vec![]);
        for n in 9..=11 {
            let mut it = f.items(n);
            if let Some(b) = it.next() {
                if it.next().is_some() || b.len() > 65536 {
                    return Err("MYTS_VOICE_MATERIAL_INVALID".into());
                }
                Fields::parse(b).map_err(|_| "MYTS_VOICE_MATERIAL_INVALID")?;
                out.extend(bytes(n, b))
            }
        }
        Ok((!out.is_empty()).then(|| STANDARD.encode(&*out)))
    })();
    let saved = Saved {
        token: f.s(2).into(),
        username: f.s(8).into(),
        email,
        sync_key: key.as_ref().ok().cloned(),
        bookmark_key_error: key.err(),
        voice_material: material.as_ref().ok().cloned().flatten(),
        voice_material_error: material.err(),
    };
    if !saved.valid_shape() {
        return Err("MYTS_INVALID_REPLY".into());
    }
    Ok(saved)
}
pub async fn valid(net: &Net, s: &Saved) -> R<bool> {
    match net
        .rpc("authentication", "session", string(1, &s.token))
        .await?
        .n(1)
    {
        Some(102) => Ok(true),
        Some(103) => Ok(false),
        _ => Err("MYTS_INVALID_REPLY".into()),
    }
}
pub fn avatar_url(url: &str) -> bool {
    url.len() <= 4096
        && url::Url::parse(url).is_ok_and(|u| {
            u.scheme() == "https"
                && u.username().is_empty()
                && u.password().is_none()
                && u.fragment().is_none()
                && u.port_or_known_default() == Some(443)
                && u.path().len() > 1
                && u.host_str().is_some_and(|h| {
                    h == "storage.googleapis.com" || h.ends_with(".storage.googleapis.com")
                })
        })
}
pub async fn profile(net: &Net, s: &Saved) -> R<(String, String, String)> {
    let f = net
        .rpc(
            "user",
            "getAccountData",
            [string(1, &s.token), int(2, 1), int(2, 3)].concat(),
        )
        .await?;
    let rc = f.sub(1)?;
    if rc.n(1) != Some(1) {
        return Err(format!("PROFILE_{}", rc.n(3).unwrap_or(0)));
    }
    let mut avatar = String::new();
    if let Ok(av) = f.sub(5) {
        for b in av.items(1) {
            let a = Fields::parse(b)?;
            if a.n(1) == Some(2) && avatar_url(a.s(2)) {
                avatar = a.s(2).into();
                break;
            }
        }
    }
    Ok((f.s(2).into(), f.s(3).into(), avatar))
}
pub async fn set_avatar(net: &Net, s: &Saved, png: Option<Vec<u8>>) -> R<()> {
    let Some(png) = png else {
        let r = net
            .rpc(
                "user",
                "requestDeleteAvatar",
                [string(1, &s.token), int(2, 2)].concat(),
            )
            .await?;
        return (r.n(1) == Some(1))
            .then_some(())
            .ok_or("AVATAR_DELETE".into());
    };
    if !(24..=524288).contains(&png.len())
        || !png.starts_with(b"\x89PNG\r\n\x1a\n")
        || &png[12..16] != b"IHDR"
        || ![16, 20]
            .iter()
            .all(|&i| (1..=320).contains(&u32::from_be_bytes(png[i..i + 4].try_into().unwrap())))
    {
        return Err("AVATAR_IMAGE".into());
    }
    let name = STANDARD
        .encode(Sha256::digest(&png))
        .replace(['+', '/', '='], "");
    let r = net
        .rpc(
            "user",
            "requestAvatarSignedUrl",
            [string(1, &s.token), string(2, &name)].concat(),
        )
        .await?;
    if r.sub(1)?.n(1) != Some(1) {
        return Err("AVATAR_AUTH".into());
    }
    let a = r.sub(2)?;
    if r.items(2).count() != 1 || a.s(1) != name {
        return Err("AVATAR_REPLY".into());
    }
    if !avatar_url(a.s(2)) {
        return Err("AVATAR_HOST".into());
    }
    let mut h = HeaderMap::new();
    h.insert("content-type", "text/plain".parse().unwrap());
    let u = net.request(Method::PUT, a.s(2), h, Some(png)).await?;
    if !(200..300).contains(&u.status) {
        return Err(format!("AVATAR_HTTP_{}", u.status));
    }
    let r = net
        .rpc(
            "user",
            "requestUploadAvatar",
            [
                string(1, &s.token),
                bytes(2, &[int(1, 2), string(2, &name)].concat()),
            ]
            .concat(),
        )
        .await?;
    (r.n(1) == Some(1))
        .then_some(())
        .ok_or("AVATAR_SAVE".into())
}
pub fn official(d: &str) -> bool {
    let Some((h, t)) = d.split_once('.') else {
        return false;
    };
    matches!(t, "tmspk.net" | "teamspeak.com")
        && (h == "chat"
            || h.strip_prefix("chat-")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
}
pub fn chat_id(s: &str) -> bool {
    s.len() <= 512
        && s.starts_with('@')
        && s.split_once(':')
            .is_some_and(|(n, d)| n.len() > 1 && official(d))
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "/?#".contains(c))
}
fn readable(v: &str) -> Option<&str> {
    let s = v.trim();
    if s.is_empty() || s.len() > 512 || s.chars().any(char::is_control) || s.starts_with(['{', '['])
    {
        return None;
    }
    for engine in [&STANDARD, &URL_SAFE] {
        if let Ok(b) = engine.decode(s)
            && String::from_utf8_lossy(&b)
                .trim_start()
                .starts_with(['{', '['])
        {
            return None;
        }
    }
    Some(s)
}
pub async fn contacts(net: &Net, s: &Saved) -> R<(Vec<Value>, Vec<String>)> {
    let r = net
        .rpc("tschat", "getContactList", string(1, &s.token))
        .await?;
    let rc = r.sub(2)?.n(1).unwrap_or(0);
    if rc != 1 {
        return Err(format!("CONTACTS_{rc}"));
    }
    let mut out = vec![];
    let mut lookups = vec![];
    for b in r.items(1) {
        let c = Fields::parse(b)?;
        let id = c.s(1);
        let m = c.s(3);
        if readable(c.s(2)).is_none() && chat_id(m) && lookups.len() < 256 {
            lookups.push(m.to_string())
        }
        let name = readable(c.s(2))
            .or(readable(id))
            .unwrap_or("TeamSpeak 好友");
        out.push(json!({"id":if id.is_empty(){m}else{id},"name":name,"subtitle":readable(id).filter(|v|*v!=name).unwrap_or(""),"matrixId":m}));
    }
    Ok((out, lookups))
}
pub async fn contact_name(net: &Net, id: &str) -> Option<String> {
    if !chat_id(id) {
        return None;
    }
    let domain = id.split_once(':')?.1;
    let mut h = HeaderMap::new();
    h.insert("user-agent", "Go-http-client/1.1".parse().ok()?);
    let r = net
        .request(
            Method::GET,
            &format!(
                "https://{domain}/_matrix/client/r0/profile/{}/displayname",
                super::routes::quote(id)
            ),
            h,
            None,
        )
        .await
        .ok()?;
    if r.status != 200 {
        return None;
    }
    let j: Value = serde_json::from_slice(&r.body).ok()?;
    readable(j["displayname"].as_str()?).map(str::to_string)
}
#[derive(Clone, ZeroizeOnDrop)]
pub struct Synced {
    pub id: String,
    pub name: String,
    pub nickname: String,
    pub ts6_uid: String,
    pub encoded: String,
}
pub enum Collection {
    Bookmarks(Vec<Value>),
    Identities(Vec<Synced>),
}
pub async fn collection(net: &Net, s: &Saved, ids: bool) -> R<Collection> {
    let k = Zeroizing::new(
        STANDARD
            .decode(s.sync_key.as_ref().ok_or_else(|| {
                s.bookmark_key_error
                    .clone()
                    .unwrap_or_else(|| "BOOKMARK_KEY_REQUIRED".into())
            })?)
            .map_err(|_| "BOOKMARK_KEY_AUTH")?,
    );
    let nil = "00000000-0000-0000-0000-000000000000";
    let mut req = string(1, &s.token);
    if ids {
        req.extend(bytes(2, &[int(1, 1), string(2, nil)].concat()));
        req.extend(string(3, nil))
    } else {
        req.extend(bytes(2, &int(1, 0)))
    }
    req.extend(int(4, 1));
    let f = net
        .rpc("synchronization", "requestServerItems", req)
        .await?;
    let rc = f.n(1).unwrap_or(0);
    if !(300..=if ids { 302 } else { 301 }).contains(&rc) {
        return Err(format!(
            "{}_SYNC_{rc}",
            if ids { "IDENTITY" } else { "BOOKMARK" }
        ));
    }
    let bad = if ids {
        "IDENTITY_INVALID_REPLY"
    } else {
        "BOOKMARK_INVALID_REPLY"
    };
    let mut bookmarks = vec![];
    let mut identities = vec![];
    let mut seen = HashSet::new();
    let mut groups = 0;
    for item in f.items(2) {
        let g = Fields::parse(item)?;
        if g.n(1).unwrap_or(0) != u64::from(ids) {
            continue;
        }
        groups += 1;
        for b in g.items(3) {
            let d = Fields::parse(b)?;
            if d.n(4).unwrap_or(0) != 0 {
                continue;
            }
            let id = d.s(1);
            if id.is_empty() || id.len() > 128 || seen.len() >= 4096 || !seen.insert(id.to_string())
            {
                return Err(bad.into());
            }
            let p = keys::open_item(&k, d.b(3).ok_or(bad)?)?;
            let a = Fields::parse(&p)?;
            if a.s(2) != id {
                return Err(bad.into());
            }
            if ids {
                if a.n(6) != Some(1) {
                    return Err(bad.into());
                }
                let v = a.sub(17)?;
                let e = v.s(1);
                if e.len() > 4096 || v.s(2).len() > 1024 || v.s(3).len() > 1024 {
                    return Err(bad.into());
                }
                let identity =
                    tsproto::handshake::identity::Identity::import(e).map_err(|_| bad)?;
                identities.push(Synced {
                    id: id.into(),
                    name: v.s(2).into(),
                    nickname: v.s(3).into(),
                    ts6_uid: STANDARD.encode(Sha256::digest(identity.public_key_string.as_bytes())),
                    encoded: e.into(),
                })
            } else {
                if a.b(16).is_none() {
                    continue;
                }
                let v = a.sub(16)?;
                let h = v.s(2).trim();
                if h.is_empty() {
                    continue;
                }
                if h.len() > 512
                    || h.contains(['/', '?', '#', '@'])
                    || h.chars().any(char::is_whitespace)
                {
                    return Err(bad.into());
                }
                let h = tsproto::address::resolver::parse(h).ok_or(bad)?;
                let port = match h.port {
                    Some(p) => p,
                    None => u16::try_from(v.n(3).unwrap_or(9987))
                        .ok()
                        .filter(|p| *p > 0)
                        .ok_or(bad)?,
                };
                let host = if h.host.contains(':') {
                    format!("[{}]", h.host)
                } else {
                    h.host
                };
                let addr = if port == 9987 {
                    host
                } else {
                    format!("{host}:{port}")
                };
                if v.s(1).len() > 1024 || v.s(4).len() > 1024 || v.s(7).len() > 4096 {
                    return Err(bad.into());
                }
                bookmarks.push(json!({"id":id,"name":v.s(1),"address":addr,"nickname":v.s(4),"password":v.s(7)}))
            }
        }
    }
    if ids && groups != 1 {
        return Err(bad.into());
    }
    Ok(if ids {
        Collection::Identities(identities)
    } else {
        Collection::Bookmarks(bookmarks)
    })
}
pub async fn chat_creds(net: &Net, s: &Saved) -> R<(String, String, Zeroizing<String>)> {
    let f = net
        .rpc("tschat", "createAccount", string(1, &s.token))
        .await?;
    let status = f.sub(1)?.n(1).unwrap_or(0);
    if status != 1 {
        return Err(format!("MYTS_CHAT_{status}"));
    }
    let c = f.sub(2)?;
    let d = c.s(1);
    let n = c.s(2);
    let p = c.s(3);
    let id = if n.starts_with('@') && n.contains(':') {
        n.to_owned()
    } else {
        format!("@{}:{d}", n.trim_start_matches('@'))
    };
    if !official(d)
        || !chat_id(&id)
        || !id.ends_with(&format!(":{d}"))
        || p.is_empty()
        || p.len() > 4096
    {
        return Err("MYTS_CHAT_INVALID_CREDENTIALS".into());
    }
    Ok((d.into(), id, Zeroizing::new(p.into())))
}
