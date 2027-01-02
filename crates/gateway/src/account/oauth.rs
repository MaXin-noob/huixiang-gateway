use super::routes::{cookie, current_username, remember_id, with_cookie};
use super::{
    keys,
    myts::Saved,
    net::Net,
    proto::R,
    runtime::{db, has_db, random},
};
use crate::{
    state::AppState,
    storage::auth::{Binding, MapayBinding, StateRow, new_state_token},
};
use axum::{
    Json,
    extract::{OriginalUri, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;
pub struct Config {
    pub origin: String,
    pub ttl: i64,
    pub key: Option<Zeroizing<Vec<u8>>>,
    pub github: Option<(String, Zeroizing<String>, String)>,
    pub mapay: Option<(String, Zeroizing<String>, String, String)>,
    flows: Mutex<HashMap<String, Flow>>,
}
struct Flow {
    proof: String,
    exp: i64,
    pending: bool,
    outcome: Option<(String, Option<String>)>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            origin: "https://ts.xinmouren.cn".into(),
            ttl: 300,
            key: None,
            github: None,
            mapay: None,
            flows: Default::default(),
        }
    }
}
fn trusted(s: &str) -> bool {
    url::Url::parse(s).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
    })
}
impl Config {
    pub fn from_env() -> Self {
        Self::from_source(|k| std::env::var(k).ok())
    }
    pub fn from_source(read: impl Fn(&str) -> Option<String>) -> Self {
        let get = |k| read(k).unwrap_or_default().trim().to_string();
        let mut c = Self::default();
        let o = get("WEB_APP_ORIGIN");
        if trusted(&o) {
            c.origin = o.trim_end_matches('/').into()
        }
        c.ttl = get("AUTH_STATE_TTL_SECONDS")
            .parse::<i64>()
            .unwrap_or(300)
            .clamp(30, 3600);
        c.key = STANDARD
            .decode(get("AUTH_ENCRYPTION_KEY"))
            .ok()
            .filter(|v| v.len() == 32)
            .map(Zeroizing::new);
        let (id, sec, r) = (
            get("GITHUB_CLIENT_ID"),
            get("GITHUB_CLIENT_SECRET"),
            get("GITHUB_REDIRECT_URI"),
        );
        if c.key.is_some() && !id.is_empty() && !sec.is_empty() && trusted(&r) {
            c.github = Some((id, Zeroizing::new(sec), r))
        }
        let (id, sec, mut r, mut base) = (
            get("MAPAY_APPID"),
            get("MAPAY_APPKEY"),
            get("MAPAY_REDIRECT_URI"),
            get("MAPAY_API_BASE"),
        );
        if r.is_empty() {
            r = "https://ts.server.xinmouren.cn/auth/mapay/callback".into()
        }
        if base.is_empty() {
            base = "https://login.mapay.cn".into()
        }
        if c.key.is_some() && !id.is_empty() && !sec.is_empty() && trusted(&r) && trusted(&base) {
            c.mapay = Some((
                id,
                Zeroizing::new(sec),
                r,
                base.trim_end_matches('/').into(),
            ))
        }
        c
    }
}
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn redirect(s: &str) -> Response {
    match axum::http::HeaderValue::from_str(s) {
        Ok(v) => (StatusCode::FOUND, [(header::LOCATION, v)]).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
fn link(c: &Config, gh: bool, bind: bool, result: &str, prov: Option<&str>) -> String {
    format!(
        "{}/?{}_{}={result}{}",
        c.origin,
        if gh { "github" } else { "mapay" },
        if bind { "bind" } else { "login" },
        prov.map(|p| format!("&mapay_type={p}")).unwrap_or_default()
    )
}
fn norm(p: Option<&String>) -> Option<String> {
    p.map(|s| s.trim().to_lowercase())
        .filter(|s| matches!(s.as_str(), "qq" | "wx" | "alipay"))
}
fn query(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().copied())
        .finish()
}
fn flowname(state: &str) -> String {
    format!("hx_oauth_{}", state.get(..16).unwrap_or(""))
}
fn flowcookie(h: &HeaderMap, state: &str, proof: &str, age: i64) -> String {
    format!(
        "{}={proof}; Path=/auth/; HttpOnly; SameSite=Lax; Max-Age={age}{}",
        flowname(state),
        super::routes::secure(h)
    )
}
async fn api(net: &Net, m: Method, url: &str, h: HeaderMap, body: Option<Vec<u8>>) -> R<Value> {
    let mut h = h;
    h.insert(header::USER_AGENT, "huixiang-gateway".parse().unwrap());
    let r = net.request(m, url, h, body).await?;
    if !(200..300).contains(&r.status) {
        return Err("PROVIDER".into());
    }
    serde_json::from_slice(&r.body).map_err(|_| "PROVIDER".into())
}
async fn mapay_api(net: &Net, c: &Config, op: &str, p: &str, k: &str, v: &str) -> R<Value> {
    let (id, key, _, base) = c.mapay.as_ref().ok_or("PROVIDER")?;
    let u = format!(
        "{base}/connect.php?{}",
        query(&[
            ("act", op),
            ("appid", id),
            ("appkey", key),
            ("type", p),
            (k, v)
        ])
    );
    let mut h = HeaderMap::new();
    h.insert(header::ACCEPT, "application/json".parse().unwrap());
    let r = api(net, Method::GET, &u, h, None).await?;
    if r["code"].as_i64() != Some(0) {
        return Err("PROVIDER".into());
    }
    Ok(r)
}
pub async fn start(
    State(s): State<AppState>,
    OriginalUri(u): OriginalUri,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let c = &s.accounts.provider;
    let gh = u.path().starts_with("/auth/github/");
    let bind = u.path().contains("/bind/");
    let p = if gh { None } else { norm(q.get("type")) };
    let err = |e| redirect(&link(c, gh, bind, e, p.as_deref()));
    if !gh && p.is_none() {
        return err("error");
    }
    if (if gh {
        c.github.is_none()
    } else {
        c.mapay.is_none()
    }) || !has_db(&s.storage).await
    {
        return if gh && !bind {
            (StatusCode::SERVICE_UNAVAILABLE, "GitHub 登录未配置").into_response()
        } else {
            err("error")
        };
    }
    let mut account_ref = None;
    if bind {
        if s.accounts.ttl.is_zero() {
            return err("disabled");
        }
        account_ref = remember_id(&h)
            .filter(|id| s.accounts.get(id).is_some())
            .map(str::to_string);
        if account_ref.is_none() {
            return err("login");
        }
    }
    let state = new_state_token();
    let age = if gh { c.ttl } else { c.ttl.max(600) };
    let exp = now() + age * 1000;
    let row = StateRow {
        state: state.clone(),
        mode: match (gh, bind) {
            (true, true) => "bind",
            (true, false) => "login",
            (false, true) => "mapay_bind",
            (false, false) => "mapay_login",
        }
        .into(),
        account_ref,
        redirect_to: p.clone(),
        expires_at: exp,
    };
    if db(&s.storage, move |d| d.put_state(&row, now()))
        .await
        .is_err()
    {
        return err("error");
    }
    let url = if gh {
        let (id, _, r) = c.github.as_ref().unwrap();
        format!(
            "https://github.com/login/oauth/authorize?{}",
            query(&[
                ("client_id", id),
                ("redirect_uri", r),
                ("scope", "read:user"),
                ("state", &state)
            ])
        )
    } else {
        let r = format!(
            "{}/{}",
            c.mapay.as_ref().unwrap().2.trim_end_matches('/'),
            state
        );
        let url = mapay_api(
            &s.accounts.net,
            c,
            "login",
            p.as_deref().unwrap(),
            "redirect_uri",
            &r,
        )
        .await
        .ok()
        .and_then(|j| j["url"].as_str().map(str::to_string));
        let Some(u) = url.filter(|u| trusted(u)) else {
            return err("error");
        };
        u
    };
    let proof = random(24);
    let mut flows = c.flows.lock().unwrap();
    flows.retain(|_, f| f.exp > now());
    if flows.len() >= 4096 {
        return err("error");
    }
    flows.insert(
        state.clone(),
        Flow {
            proof: proof.clone(),
            exp,
            pending: false,
            outcome: None,
        },
    );
    with_cookie(redirect(&url), &flowcookie(&h, &state, &proof, age))
}
struct User {
    id: i64,
    uid: String,
    name: String,
}
struct MapayProfile<'a> {
    uid: &'a str,
    name: &'a str,
    // Map optional Kotlin response fields without copying them into sessions or storage.
    _provider: &'a str,
    _access_token: Option<&'a str>,
    _avatar: Option<&'a str>,
}
fn mapay_profile<'a>(provider: &'a str, j: &'a Value) -> R<MapayProfile<'a>> {
    let text = |key: &str| {
        j.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    let uid = text("social_uid")
        .filter(|x| x.len() <= 1024)
        .ok_or("PROVIDER")?
        .trim();
    Ok(MapayProfile {
        uid,
        name: text("nickname").unwrap_or("").trim(),
        _provider: provider,
        _access_token: text("access_token"),
        _avatar: text("faceimg"),
    })
}
async fn exchange(n: &Net, c: &Config, gh: bool, p: &str, code: &str) -> R<User> {
    if !gh {
        let j = mapay_api(n, c, "callback", p, "code", code).await?;
        let profile = mapay_profile(p, &j)?;
        // The application links by provider+uid; never retain upstream access tokens/avatars.
        return Ok(User {
            id: 0,
            uid: profile.uid.into(),
            name: profile.name.into(),
        });
    }
    let (id, secret, r) = c.github.as_ref().ok_or("PROVIDER")?;
    let mut h = HeaderMap::new();
    h.insert(header::ACCEPT, "application/json".parse().unwrap());
    h.insert(
        header::CONTENT_TYPE,
        "application/x-www-form-urlencoded".parse().unwrap(),
    );
    let body = query(&[
        ("client_id", id),
        ("client_secret", secret),
        ("code", code),
        ("redirect_uri", r),
    ]);
    let x = api(
        n,
        Method::POST,
        "https://github.com/login/oauth/access_token",
        h,
        Some(body.into()),
    )
    .await?;
    let token = x["access_token"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 8192)
        .ok_or("PROVIDER")?;
    if x["error"].as_str().is_some_and(|e| !e.is_empty()) {
        return Err("PROVIDER".into());
    }
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}").parse().map_err(|_| "PROVIDER")?,
    );
    h.insert(
        header::ACCEPT,
        "application/vnd.github+json".parse().unwrap(),
    );
    let j = api(n, Method::GET, "https://api.github.com/user", h, None).await?;
    Ok(User {
        id: j["id"].as_i64().filter(|n| *n > 0).ok_or("PROVIDER")?,
        uid: String::new(),
        name: j["login"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or("PROVIDER")?
            .into(),
    })
}
async fn handle(
    s: &AppState,
    gh: bool,
    bind: bool,
    p: String,
    row: &StateRow,
    code: &str,
) -> R<Option<String>> {
    let c = &s.accounts.provider;
    let key = c.key.as_ref().ok_or("error")?;
    let user = exchange(&s.accounts.net, c, gh, &p, code)
        .await
        .map_err(|_| "error")?;
    if row.expires_at <= now() {
        return Err("expired".into());
    }
    if bind {
        let saved = s
            .accounts
            .get(row.account_ref.as_deref().unwrap_or(""))
            .ok_or("expired")?;
        let clear = Zeroizing::new(serde_json::to_vec(&saved).map_err(|_| "error")?);
        let blob = keys::seal(key, &clear).map_err(|_| "error")?;
        db(&s.storage, move |d| {
            let email = (!saved.email.is_empty()).then(|| saved.email.clone());
            let n = now();
            if gh {
                d.upsert_binding(&Binding {
                    github_user_id: user.id,
                    github_login: user.name,
                    myts_username: saved.username.clone(),
                    myts_email: email,
                    myts_session: blob,
                    created_at: n,
                    updated_at: n,
                })
            } else {
                d.upsert_mapay(&MapayBinding {
                    provider: p,
                    social_uid: user.uid,
                    provider_nickname: Some(user.name),
                    myts_username: saved.username.clone(),
                    myts_email: email,
                    myts_session: blob,
                    created_at: n,
                    updated_at: n,
                })
            }
        })
        .await
        .map_err(|_| "error")?;
        Ok(None)
    } else {
        let blob = db(&s.storage, move |d| {
            if gh {
                Ok(d.get_binding(user.id)?.map(|b| b.myts_session))
            } else {
                Ok(d.get_mapay(&p, &user.uid)?.map(|b| b.myts_session))
            }
        })
        .await
        .map_err(|_| "error")?
        .ok_or("unbound")?;
        let plain = keys::open(key, &blob).map_err(|_| "expired")?;
        let saved: Saved = serde_json::from_slice(&plain).map_err(|_| "expired")?;
        if !saved.valid_shape() {
            return Err("expired".into());
        }
        if !super::myts::valid(&s.accounts.net, &saved)
            .await
            .map_err(|_| "error")?
        {
            return Err("expired".into());
        }
        if row.expires_at <= now() {
            return Err("expired".into());
        }
        Ok(Some(s.accounts.put(saved).ok_or("error")?))
    }
}
pub async fn callback(
    State(s): State<AppState>,
    OriginalUri(u): OriginalUri,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let c = &s.accounts.provider;
    let gh = u.path().starts_with("/auth/github/");
    let param = (!gh).then(|| norm(q.get("type"))).flatten();
    let bad = || redirect(&link(c, gh, false, "error", param.as_deref()));
    let state = if gh {
        q.get("state").map(String::as_str).unwrap_or("")
    } else {
        u.path().rsplit('/').next().unwrap_or("")
    };
    if state.len() != 64 || !state.bytes().all(|b| b.is_ascii_hexdigit()) {
        return bad();
    }
    let proof = cookie(&h, &flowname(state)).unwrap_or("");
    let initiator = {
        let flows = c.flows.lock().unwrap();
        let Some(f) = flows.get(state).filter(|f| f.exp > now()) else {
            return bad();
        };
        let owner = f.proof == proof;
        if let Some((url, id)) = &f.outcome {
            if !owner || gh {
                return bad();
            }
            let r = redirect(url);
            return if let Some(id) = id
                && s.accounts.get(id).is_some()
            {
                with_cookie(r, &super::routes::resume_cookie(&s, &h, id))
            } else {
                r
            };
        }
        owner
    };
    if gh && !initiator {
        return bad();
    }
    let st = state.to_owned();
    let row = match db(&s.storage, move |d| d.take_state(&st, now())).await {
        Ok(Some(row)) => row,
        _ => {
            // Mobile QR completion and the original desktop redirect can race. Only
            // the initiating browser may collect the first callback's final result.
            if !gh && initiator {
                for _ in 0..50 {
                    {
                        let flows = c.flows.lock().unwrap();
                        let Some(flow) = flows
                            .get(state)
                            .filter(|f| f.exp > now() && f.proof == proof)
                        else {
                            break;
                        };
                        if let Some((url, id)) = &flow.outcome {
                            let r = redirect(url);
                            return if let Some(id) = id
                                && s.accounts.get(id).is_some()
                            {
                                with_cookie(r, &super::routes::resume_cookie(&s, &h, id))
                            } else {
                                r
                            };
                        }
                        if !flow.pending {
                            break;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
            return bad();
        }
    };
    if let Some(flow) = c.flows.lock().unwrap().get_mut(state) {
        flow.pending = true;
    }
    let bind = matches!(row.mode.as_str(), "bind" | "mapay_bind");
    if (gh && !matches!(row.mode.as_str(), "bind" | "login"))
        || (!gh && !matches!(row.mode.as_str(), "mapay_bind" | "mapay_login"))
        || (u.path().contains("/bind/") && !bind)
    {
        return bad();
    }
    let provider = if gh {
        None
    } else {
        norm(row.redirect_to.as_ref())
    };
    if !gh && (provider.is_none() || param.is_some() && param != provider) {
        return bad();
    }
    let result = if q.get("error").is_some_and(|e| !e.is_empty()) {
        Err("error".into())
    } else if let Some(code) = q
        .get("code")
        .filter(|x| !x.trim().is_empty() && x.len() <= 4096)
    {
        handle(
            &s,
            gh,
            bind,
            provider.clone().unwrap_or_default(),
            &row,
            code,
        )
        .await
    } else {
        Err("error".into())
    };
    let (out, id) = match result {
        Ok(id) => ("ok".to_owned(), id),
        Err(e) => (e, None),
    };
    let target = link(c, gh, bind, &out, provider.as_deref());
    {
        let mut f = c.flows.lock().unwrap();
        if gh {
            f.remove(state);
        } else if let Some(f) = f.get_mut(state) {
            f.exp = f.exp.min(now() + 180000);
            f.pending = false;
            f.outcome = Some((target.clone(), id.clone()))
        }
    }
    let resp = redirect(&target);
    if let Some(id) = id
        && initiator
    {
        with_cookie(resp, &super::routes::resume_cookie(&s, &h, &id))
    } else {
        resp
    }
}
pub async fn status(
    State(s): State<AppState>,
    OriginalUri(u): OriginalUri,
    h: HeaderMap,
) -> Json<Value> {
    let enabled = !s.accounts.ttl.is_zero();
    let user = current_username(&s, &h);
    if u.path().contains("github") {
        let b = if let Some(n) = user {
            db(&s.storage, move |d| d.find_binding(&n))
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        Json(
            json!({"bound":b.is_some(),"login":b.map(|b|b.github_login),"rememberEnabled":enabled}),
        )
    } else {
        let rows = if let Some(n) = user {
            db(&s.storage, move |d| d.find_mapay(&n))
                .await
                .unwrap_or_default()
        } else {
            vec![]
        };
        let item = |p| {
            let b = rows.iter().find(|b| b.provider == p);
            json!({"bound":b.is_some(),"login":b.and_then(|b|b.provider_nickname.clone()).filter(|s|!s.trim().is_empty())})
        };
        Json(json!({"bindings":{"qq":item("qq"),"wx":item("wx")},"rememberEnabled":enabled}))
    }
}
pub async fn unbind(
    State(s): State<AppState>,
    OriginalUri(u): OriginalUri,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    if !s.access.origin_allowed(&h) {
        return s.access.rejected_origin();
    }
    let gh = u.path().contains("github");
    let p = norm(q.get("type"));
    if !gh && p.is_none() {
        return (StatusCode::BAD_REQUEST, "不支持的登录方式").into_response();
    }
    if !has_db(&s.storage).await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            if gh {
                "GitHub 绑定未配置"
            } else {
                "聚合登录未配置"
            },
        )
            .into_response();
    }
    let Some(n) = current_username(&s, &h) else {
        return (StatusCode::UNAUTHORIZED, "会话已结束，刷新页面再连一次").into_response();
    };
    if db(&s.storage, move |d| {
        if gh {
            d.delete_bindings(&n)
        } else {
            d.delete_mapay(&n, &p.unwrap())
        }
    })
    .await
    .is_err()
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, "解绑失败，请稍后重试").into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    #[test]
    fn mapay_normalizes_only_supported_providers_and_reads_optional_fields() {
        for (raw, expected) in [
            (" QQ ", Some("qq")),
            ("wx", Some("wx")),
            ("alipay", Some("alipay")),
            ("github", None),
        ] {
            assert_eq!(norm(Some(&raw.to_string())).as_deref(), expected);
        }
        let v = json!({"social_uid":" id1 ","nickname":" 名称 ","access_token":"fixture-only","faceimg":"https://fixture.invalid/icon"});
        let u = mapay_profile("qq", &v).unwrap();
        assert_eq!(
            (u._provider, u.uid, u.name, u._access_token, u._avatar),
            (
                "qq",
                "id1",
                "名称",
                Some("fixture-only"),
                Some("https://fixture.invalid/icon")
            )
        );
        assert!(mapay_profile("qq", &json!({})).is_err());
    }
}
