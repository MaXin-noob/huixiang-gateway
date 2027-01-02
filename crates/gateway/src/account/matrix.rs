//! A per-tab Matrix worker, separate from the voice and login actors. Never send to encrypted rooms.
use super::{
    myts::{self, Saved},
    net::Net,
    proto::R,
    routes::quote,
    runtime::{Tab, random},
};
use reqwest::{
    Method,
    header::{self, HeaderMap},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;
type Rooms = HashMap<String, Room>;
#[derive(Default)]
struct Room {
    peer: String,
    name: String,
    joined: bool,
    encrypted: bool,
    members: HashSet<String>,
    items: Vec<Value>,
    prev: String,
}
pub struct Client {
    net: Net,
    host: String,
    token: Zeroizing<String>,
    user: String,
    cursor: String,
    rooms: Rooms,
    direct: Value,
    created: HashMap<String, String>,
    pending: HashMap<(String, String), String>,
    uncertain: HashSet<String>,
    backoff: tokio::time::Instant,
}
fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn roomid(s: &str) -> bool {
    s.len() <= 1024
        && s.starts_with('!')
        && s.contains(':')
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "/?#".contains(c))
}
fn msg(v: &Value) -> Option<Value> {
    let c = &v["content"];
    let enc = v["type"] == "m.room.encrypted";
    if !enc && v["type"] != "m.room.message"
        || c["m.relates_to"]["rel_type"] == "m.replace"
        || s(v, "event_id").is_empty()
    {
        return None;
    }
    Some(
        json!({"id":v["event_id"],"sender":s(v,"sender"),"body":if enc{"[加密消息]".into()}else{c["body"].as_str().unwrap_or("[非文字消息]").chars().take(16384).collect::<String>()},"time":v["origin_server_ts"].as_i64().unwrap_or(0),"encrypted":enc}),
    )
}
fn apply(room: &mut Room, e: &Value) {
    let c = &e["content"];
    match e["type"].as_str() {
        Some("m.room.name") => room.name = s(c, "name").into(),
        Some("m.room.encryption" | "m.room.encrypted") => room.encrypted = true,
        Some("m.room.member") => {
            let id = s(e, "state_key");
            if matches!(c["membership"].as_str(), Some("invite" | "join")) {
                room.members.insert(id.into());
            } else {
                room.members.remove(id);
            }
        }
        _ => {}
    }
}
fn insert(room: &mut Room, items: Vec<Value>) {
    let mut by = BTreeMap::new();
    for m in room.items.drain(..).chain(items) {
        by.insert(s(&m, "id").to_string(), m);
    }
    room.items = by.into_values().collect();
    room.items.sort_by_key(|m| m["time"].as_i64().unwrap_or(0));
    if room.items.len() > 500 {
        room.items.drain(..room.items.len() - 500);
    }
}
impl Client {
    async fn api(&mut self, m: Method, p: &str, b: Option<Value>) -> R<Value> {
        if self.backoff > tokio::time::Instant::now() {
            return Err("M_LIMIT_EXCEEDED".into());
        }
        let mut h = HeaderMap::new();
        h.insert(header::USER_AGENT, "Go-http-client/1.1".parse().unwrap());
        h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        if !self.token.is_empty() {
            h.insert(
                header::AUTHORIZATION,
                format!("Bearer {}", *self.token)
                    .parse()
                    .map_err(|_| "MATRIX_INVALID_REPLY")?,
            );
        }
        let r = self
            .net
            .request(
                m,
                &format!("https://{}/_matrix/client/r0{p}", self.host),
                h,
                b.map(|j| j.to_string().into_bytes()),
            )
            .await?;
        let val = serde_json::from_slice::<Value>(&r.body);
        if !(200..300).contains(&r.status) {
            let v = val.unwrap_or_default();
            if r.status == 429 || v["errcode"] == "M_LIMIT_EXCEEDED" {
                self.backoff = tokio::time::Instant::now()
                    + Duration::from_millis(
                        v["retry_after_ms"]
                            .as_u64()
                            .unwrap_or(15000)
                            .clamp(1000, 900000),
                    );
                return Err("M_LIMIT_EXCEEDED".into());
            }
            let e = s(&v, "errcode");
            return Err(
                if matches!(
                    e,
                    "M_UNKNOWN_TOKEN"
                        | "M_FORBIDDEN"
                        | "M_NOT_FOUND"
                        | "M_BAD_JSON"
                        | "M_INVALID_PARAM"
                ) {
                    e.to_owned()
                } else {
                    format!("HTTP_{}", r.status)
                },
            );
        }
        val.map_err(|_| "MATRIX_INVALID_REPLY".into())
    }
    pub async fn login(net: &Net, a: &Saved, device: &str) -> R<Self> {
        let (domain, user, pwd) = myts::chat_creds(net, a).await?;
        let mut host = domain.clone();
        if let Ok(r) = net
            .request(
                Method::GET,
                &format!("https://{domain}/.well-known/matrix/client"),
                HeaderMap::new(),
                None,
            )
            .await
            && r.status == 200
            && let Ok(v) = serde_json::from_slice::<Value>(&r.body)
            && let Some(raw) = v["m.homeserver"]["base_url"].as_str()
        {
            let u = url::Url::parse(raw).map_err(|_| "CHAT_DISCOVERY_INVALID")?;
            if u.scheme() != "https"
                || !u.username().is_empty()
                || u.password().is_some()
                || u.port_or_known_default() != Some(443)
                || u.fragment().is_some()
                || u.query().is_some()
                || u.path() != "/"
                || !u.host_str().is_some_and(myts::official)
            {
                return Err("CHAT_DISCOVERY_INVALID".into());
            }
            host = u.host_str().unwrap().into()
        }
        let mut c = Self {
            net: net.clone(),
            host,
            token: Zeroizing::new(String::new()),
            user: user.clone(),
            rooms: Default::default(),
            cursor: String::new(),
            direct: json!({}),
            created: Default::default(),
            pending: Default::default(),
            uncertain: Default::default(),
            backoff: tokio::time::Instant::now(),
        };
        let x=c.api(Method::POST,"/login",Some(json!({"type":"m.login.password","identifier":{"type":"m.id.user","user":user},"password":&*pwd,"device_id":device,"initial_device_display_name":"回响 Android"}))).await?;
        if s(&x, "user_id") != user
            || s(&x, "device_id") != device
            || s(&x, "access_token").is_empty()
            || s(&x, "access_token").len() > 8192
        {
            return Err("MATRIX_WRONG_ACCOUNT".into());
        }
        c.token = Zeroizing::new(s(&x, "access_token").into());
        c.sync().await?;
        Ok(c)
    }
    async fn sync(&mut self) -> R<Vec<Value>> {
        let mut p = format!(
            "/sync?timeout=0&set_presence=offline&filter={}",
            quote(r#"{"room":{"timeline":{"limit":30},"state":{"lazy_load_members":true}}}"#)
        );
        if !self.cursor.is_empty() {
            p.push_str(&format!("&since={}", quote(&self.cursor)))
        }
        let v = self.api(Method::GET, &p, None).await?;
        let cursor = v["next_batch"]
            .as_str()
            .filter(|c| !c.is_empty() && c.len() <= 4096)
            .ok_or("MATRIX_INVALID_REPLY")?;
        let first = self.cursor.is_empty();
        let mut pushes = vec![];
        for e in arr(&v["account_data"]["events"]) {
            if e["type"] == "m.direct" && e["content"].is_object() {
                self.direct = e["content"].clone()
            }
        }
        let rooms = &v["rooms"];
        if let Some(leave) = rooms["leave"].as_object() {
            for id in leave.keys() {
                self.rooms.remove(id);
            }
        }
        for (kind, joined) in [("join", true), ("invite", false)] {
            if let Some(items) = rooms[kind].as_object() {
                for (id, data) in items {
                    if !roomid(id) || !self.rooms.contains_key(id) && self.rooms.len() >= 512 {
                        continue;
                    }
                    let r = self.rooms.entry(id.clone()).or_default();
                    r.joined = joined;
                    let events = arr(&data["timeline"]["events"]);
                    for e in arr(&data["state"]["events"])
                        .iter()
                        .chain(arr(&data["invite_state"]["events"]))
                        .chain(events)
                    {
                        apply(r, e);
                        if !joined
                            && e["state_key"] == self.user
                            && e["content"]["is_direct"] == true
                        {
                            r.peer = s(e, "sender").into()
                        }
                    }
                    if r.prev.is_empty() {
                        r.prev = s(&data["timeline"], "prev_batch").into()
                    }
                    if r.peer.is_empty()
                        && let Some(p) = self.direct.as_object().and_then(|d| {
                            d.iter()
                                .find(|(_, v)| arr(v).iter().any(|v| v == id))
                                .map(|(p, _)| p.clone())
                        })
                    {
                        r.peer = p
                    }
                    let ms = events.iter().filter_map(msg).collect::<Vec<_>>();
                    if !first {
                        for m in &ms {
                            if !r.items.iter().any(|old| old["id"] == m["id"]) {
                                pushes.push(json!({"t":"cloudMessage","roomId":id,"message":m}));
                            }
                        }
                    }
                    insert(r, ms);
                }
            }
        }
        self.trim_cache();
        self.cursor = cursor.into();
        Ok(pushes)
    }
    fn trim_cache(&mut self) {
        // Sorted rooms, one heap slot per room; no cloned event/room IDs.
        let mut rooms = self.rooms.values_mut().collect::<Vec<_>>();
        let mut heap = std::collections::BinaryHeap::new();
        let mut first = Vec::with_capacity(rooms.len());
        for (i, r) in rooms.iter().enumerate() {
            first.push(r.items.len());
            if let Some(m) = r.items.last() {
                heap.push((m["time"].as_i64().unwrap_or_default(), i, r.items.len() - 1));
            }
        }
        let mut free = 8 * 1024 * 1024;
        while let Some((_, i, j)) = heap.pop() {
            let m = &rooms[i].items[j];
            let n = s(m, "body").len() + s(m, "id").len() + s(m, "sender").len() + 128;
            if n > free {
                continue;
            }
            free -= n;
            first[i] = j;
            if j > 0 {
                heap.push((
                    rooms[i].items[j - 1]["time"].as_i64().unwrap_or_default(),
                    i,
                    j - 1,
                ));
            }
        }
        for (r, count) in rooms.iter_mut().zip(first) {
            r.items.drain(..count);
        }
    }
    async fn state(&mut self, id: &str, peer: &str) -> R<()> {
        if !roomid(id) || peer.is_empty() {
            return Err("NOT_DIRECT_ROOM".into());
        }
        let v = self
            .api(Method::GET, &format!("/rooms/{}/state", quote(id)), None)
            .await?;
        let events = v.as_array().ok_or("MATRIX_INVALID_REPLY")?;
        let own = events.iter().any(|e| {
            e["type"] == "m.room.member"
                && e["state_key"] == self.user
                && e["content"]["membership"] == "join"
        });
        if !own {
            return Err("ROOM_NOT_JOINED".into());
        }
        if self.rooms.len() >= 512 && !self.rooms.contains_key(id) {
            return Err("CHAT_CAPACITY".into());
        }
        let r = self.rooms.entry(id.into()).or_default();
        r.members.clear();
        for e in events {
            apply(r, e)
        }
        if !r.members.contains(peer) || r.members.iter().any(|m| m != peer && m != &self.user) {
            return Err("NOT_DIRECT_ROOM".into());
        }
        r.joined = true;
        r.peer = peer.into();
        Ok(())
    }
    async fn open(&mut self, peer: &str) -> R<String> {
        if !myts::chat_id(peer) || peer == self.user {
            return Err("CONTACT_NO_CHAT".into());
        }
        let path = format!("/user/{}/account_data/m.direct", quote(&self.user));
        self.direct = match self.api(Method::GET, &path, None).await {
            Ok(j) if j.is_object() => j,
            Err(e) if e == "M_NOT_FOUND" => json!({}),
            Err(e) => return Err(e),
            _ => return Err("MATRIX_INVALID_REPLY".into()),
        };
        let mut ids = vec![];
        if let Some(id) = self.created.get(peer) {
            ids.push(id.clone())
        }
        ids.extend(
            arr(&self.direct[peer])
                .iter()
                .filter_map(|s| s.as_str().map(str::to_string)),
        );
        ids.extend(
            self.rooms
                .iter()
                .filter(|(_, r)| {
                    r.peer == peer
                        || r.members.contains(peer)
                            && r.members.iter().all(|m| m == peer || m == &self.user)
                })
                .map(|(id, _)| id.to_string()),
        );
        let mut selected = None;
        for id in ids.into_iter().take(128) {
            if self.rooms.get(&id).is_some_and(|r| !r.joined) {
                let res = self
                    .api(
                        Method::POST,
                        &format!("/join/{}", quote(&id)),
                        Some(json!({})),
                    )
                    .await?;
                if res["room_id"] != id {
                    return Err("MATRIX_INVALID_REPLY".into());
                }
            }
            match self.state(&id, peer).await {
                Ok(()) => {
                    selected = Some(id);
                    break;
                }
                Err(e) if matches!(e.as_str(), "NOT_DIRECT_ROOM" | "M_NOT_FOUND") => continue,
                Err(e) => return Err(e),
            }
        }
        let id = if let Some(id) = selected {
            id
        } else {
            if self.uncertain.len() >= 128 || self.created.len() >= 512 {
                return Err("CHAT_CAPACITY".into());
            }
            if !self.uncertain.insert(peer.into()) {
                return Err("CHAT_CREATE_UNCERTAIN".into());
            }
            let res=match self.api(Method::POST,"/createRoom",Some(json!({"visibility":"private","preset":"trusted_private_chat","is_direct":true,"invite":[peer]}))).await {
                Ok(v)=>v,
                Err(e)=>{if matches!(e.as_str(),"M_FORBIDDEN"|"M_BAD_JSON"|"M_LIMIT_EXCEEDED"|"M_UNKNOWN_TOKEN"|"M_MISSING_TOKEN"|"PROVIDER_BUSY") {self.uncertain.remove(peer);} return Err(e);}
            };
            let id = s(&res, "room_id").to_owned();
            if !roomid(&id) {
                return Err("MATRIX_INVALID_REPLY".into());
            }
            self.created.insert(peer.into(), id.clone());
            self.uncertain.remove(peer);
            self.state(&id, peer).await?;
            id
        };
        if !arr(&self.direct[peer]).iter().any(|v| v == &id) {
            let mut j = self.direct.clone();
            let mut ids = arr(&j[peer]).to_vec();
            ids.push(json!(id));
            j[peer] = json!(ids);
            self.api(Method::PUT, &path, Some(j.clone())).await?;
            self.direct = j
        }
        Ok(id)
    }
    fn chat(&self, id: &str, friend: &str) -> R<Value> {
        let r = self.rooms.get(id).ok_or("UNKNOWN_ROOM")?;
        Ok(
            json!({"t":"cloudChat","roomId":id,"peer":r.peer,"name":if r.name.is_empty(){&r.peer}else{&r.name},"encrypted":r.encrypted,"messages":r.items,"more":!r.prev.is_empty()&&r.items.len()<500,"friendId":friend,"error":null,"errorText":null}),
        )
    }
    async fn handle(&mut self, t: &Tab, v: &Value) -> R<Vec<Value>> {
        let id = s(v, "roomId");
        match s(v, "act") {
            "refresh" => self.sync().await,
            "open" => {
                let f = s(v, "friendId");
                let p = t.contact(f).unwrap_or_else(|| f.into());
                let id = self.open(&p).await?;
                let mut pushes = self.sync().await.unwrap_or_default();
                pushes.push(self.chat(&id, f)?);
                Ok(pushes)
            }
            "send" => {
                let r = self.rooms.get(id).ok_or("UNKNOWN_ROOM")?;
                if r.encrypted {
                    return Err("ENCRYPTED_ROOM".into());
                }
                if !r.joined {
                    return Err("ROOM_NOT_JOINED".into());
                }
                let peer = r.peer.clone();
                self.state(id, &peer).await?;
                if self.rooms[id].encrypted {
                    return Err("ENCRYPTED_ROOM".into());
                }
                let text = s(v, "text").trim();
                if text.is_empty() {
                    return Ok(vec![]);
                }
                if text.chars().count() > 4096 {
                    return Err("CHAT_SEND_FAILED".into());
                }
                let k = (id.to_owned(), text.to_owned());
                if self.pending.len() >= 32 && !self.pending.contains_key(&k) {
                    return Err("CHAT_SEND_FAILED".into());
                }
                let tx = self
                    .pending
                    .entry(k.clone())
                    .or_insert_with(|| random(16))
                    .clone();
                let x = self
                    .api(
                        Method::PUT,
                        &format!("/rooms/{}/send/m.room.message/{}", quote(id), tx),
                        Some(json!({"msgtype":"m.text","body":text})),
                    )
                    .await?;
                if s(&x, "event_id").is_empty() {
                    return Err("MATRIX_INVALID_REPLY".into());
                }
                self.pending.remove(&k);
                let m = json!({"id":x["event_id"],"body":text,"sender":self.user,"time":super::oauth::now(),"encrypted":false});
                insert(self.rooms.get_mut(id).unwrap(), vec![m.clone()]);
                self.trim_cache();
                Ok(vec![
                    json!({"t":"cloudSend","roomId":id,"ok":true,"error":null,"errorText":null}),
                    json!({"t":"cloudMessage","roomId":id,"message":m}),
                ])
            }
            "history" => {
                let r = self.rooms.get(id).ok_or("UNKNOWN_ROOM")?;
                if r.prev.is_empty() || r.items.len() >= 500 {
                    return Err("HISTORY_EXHAUSTED".into());
                }
                let cursor = r.prev.clone();
                let x = self
                    .api(
                        Method::GET,
                        &format!(
                            "/rooms/{}/messages?dir=b&limit=50&from={}",
                            quote(id),
                            quote(&cursor)
                        ),
                        None,
                    )
                    .await?;
                let r = self.rooms.get_mut(id).unwrap();
                r.prev = s(&x, "end").into();
                if r.prev == cursor {
                    r.prev.clear()
                }
                let ms = arr(&x["chunk"]).iter().filter_map(msg).collect::<Vec<_>>();
                r.encrypted |= ms.iter().any(|v| v["encrypted"] == true);
                insert(r, ms);
                self.trim_cache();
                Ok(vec![self.chat(id, "")?])
            }
            "read" => {
                let r = self.rooms.get(id).ok_or("UNKNOWN_ROOM")?;
                let ev = s(v, "eventId");
                if !r.encrypted && r.joined && r.items.iter().any(|v| v["id"] == ev) {
                    self.api(
                        Method::POST,
                        &format!("/rooms/{}/receipt/m.read/{}", quote(id), quote(ev)),
                        Some(json!({})),
                    )
                    .await?;
                }
                Ok(vec![])
            }
            _ => Ok(vec![]),
        }
    }
}
#[derive(Default)]
pub struct Controller(Mutex<Option<(CancellationToken, mpsc::Sender<Value>)>>);
fn state(phase: &str, user: &str, err: Option<&str>) -> Value {
    json!({"t":"cloud","phase":phase,"connected":phase=="connected","userId":user,"error":err,"errorText":err.map(error_text)})
}
fn error_text(s: &str) -> String {
    match s {
        "MYTS_103" | "MYTS_NO_SESSION" => "账号会话已过期，请重新登录",
        e if e.starts_with("MYTS_CHAT_") => "这个账号还没开通云端聊天，请先在客户端登录一次",
        "HTTP_401" | "M_UNKNOWN_TOKEN" | "M_MISSING_TOKEN" => "云端聊天会话已失效，请重试",
        "NETWORK" | "HTTP_502" | "HTTP_503" | "HTTP_504" => "连不上云端聊天服务器，稍后再试",
        "CHAT_CREATE_UNCERTAIN" => "刚才没能确认会话是否建好，请再点一次",
        "ROOM_NOT_JOINED" | "UNKNOWN_ROOM" => "会话状态不对，请重新打开好友聊天",
        "CHAT_CONNECT_FAILED" => "云端聊天连接失败，稍后再试",
        "CHAT_OPEN_FAILED" => "打开会话失败，稍后再试",
        "CHAT_SEND_FAILED" => "发送失败，稍后再试",
        "ENCRYPTED_ROOM" => "这个会话是端到端加密房间，网页版暂不支持收发",
        "CONTACT_NO_CHAT" => "这位好友还没有开通云端聊天",
        "M_LIMIT_EXCEEDED" => "操作太频繁，请稍后再试",
        "HISTORY_EXHAUSTED" => "没有更早的消息了",
        "CHAT_NOT_CONNECTED" => "云端聊天还没连上，请稍候或重试",
        e if e.starts_with("HTTP_") => return format!("云端聊天服务器返回了错误（{e}）"),
        e if e.starts_with("MATRIX_") => "云端聊天返回了无法识别的数据",
        e => return format!("云端聊天出错了（{e}）"),
    }
    .into()
}
fn error(v: &Value, e: &str) -> Value {
    if v["act"] == "send" {
        json!({"t":"cloudSend","roomId":v["roomId"],"ok":false,"error":e,"errorText":error_text(e)})
    } else {
        json!({"t":"cloudChat","roomId":null,"peer":null,"name":null,"messages":[],"more":false,"friendId":if v["act"]=="history"{s(v,"roomId")}else{s(v,"friendId")},"error":e,"errorText":error_text(e)})
    }
}
impl Controller {
    fn deliver(&self, t: &Tab, c: &CancellationToken, m: Value) {
        let _guard = self.0.lock().unwrap();
        if !c.is_cancelled() {
            t.push(m)
        }
    }
    pub fn stop(&self) {
        if let Some((s, _)) = self.0.lock().unwrap().take() {
            s.cancel()
        }
    }
    pub fn request(tab: &Arc<Tab>, v: &Value) {
        match s(v, "act") {
            "disconnect" => {
                tab.matrix.stop();
                tab.push(state("idle", "", None));
            }
            "connect" => {
                let a = tab.snapshot();
                let Some(saved) = a else {
                    tab.push(state("error", "", Some("MYTS_103")));
                    return;
                };
                let c = tab.account_scope().child_token();
                let mut holder = tab.matrix.0.lock().unwrap();
                if let Some((sc, tx)) = &*holder
                    && !sc.is_cancelled()
                    && !tx.is_closed()
                {
                    let _ = tx.try_send(v.clone());
                    return;
                }
                let (tx, mut rx) = mpsc::channel::<Value>(16);
                *holder = Some((c.clone(), tx));
                drop(holder);
                let t = tab.clone();
                t.push(state("connecting", "", None));
                tab.tasks.spawn(async move {
                    let emit = |v| t.matrix.deliver(&t, &c, v);
                    let run = async {
                        let dev = format!("webchat{}", t.device.trim_start_matches("web-"));
                        let mut cli = match Client::login(&t.hub.net, &saved, &dev).await {
                            Ok(c) => c,
                            Err(e) => {
                                emit(state("error", "", Some(&e)));
                                return;
                            }
                        };
                        emit(state("connected", &cli.user, None));
                        let mut tick = tokio::time::interval(Duration::from_secs(6));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        tick.tick().await;
                        loop {
                            let v = tokio::select! {
                                _=tick.tick()=>json!({"act":"refresh"}),
                                v=rx.recv()=>match v{Some(v)=>v,None=>break}
                            };
                            if v["act"] == "connect" {
                                emit(state("connected", &cli.user, None));
                                continue;
                            }
                            match cli.handle(&t, &v).await {
                                Ok(events) => {
                                    for e in events {
                                        emit(e)
                                    }
                                }
                                Err(e) if e == "M_UNKNOWN_TOKEN" => {
                                    match Client::login(&t.hub.net, &saved, &dev).await {
                                        Ok(fresh) => cli = fresh,
                                        Err(e) => {
                                            emit(state("error", "", Some(&e)));
                                            break;
                                        }
                                    }
                                }
                                Err(e) if v["act"] != "refresh" && v["act"] != "read" => {
                                    emit(error(&v, &e))
                                }
                                Err(_) => {}
                            }
                        }
                    };
                    tokio::select! {biased;_=c.cancelled()=>{},_=run=>{}}
                });
            }
            _ => {
                let guard = tab.matrix.0.lock().unwrap();
                if !guard
                    .as_ref()
                    .is_some_and(|(_, tx)| tx.try_send(v.clone()).is_ok())
                {
                    match s(v, "act") {
                        "read" => {}
                        "refresh" => tab.push(state("idle", "", None)),
                        "open" | "history" | "send" => tab.push(error(v, "CHAT_NOT_CONNECTED")),
                        _ => {}
                    }
                }
            }
        }
    }
}
