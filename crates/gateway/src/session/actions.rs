use super::{
    Session, events,
    pending_operations::{BUSY, Finished, Reply},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tsproto::command::{
    channel::{self, Edit, Kind, Settings},
    codec::{self, Command},
};

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}
fn n32(v: &Value, key: &str) -> Option<i32> {
    v.get(key)
        .and_then(Value::as_i64)
        .and_then(|x| i32::try_from(x).ok())
}
fn id(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|x| u32::try_from(x).ok())
        .filter(|x| *x > 0)
}
fn unsigned(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|x| u32::try_from(x).ok())
}
fn patch(mut s: Settings, v: &Value) -> Settings {
    if let Some(x) = str_field(v, "name") {
        s.name = x.into()
    }
    if let Some(x) = str_field(v, "description") {
        s.description = x.into()
    }
    if let Some(x) = str_field(v, "kind") {
        s.kind = Kind::parse(x, s.kind)
    }
    if let Some(x) = v.get("password").and_then(Value::as_bool) {
        s.password = x
    }
    if let Some(x) = str_field(v, "newPassword") {
        s.new_password = x.into()
    }
    if let Some(x) = n32(v, "codec") {
        s.codec = x
    }
    if let Some(x) = n32(v, "quality") {
        s.quality = x
    }
    if let Some(x) = n32(v, "maxClients") {
        s.max_clients = x
    }
    if let Some(x) = unsigned(v, "parent") {
        s.parent = x
    }
    if let Some(x) = unsigned(v, "after") {
        s.after = x
    }
    if let Some(x) = v.get("iconId").and_then(Value::as_i64) {
        s.icon_id = x
    }
    s
}
impl Session {
    pub(super) fn action(&mut self, v: &Value) -> Option<Value> {
        let t = v.get("t").and_then(Value::as_str)?;
        if t == "events" {
            return Some(self.server_events.history());
        }
        if self.phase != "connected" {
            return None;
        }
        match t {
            "channel" => self.channel_action(v),
            "rename" => {
                if let Some(name) =
                    str_field(v, "name").filter(|s| !s.trim().is_empty() && s.len() <= 512)
                    && self.send(codec::build(
                        "clientupdate",
                        &[("client_nickname", Some(name))],
                    ))
                {
                    self.nickname = name.into();
                }
            }
            "away" => {
                let away = v.get("away").and_then(Value::as_bool).unwrap_or(false);
                let message = str_field(v, "message").unwrap_or("");
                self.send(codec::build(
                    "clientupdate",
                    &[
                        ("client_away", Some(if away { "1" } else { "0" })),
                        ("client_away_message", Some(message)),
                    ],
                ));
                self.dirty = true;
            }
            "person" => {
                if let Some(clid) = id(v, "clid")
                    && !self.person_queries.contains_key(&clid)
                    && self.operation_count() < 256
                    && self.send(codec::build(
                        "clientinfo",
                        &[
                            ("clid", Some(&clid.to_string())),
                            ("return_code", Some(&format!("person-{clid}"))),
                        ],
                    ))
                {
                    self.person_queries
                        .insert(clid, Instant::now() + Duration::from_secs(15));
                }
            }
            "poke" => {
                if let Some(clid) = id(v, "clid") {
                    let msg = str_field(v, "msg")
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("戳了你一下");
                    self.send_op(
                        "戳一戳",
                        vec![Edit::new(
                            "clientpoke",
                            vec![("clid", clid.to_string()), ("msg", msg.into())],
                        )],
                        None,
                        "poke",
                    );
                }
            }
            _ => {}
        }
        None
    }
    fn channel_action(&mut self, v: &Value) {
        match str_field(v, "act") {
            Some("create") => {
                let s = patch(Settings::default(), v);
                if s.name.trim().is_empty() {
                    return;
                }
                let icon = (s.icon_id > 0).then_some(s.icon_id);
                self.send_op("创建频道", vec![channel::create(&s)], icon, "chop");
            }
            Some("edit") => {
                let Some(cid) = id(v, "cid") else { return };
                let Some(ch) = self.model.channels.get(&cid) else {
                    return;
                };
                let old = Settings::from_channel(cid, ch);
                let new = patch(old.clone(), v);
                self.send_op("修改频道", channel::edit(cid, &old, &new), None, "chop");
            }
            Some("delete") => {
                if let Some(cid) = id(v, "cid")
                    && self.model.channels.contains_key(&cid)
                {
                    self.send_op("删除频道", vec![channel::delete(cid)], None, "chop");
                }
            }
            Some("kick") => {
                if let Some(clid) = id(v, "clid") {
                    let mut p = vec![
                        ("clid", clid.to_string()),
                        (
                            "reasonid",
                            if v.get("fromChannel") == Some(&Value::Bool(true)) {
                                "4".into()
                            } else {
                                "5".into()
                            },
                        ),
                    ];
                    if let Some(reason) = str_field(v, "reason")
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                    {
                        p.push(("reasonmsg", reason.into()));
                    }
                    self.send_op("踢出成员", vec![Edit::new("clientkick", p)], None, "chop");
                }
            }
            Some("ban") => {
                if let Some(clid) = id(v, "clid") {
                    let mut p = vec![
                        ("clid", clid.to_string()),
                        ("time", n32(v, "seconds").unwrap_or(0).max(0).to_string()),
                    ];
                    if let Some(reason) = str_field(v, "reason")
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                    {
                        p.push(("banreason", reason.into()));
                    }
                    self.send_op("封禁成员", vec![Edit::new("banclient", p)], None, "chop");
                }
            }
            _ => {}
        }
    }
    pub(super) fn operation_count(&self) -> usize {
        self.pending_ops.count()
            + self.person_queries.len()
            + usize::from(self.server_password_pending.is_some())
    }
    fn send_op(&mut self, label: &str, edits: Vec<Edit>, icon_id: Option<i64>, prefix: &str) {
        if edits.is_empty() {
            return;
        }
        if self.operation_count() >= 256 {
            let id = self.pending_ops.next_id("busy");
            self.publish_op(Finished {
                id,
                label: label.into(),
                ok: false,
                error: Some(BUSY.into()),
            });
            return;
        }
        let generation = self.handle.lease().generation.0;
        let Some(ticket) = self.pending_ops.begin(
            Instant::now(),
            generation,
            label,
            edits.len(),
            icon_id,
            prefix,
        ) else {
            let id = self.pending_ops.next_id("busy");
            self.publish_op(Finished {
                id,
                label: label.into(),
                ok: false,
                error: Some(BUSY.into()),
            });
            return;
        };
        let cmds = edits
            .iter()
            .zip(&ticket.codes)
            .map(|(e, code)| e.wire(Some(code)))
            .collect();
        if !self
            .client
            .as_ref()
            .is_some_and(|c| c.send_commands(cmds).is_ok())
            && let Some(f) = self.pending_ops.finish(&ticket.id, Some(BUSY.into()))
        {
            self.publish_op(f);
        }
    }
    pub(super) fn handle_op_result(&mut self, cmd: &Command) {
        let Some(rc) = cmd.get("return_code") else {
            return;
        };
        let Some(id) = cmd.get("id") else { return };
        if let Some(clid) = rc
            .strip_prefix("person-")
            .and_then(|s| s.parse::<u32>().ok())
            && id != "0"
        {
            self.person_queries.remove(&clid);
        }
        let failure = (id != "0")
            .then(|| events::error_text(id, cmd.get("msg").unwrap_or(""), cmd.get("extra_msg")));
        let cid = cmd.get("cid").and_then(|s| s.parse::<u32>().ok());
        match self.pending_ops.accept(
            Instant::now(),
            self.handle.lease().generation.0,
            rc,
            failure,
            cid,
        ) {
            Some(Reply::Done(f)) => self.publish_op(f),
            Some(Reply::Icon {
                id,
                code,
                cid,
                icon_id,
            }) => {
                let cmd = channel::icon_perm(cid, icon_id).wire(Some(&code));
                if !self
                    .client
                    .as_ref()
                    .is_some_and(|c| c.send_command(cmd).is_ok())
                    && let Some(f) = self
                        .pending_ops
                        .finish(&id, Some("频道已创建，但图标设置结果尚未确认".into()))
                {
                    self.publish_op(f);
                }
            }
            None => {}
        }
    }
    pub(super) fn publish_op(&mut self, result: Finished) {
        if result.error.as_deref() == Some(super::pending_operations::TIMEOUT) {
            self.outcomes.timeouts += 1;
        }
        self.emit(json!({"t":"chanOp","id":result.id,"label":result.label,"ok":result.ok,"error":result.error}));
    }
    pub(super) fn expire_operations(&mut self) {
        let now = Instant::now();
        for f in self
            .pending_ops
            .expire(now, self.handle.lease().generation.0)
        {
            self.publish_op(f);
        }
        self.person_queries.retain(|_, deadline| now < *deadline);
    }
    pub(super) fn before_model(&mut self, cmd: &Command) {
        for v in self.server_events.before(&self.model, &self.nickname, cmd) {
            self.emit(v);
        }
        if cmd.name == "notifyclientpoke" {
            self.emit(events::poke(cmd));
        }
        if matches!(cmd.name.as_str(), "clientinfo" | "clientvariables")
            && let Some(clid) = cmd
                .get("return_code")
                .and_then(|rc| rc.strip_prefix("person-"))
                .and_then(|s| s.parse::<u32>().ok())
            && self.person_queries.contains_key(&clid)
            && let Some(v) = events::person(cmd, clid)
        {
            self.person_queries.remove(&clid);
            self.emit(v);
        }
    }
}
