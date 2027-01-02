//! One bridge per TS connection generation. Only signaling crosses TS/WebSocket.
use super::sdp;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tsproto::command::{codec::Command, stream};
const MAX_SDP: usize = 48_000;
const MAX_VIEWERS: usize = 512;
#[derive(Default)]
pub(crate) struct Bridge {
    sequence: u64,
    share: Option<Share>,
    watch: Option<Watch>,
    // An in-flight setup cannot be cancelled until TS assigns an id.
    cancelled_setup: Option<String>,
}
struct Share {
    id: Option<String>,
    code: String,
    audio: bool,
    viewers: BTreeMap<u32, sdp::Profiles>,
}
struct Watch {
    from: u32,
    id: Option<String>,
    code: String,
    offer: String,
    original: sdp::Profiles,
}
pub(crate) enum Effect {
    Ts(String),
    Tab(Value),
}
fn tab(name: &str, mut v: Value) -> Effect {
    v["t"] = json!("stream");
    v["event"] = json!(name);
    Effect::Tab(v)
}
fn ts(name: &str, args: &[(&str, &str)]) -> Effect {
    Effect::Ts(stream::command(name, args))
}
fn sig(id: &str, to: u32, cmd: &str, args: Value, rc: &str) -> Effect {
    Effect::Ts(stream::signal(
        id,
        to,
        &json!({"cmd":cmd,"args":args}).to_string(),
        rc,
    ))
}
fn num(v: &Value) -> u32 {
    v.as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .map_or(0, u32::from)
}
fn good(s: &str, n: usize) -> bool {
    !s.is_empty() && s.encode_utf16().take(n + 1).count() <= n
}
fn join(id: &str, to: u32, leave: bool, rc: &str) -> Effect {
    Effect::Ts(stream::join(id, to, leave, rc))
}
impl Bridge {
    fn code(&mut self, tag: &str) -> String {
        self.sequence += 1;
        format!("stream-{tag}-{}", self.sequence)
    }
    fn unwatch(&mut self, out: &mut Vec<Effect>) {
        if let Some(w) = self.watch.take()
            && let Some(id) = w.id
        {
            out.push(join(&id, w.from, true, &self.code("leave")));
        }
    }
    pub(crate) fn input(&mut self, own: u32, v: &Value) -> Vec<Effect> {
        let mut out = vec![];
        let to = num(&v["to"]);
        let sdp = v["sdp"].as_str().unwrap_or("");
        match v["act"].as_str().unwrap_or("") {
            "share" if self.share.is_none() && self.cancelled_setup.is_none() => {
                let camera = v["kind"].as_i64() == Some(1);
                let audio = v["audio"].as_bool() == Some(true);
                let input = v["name"].as_str().unwrap_or_default();
                let mut name = String::new();
                let mut newline = false;
                let mut units = 0;
                for c in input.chars() {
                    units += c.len_utf16();
                    if units > 64 {
                        break;
                    }
                    if c == '\r' || c == '\n' {
                        if !newline {
                            name.push(' ');
                        }
                        newline = true;
                    } else {
                        newline = false;
                        name.push(c);
                    }
                }
                let name = name.trim();
                let code = self.code("setup");
                out.push(ts(
                    "setupstream",
                    &[
                        ("name", if name.is_empty() { "Screen" } else { name }),
                        ("type", if camera { "1" } else { "2" }),
                        ("bitrate", if camera { "2500" } else { "4000" }),
                        ("accessibility", "1"),
                        ("mode", "1"),
                        ("viewer_limit", "0"),
                        ("audio", if audio { "1" } else { "0" }),
                        ("return_code", &code),
                    ],
                ));
                self.share = Some(Share {
                    id: None,
                    code,
                    audio,
                    viewers: Default::default(),
                });
            }
            "stop" => {
                if let Some(s) = self.share.take() {
                    if let Some(id) = s.id {
                        out.push(ts("stopstream", &[("id", &id), ("reason", "")]));
                    } else {
                        self.cancelled_setup = Some(s.code);
                    }
                }
                out.push(tab("stopped", json!({})));
            }
            "watch" => {
                let from = num(&v["streamer"]);
                if from != 0
                    && from != own
                    && self
                        .watch
                        .as_ref()
                        .is_none_or(|w| w.from != from || (w.id.is_none() && w.offer.is_empty()))
                {
                    self.unwatch(&mut out);
                    let code = self.code("info");
                    self.watch = Some(Watch {
                        from,
                        id: None,
                        code: code.clone(),
                        offer: String::new(),
                        original: Default::default(),
                    });
                    out.push(tab("watching", json!({"streamer":from})));
                    out.push(ts(
                        "requeststreaminfo",
                        &[("clid", &from.to_string()), ("return_code", &code)],
                    ));
                }
            }
            "unwatch" => self.unwatch(&mut out),
            "offer" | "renegotiateOffer" | "reconnectOffer" if to > 0 && good(sdp, MAX_SDP) => {
                let act = v["act"].as_str().unwrap();
                let code = self.code(if act == "offer" { "accept" } else { "offer" });
                if let Some(s) = self.share.as_mut()
                    && let Some(id) = &s.id
                    && let Some(profiles) = s.viewers.get_mut(&to)
                {
                    let (offer, p) = sdp::share(sdp);
                    *profiles = p;
                    out.push(if act == "offer" {
                        ts(
                            "respondjoinstreamrequest",
                            &[
                                ("id", id),
                                ("clid", &to.to_string()),
                                ("msg", ""),
                                ("offer", &offer),
                                ("decision", "1"),
                                ("return_code", &code),
                            ],
                        )
                    } else {
                        sig(
                            id,
                            to,
                            if act == "renegotiateOffer" {
                                "offer"
                            } else {
                                "reconnectOffer"
                            },
                            json!({"offer":offer}),
                            &code,
                        )
                    });
                }
            }
            "answer" if to > 0 && good(sdp, MAX_SDP) => {
                let code = self.code("answer");
                if let Some(w) = &self.watch
                    && to == w.from
                    && let Some(id) = &w.id
                    && !w.offer.is_empty()
                {
                    out.push(sig(
                        id,
                        to,
                        "answer",
                        json!({"answer":sdp::answer(sdp,&w.original,&w.offer)}),
                        &code,
                    ));
                }
            }
            "candidate" if to > 0 => {
                let code = self.code("ice");
                let cand = v["candidate"].as_str().unwrap_or("");
                let id = self
                    .share
                    .as_ref()
                    .filter(|s| s.viewers.contains_key(&to))
                    .and_then(|s| s.id.as_ref())
                    .or_else(|| {
                        self.watch
                            .as_ref()
                            .filter(|w| w.from == to)
                            .and_then(|w| w.id.as_ref())
                    });
                if let Some(id) = id
                    && !cand.trim().is_empty()
                    && good(cand, 2000)
                {
                    out.push(sig(id,to,"iceCandidate",json!({"sdp":sdp::candidate(cand),"mid":v["mid"].as_str().unwrap_or("0"),"mLine":v["mLine"].as_i64().unwrap_or(0)}),&code));
                }
            }
            _ => {}
        }
        out
    }
    pub(crate) fn command(&mut self, own: u32, c: &Command) -> Vec<Effect> {
        let mut out = vec![];
        let id = c
            .get("id")
            .or_else(|| c.get("stream_id"))
            .filter(|s| good(s, 256));
        let from = c
            .get("clid")
            .and_then(|s| s.parse::<u16>().ok())
            .map_or(0, u32::from);
        match c.name.as_str() {
            "notifystreamstarted" | "notifystreaminfo" if from > 0 && id.is_some() => {
                let id = id.unwrap();
                if c.name == "notifystreamstarted" && own == from {
                    if self.cancelled_setup.take().is_some() {
                        out.push(ts("stopstream", &[("id", id), ("reason", "")]));
                    } else if let Some(s) = self.share.as_mut()
                        && s.id.is_none()
                    {
                        s.id = Some(id.into());
                        out.push(tab("started", json!({"streamId":id,"audio":s.audio})));
                    }
                }
                if self
                    .watch
                    .as_ref()
                    .is_some_and(|w| w.from == from && w.id.is_none())
                {
                    let code = self.code("join");
                    let w = self.watch.as_mut().unwrap();
                    w.id = Some(id.into());
                    w.code = code.clone();
                    out.push(join(id, from, false, &code));
                }
            }
            "notifystreamstopped" => {
                if id.is_some() && self.share.as_ref().is_some_and(|s| s.id.as_deref() == id) {
                    self.share = None;
                    out.push(tab("stopped", json!({})));
                }
                if self.watch.as_ref().is_some_and(|w| {
                    id.is_some() && id == w.id.as_deref()
                        || from == w.from && (id.is_none() || w.id.is_none())
                }) {
                    self.watch = None;
                    out.push(tab("ended", json!({})));
                }
            }
            "notifyjoinstreamrequest" | "notifystreamclientleft" if from > 0 && id.is_some() => {
                if let Some(s) = self.share.as_mut()
                    && id == s.id.as_deref()
                {
                    if c.name == "notifystreamclientleft" || c.get("is_remove") == Some("1") {
                        if s.viewers.remove(&from).is_some() {
                            out.push(tab(
                                "viewerLeft",
                                json!({"viewer":from,"count":s.viewers.len()}),
                            ));
                        }
                    } else if s.viewers.len() < MAX_VIEWERS && !s.viewers.contains_key(&from) {
                        s.viewers.insert(from, Default::default());
                        out.push(tab(
                            "viewer",
                            json!({"viewer":from,"count":s.viewers.len()}),
                        ));
                    }
                }
            }
            "notifyrespondjoinstreamrequest" => {
                if let Some(w) = self.watch.as_mut()
                    && (from == w.from || from == 0)
                    && (id.is_none() || w.id.is_none() || w.id.as_deref() == id)
                {
                    let offer = c.get("offer").unwrap_or("");
                    if c.get("decision") == Some("1") && good(offer, MAX_SDP) {
                        out.push(Self::offer(w, id, offer));
                    } else {
                        self.watch = None;
                        out.push(tab("refused",json!({"reason":c.get("msg").filter(|s|!s.trim().is_empty()).unwrap_or("对方没有开播或已结束")})));
                    }
                }
            }
            "notifystreamsignaling" if from > 0 => {
                if let Some(text) = c.get("json").or_else(|| c.get("data"))
                    && let Ok(v) = serde_json::from_str::<Value>(text)
                {
                    let a = &v["args"];
                    let cmd = v["cmd"].as_str().unwrap_or("");
                    let get = |names: &[&str]| {
                        names
                            .iter()
                            .find_map(|k| a.get(*k).and_then(Value::as_str))
                            .or_else(|| a.as_str())
                    };
                    let candidate = || {
                        let mid = a
                            .get("mid")
                            .or_else(|| a.get("sdp_mid"))
                            .and_then(|v| {
                                v.as_str()
                                    .map(str::to_owned)
                                    .or_else(|| v.as_i64().map(|i| i.to_string()))
                            })
                            .unwrap_or_else(|| "0".into());
                        let mline = a
                            .get("mLine")
                            .or_else(|| a.get("sdp_mline_index"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        let candidate = get(&["sdp", "candidate"]).filter(|s| good(s, 2000))?;
                        Some(tab(
                            "candidate",
                            json!({"from":from,"candidate":candidate,"mid":mid,"mLine":mline}),
                        ))
                    };
                    if let Some(s) = self.share.as_ref()
                        && id.is_some()
                        && id == s.id.as_deref()
                        && let Some(p) = s.viewers.get(&from)
                    {
                        match cmd {
                            "answer" => {
                                if let Some(answer) =
                                    get(&["answer", "sdp"]).filter(|s| good(s, MAX_SDP))
                                {
                                    out.push(tab(
                                        "answer",
                                        json!({"from":from,"sdp":sdp::viewer_answer(answer,p)}),
                                    ));
                                }
                            }
                            "iceCandidate" => out.extend(candidate()),
                            "reconnect" => out.push(tab("reconnect", json!({"from":from}))),
                            _ => {}
                        }
                    } else if let Some(w) = self.watch.as_mut()
                        && w.from == from
                        && (id.is_none() || w.id.is_none() || id == w.id.as_deref())
                    {
                        match cmd {
                            "offer" | "reconnectOffer" | "joinResponse" => {
                                if let Some(offer) =
                                    get(&["offer", "sdp"]).filter(|s| good(s, MAX_SDP))
                                {
                                    out.push(Self::offer(w, id, offer));
                                }
                            }
                            "iceCandidate" => out.extend(candidate()),
                            _ => {}
                        }
                    }
                }
            }
            "notifyclientleftview" if from > 0 => {
                if self.watch.as_ref().is_some_and(|w| w.from == from) {
                    self.watch = None;
                    out.push(tab("ended", json!({})));
                }
                if let Some(s) = self.share.as_mut()
                    && s.viewers.remove(&from).is_some()
                {
                    out.push(tab(
                        "viewerLeft",
                        json!({"viewer":from,"count":s.viewers.len()}),
                    ));
                }
            }
            "error" if c.get("id") != Some("0") => {
                let rc = c.get("return_code").unwrap_or("");
                let why = c
                    .get("msg")
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("服务器拒绝了");
                let kind = if self
                    .share
                    .as_ref()
                    .is_some_and(|s| s.code == rc && s.id.is_none())
                {
                    self.share = None;
                    Some("share")
                } else if self.watch.as_ref().is_some_and(|w| w.code == rc) {
                    self.watch = None;
                    Some("watch")
                } else {
                    None
                };
                if self.cancelled_setup.as_deref() == Some(rc) {
                    self.cancelled_setup = None;
                }
                if let Some(what) = kind {
                    out.push(tab("failed", json!({"what":what,"reason":why})));
                }
            }
            _ => {}
        }
        out
    }
    fn offer(w: &mut Watch, id: Option<&str>, offer: &str) -> Effect {
        if let Some(id) = id {
            w.id = Some(id.into());
        }
        let (sdp, p) = sdp::watch(offer);
        w.original = p;
        w.offer = offer.into();
        tab(
            "offer",
            json!({"from":w.from,"streamId":w.id.as_deref().unwrap_or(""),"sdp":sdp}),
        )
    }
}

#[cfg(test)]
#[path = "stream_bridge_tests.rs"]
mod tests;
