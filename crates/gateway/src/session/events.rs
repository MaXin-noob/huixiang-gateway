//! Ordered, bounded server event history. Read old state before applying the TS notification.
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{SystemTime, UNIX_EPOCH},
};
use tsproto::{
    command::codec::{Command, Parameters},
    model::{ServerModel, int},
};
fn get<'a>(g: &'a Parameters, k: &str) -> &'a str {
    g.iter()
        .find(|(key, _)| key == k)
        .map_or("", |(_, v)| v.as_str())
}
fn num(g: &Parameters, k: &str) -> u32 {
    get(g, k).parse().unwrap_or(0)
}
fn label(m: &ServerModel, id: u32) -> String {
    m.channels
        .get(&id)
        .map(|c| {
            c.fields
                .get("channel_name")
                .cloned()
                .unwrap_or_else(|| format!("Channel {id}"))
        })
        .unwrap_or_else(|| {
            if id > 0 {
                format!("#{id}")
            } else {
                String::new()
            }
        })
}
fn name(m: &ServerModel, id: u32, g: &Parameters) -> String {
    if !get(g, "client_nickname").is_empty() {
        get(g, "client_nickname").into()
    } else {
        m.clients
            .get(&id)
            .and_then(|c| c.fields.get("client_nickname").cloned())
            .unwrap_or_else(|| format!("Client {id}"))
    }
}
#[derive(Default)]
pub struct ServerEvents {
    recent: VecDeque<Value>,
    own_enter_logged: bool,
}
struct Item<'a> {
    ev: &'static str,
    name: String,
    channel: String,
    from: String,
    to: String,
    reason: u32,
    reason_msg: &'a str,
    invoker: &'a str,
}
impl ServerEvents {
    pub fn history(&self) -> Value {
        json!({"t":"serverEvents","items":self.recent})
    }
    pub fn clear(&mut self) {
        self.recent.clear();
        self.own_enter_logged = false;
    }
    fn push(&mut self, p: Item<'_>) -> Value {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let v = json!({"t":"serverEvent","ev":p.ev,"name":p.name,"channel":p.channel,"from":p.from,"to":p.to,"reason":p.reason,"reasonMsg":p.reason_msg,"invoker":p.invoker,"time":time});
        self.recent.push_back(v.clone());
        if self.recent.len() > 100 {
            self.recent.pop_front();
        }
        v
    }
    pub fn before(&mut self, m: &ServerModel, nickname: &str, cmd: &Command) -> Vec<Value> {
        let mut out = vec![];
        match cmd.name.as_str() {
            "notifycliententerview" => {
                for g in &cmd.groups {
                    if get(g, "client_type") == "1" {
                        continue;
                    }
                    let id = num(g, "clid");
                    let target = num(g, "ctid");
                    if id == 0 || target == 0 || num(g, "cfid") > 0 {
                        continue;
                    }
                    if id == u32::from(m.own_id) {
                        if self.own_enter_logged {
                            continue;
                        }
                        self.own_enter_logged = true;
                    }
                    out.push(self.push(Item {
                        ev: "enter",
                        name: name(m, id, g),
                        channel: label(m, target),
                        from: String::new(),
                        to: String::new(),
                        reason: 0,
                        reason_msg: "",
                        invoker: "",
                    }));
                }
            }
            "notifyclientmoved" => {
                for g in &cmd.groups {
                    let id = num(g, "clid");
                    let target = num(g, "ctid");
                    if id == 0 || target == 0 || is_query(m, id, g) {
                        continue;
                    }
                    let who = if id == u32::from(m.own_id) {
                        nickname.into()
                    } else {
                        m.clients
                            .get(&id)
                            .and_then(|c| c.fields.get("client_nickname").cloned())
                            .unwrap_or_else(|| name(m, id, g))
                    };
                    out.push(self.push(Item {
                        ev: "move",
                        name: who,
                        channel: String::new(),
                        from: label(m, m.clients.get(&id).map_or(0, |c| c.channel)),
                        to: label(m, target),
                        reason: num(g, "reasonid"),
                        reason_msg: "",
                        invoker: get(g, "invokername"),
                    }));
                }
            }
            "notifyclientleftview" => {
                for g in &cmd.groups {
                    let id = num(g, "clid");
                    if id == 0 || is_query(m, id, g) {
                        continue;
                    }
                    let target = num(g, "ctid");
                    let reason = num(g, "reasonid");
                    let who = if id == u32::from(m.own_id) {
                        nickname.into()
                    } else {
                        m.clients
                            .get(&id)
                            .and_then(|c| c.fields.get("client_nickname").cloned())
                            .unwrap_or_else(|| name(m, id, g))
                    };
                    let movement = target > 0 && matches!(reason, 0 | 1 | 4);
                    out.push(self.push(Item {
                        ev: if movement { "move" } else { "leave" },
                        name: who,
                        channel: String::new(),
                        from: if movement {
                            label(m, m.clients.get(&id).map_or(0, |c| c.channel))
                        } else {
                            String::new()
                        },
                        to: if movement {
                            label(m, target)
                        } else {
                            String::new()
                        },
                        reason,
                        reason_msg: if movement { "" } else { get(g, "reasonmsg") },
                        invoker: get(g, "invokername"),
                    }));
                }
            }
            "channellistfinished"
                if !self.own_enter_logged && m.own_id > 0 && m.own_channel() > 0 =>
            {
                self.own_enter_logged = true;
                out.push(self.push(Item {
                    ev: "enter",
                    name: nickname.into(),
                    channel: label(m, m.own_channel()),
                    from: String::new(),
                    to: String::new(),
                    reason: 0,
                    reason_msg: "",
                    invoker: "",
                }));
            }
            _ => {}
        }
        out
    }
}
fn is_query(m: &ServerModel, id: u32, g: &Parameters) -> bool {
    get(g, "client_type") == "1"
        || m.clients
            .get(&id)
            .is_some_and(|c| int(&c.fields, "client_type", 0) == 1)
}
pub fn user_tag(raw: &str) -> String {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|x| {
            x.get("tag")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
        })
        .unwrap_or_default()
}
pub fn person(cmd: &Command, expected: u32) -> Option<Value> {
    if !matches!(cmd.name.as_str(), "clientinfo" | "clientvariables") {
        return None;
    }
    let g = cmd.groups.iter().find(|g| num(g, "clid") == expected)?;
    let ts = get(g, "client_connection_start_time")
        .parse::<i64>()
        .unwrap_or(0);
    Some(
        json!({"t":"person","id":expected,"description":get(g,"client_description"),"country":get(g,"client_country"),"platform":get(g,"client_platform"),"version":get(g,"client_version"),"connectionTime":ts,"userTag":user_tag(get(g,"client_user_tag"))}),
    )
}
pub fn poke(cmd: &Command) -> Value {
    json!({"t":"poke","from":cmd.get("invokerid").and_then(|v|v.parse::<u32>().ok()).unwrap_or(0),"name":cmd.get("invokername").unwrap_or(""),"uid":cmd.get("invokeruid").unwrap_or(""),"msg":cmd.get("msg").unwrap_or("")})
}
pub fn error_text(id: &str, msg: &str, extra: Option<&str>) -> String {
    let msg = msg.trim();
    let hint = extra
        .map(str::trim)
        .filter(|v| !v.is_empty() && id != "519");
    let base=match id{
        "781"=>"频道密码不正确".into(),
        "2568"=>if msg.is_empty(){"没有权限执行这个操作".into()}else{format!("没有权限执行这个操作（{msg}）")},
        "519"=>format!("该服务器要求身份安全等级 {}，当前身份等级不够。请让本站在服务端提升身份后重试",extra.and_then(|v|v.parse::<u32>().ok()).unwrap_or(0)),
        "521"=>"这个身份已经在服务器上登录了（同一个身份不能同时在线两次）".into(),
        "3329"=>"你已被该服务器封禁，连接被拒绝。常见原因是本站共享的出口 IP 或本机匿名身份触发了服务器风控".into(),
        "3331"=>"连接被该服务器按「洪泛」临时封禁（flood ban），通常是连接或查询过于频繁，请稍等一段时间再试".into(),
        _=>if msg.is_empty(){format!("服务器返回错误 {id}")}else{msg.into()}
    };
    hint.map_or(base.clone(), |hint| format!("{base}（服务器提示：{hint}）"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use tsproto::command::codec::parse;
    #[test]
    fn server_events_keep_old_channel_order_and_limit() {
        let mut m = ServerModel::default();
        let mut log = ServerEvents::default();
        for raw in [
            "initserver aclid=7",
            "channellist cid=1 channel_name=One|cid=2 channel_name=Two",
            "notifycliententerview ctid=1 clid=8 client_nickname=Guest",
        ] {
            let c = parse(raw).unwrap();
            log.before(&m, "self", &c);
            m.apply(&c);
        }
        let c = parse("notifyclientmoved clid=8 ctid=2 reasonid=1 invokername=Admin").unwrap();
        let v = log.before(&m, "self", &c);
        assert_eq!(v[0]["from"], "One");
        assert_eq!(v[0]["to"], "Two");
        m.apply(&c);
        let c = parse("notifyclientleftview clid=8 reasonid=5 reasonmsg=fixture").unwrap();
        let v = log.before(&m, "self", &c);
        assert_eq!(v[0]["ev"], "leave");
        assert_eq!(v[0]["name"], "Guest");
        for i in 0..110 {
            let c = parse(&format!(
                "notifycliententerview ctid=1 clid={} client_nickname=Guest{i}",
                100 + i
            ))
            .unwrap();
            log.before(&m, "self", &c);
        }
        let history = log.history();
        assert_eq!(history["items"].as_array().unwrap().len(), 100);
        assert_eq!(history["items"][99]["name"], "Guest109");
        log.clear();
        assert_eq!(log.history()["items"], json!([]));
    }
    #[test]
    fn permission_and_tag_privacy() {
        assert_eq!(error_text("2568", "", None), "没有权限执行这个操作");
        assert_eq!(error_text("781", "wrong", None), "频道密码不正确");
        assert_eq!(
            user_tag(r#"{"myts_token":"private","tag":"Hello"}"#),
            "Hello"
        );
    }
}
