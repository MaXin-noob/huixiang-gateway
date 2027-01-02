//! Server model kept independent of the browser wire format.
use crate::command::codec::{Command, Parameters};
use std::collections::{BTreeMap, BTreeSet};
pub type Fields = BTreeMap<String, String>;
const MAX_ENTRIES: usize = 4096;
const MAX_FIELD: usize = 4096;
pub fn int(g: &Fields, key: &str, default: i64) -> i64 {
    g.get(key).and_then(|s| s.parse().ok()).unwrap_or(default)
}
pub fn text<'a>(g: &'a Fields, key: &str) -> &'a str {
    g.get(key).map(String::as_str).unwrap_or("")
}
pub fn flag(g: &Fields, key: &str, default: bool) -> bool {
    g.get(key).map_or(default, |s| s == "1")
}
fn value<'a>(g: &'a Parameters, key: &str) -> Option<&'a str> {
    g.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}
fn id(g: &Parameters, key: &str) -> Option<u32> {
    value(g, key)?.parse::<u32>().ok().filter(|v| *v > 0)
}
fn merge(dst: &mut Fields, src: &Parameters, prefix: &str) {
    // Never retain credentials or other private protocol values in the exposed model.
    for (k, v) in src {
        if k.starts_with(prefix)
            && k.len() <= 100
            && v.len() <= MAX_FIELD
            && !matches!(
                k.as_str(),
                "virtualserver_password"
                    | "channel_password"
                    | "client_login_password"
                    | "client_myteamspeak_id"
            )
            && (dst.contains_key(k) || dst.len() < 128)
        {
            dst.insert(k.clone(), v.clone());
        }
    }
}
#[derive(Default)]
pub struct ServerModel {
    pub own_id: u16,
    pub server: Fields,
    pub channels: BTreeMap<u32, Channel>,
    pub clients: BTreeMap<u32, Client>,
    pub server_groups: BTreeMap<u32, Fields>,
    pub channel_groups: BTreeMap<u32, Fields>,
    pub received_at: Option<u64>,
    pub password_required: Option<bool>,
    pub password_revision: u64,
    overflowed: bool,
}
#[derive(Default)]
pub struct Channel {
    pub parent: u32,
    pub order: u32,
    pub fields: Fields,
}
#[derive(Default)]
pub struct Client {
    pub channel: u32,
    pub fields: Fields,
}
pub struct Node {
    pub id: u32,
    pub clients: Vec<u32>,
    pub children: Vec<Node>,
}
impl ServerModel {
    pub fn set_talking(&mut self, id: u16, talking: bool) -> bool {
        let Some(c) = self.clients.get_mut(&u32::from(id)) else {
            return false;
        };
        if flag(&c.fields, "talking", false) == talking {
            return false;
        };
        c.fields
            .insert("talking".into(), if talking { "1" } else { "0" }.into());
        true
    }
    pub fn bounded(&self) -> bool {
        if self.overflowed {
            return false;
        }
        let bytes = |f: &Fields| f.iter().map(|(k, v)| k.len() + v.len() + 64).sum::<usize>();
        bytes(&self.server)
            + self
                .channels
                .values()
                .map(|c| bytes(&c.fields))
                .sum::<usize>()
            + self
                .clients
                .values()
                .map(|c| bytes(&c.fields))
                .sum::<usize>()
            + self.server_groups.values().map(bytes).sum::<usize>()
            + self.channel_groups.values().map(bytes).sum::<usize>()
            <= 4 * 1024 * 1024
    }
    pub fn own_channel(&self) -> u32 {
        self.clients
            .get(&u32::from(self.own_id))
            .map_or(0, |c| c.channel)
    }
    pub fn apply(&mut self, cmd: &Command) -> bool {
        match cmd.name.as_str() {
            "initserver" | "notifyserverupdated" | "servergetvariables" => {
                if cmd.name == "initserver" {
                    self.own_id = cmd.get("aclid").and_then(|s| s.parse().ok()).unwrap_or(0);
                }
                for g in &cmd.groups {
                    if let Some(password) = value(g, "virtualserver_password") {
                        self.password_required = Some(!password.is_empty());
                        self.password_revision = self.password_revision.saturating_add(1);
                    }
                    merge(&mut self.server, g, "virtualserver_");
                }
                if cmd.get("virtualserver_uptime").is_some() {
                    self.received_at = Some(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as u64,
                    );
                }
            }
            "channellist"
            | "notifychannelcreated"
            | "notifychanneledited"
            | "notifychannelmoved"
            | "channelgetdescription" => {
                for g in &cmd.groups {
                    let Some(cid) = id(g, "cid") else { continue };
                    if !self.channels.contains_key(&cid) && self.channels.len() >= MAX_ENTRIES {
                        self.overflowed = true;
                        continue;
                    }
                    if !matches!(cmd.name.as_str(), "channellist" | "notifychannelcreated")
                        && !self.channels.contains_key(&cid)
                    {
                        continue;
                    }
                    let ch = self.channels.entry(cid).or_default();
                    let parent = value(g, "cpid")
                        .or_else(|| value(g, "pid"))
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or(ch.parent);
                    let order = value(g, "channel_order")
                        .or_else(|| value(g, "order"))
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or(ch.order);
                    let old = (ch.parent, ch.order);
                    ch.parent = parent;
                    ch.order = order;
                    merge(&mut ch.fields, g, "channel_");
                    if cmd.name == "notifychannelcreated"
                        || (matches!(
                            cmd.name.as_str(),
                            "notifychanneledited" | "notifychannelmoved"
                        ) && old != (parent, order))
                    {
                        for (other, c) in &mut self.channels {
                            if *other != cid && c.parent == old.0 && c.order == cid {
                                c.order = old.1;
                            }
                        }
                        for (other, c) in &mut self.channels {
                            if *other != cid && c.parent == parent && c.order == order {
                                c.order = cid;
                            }
                        }
                    }
                }
            }
            "notifychanneldeleted" => {
                for g in &cmd.groups {
                    if let Some(cid) = id(g, "cid")
                        && let Some(ch) = self.channels.remove(&cid)
                    {
                        for c in self.channels.values_mut() {
                            if c.parent == ch.parent && c.order == cid {
                                c.order = ch.order;
                            }
                        }
                    }
                }
                loop {
                    let orphans: Vec<_> = self
                        .channels
                        .iter()
                        .filter(|(_, c)| c.parent != 0 && !self.channels.contains_key(&c.parent))
                        .map(|(id, _)| *id)
                        .collect();
                    if orphans.is_empty() {
                        break;
                    }
                    for cid in orphans {
                        self.channels.remove(&cid);
                    }
                }
            }
            "notifycliententerview" | "notifyclientmoved" | "notifyclientupdated" => {
                let mut target = None;
                for g in &cmd.groups {
                    target = value(g, "ctid")
                        .and_then(|s| s.parse::<u32>().ok())
                        .or(target);
                    let Some(cid) = id(g, "clid") else { continue };
                    if !self.clients.contains_key(&cid)
                        && (self.clients.len() >= MAX_ENTRIES
                            || cmd.name != "notifycliententerview")
                    {
                        continue;
                    }
                    let c = self.clients.entry(cid).or_default();
                    if let Some(ch) = target {
                        c.channel = ch;
                    }
                    if cmd.name == "notifyclientmoved" {
                        c.fields.insert("talking".into(), "0".into());
                    }
                    merge(&mut c.fields, g, "client_");
                }
            }
            "notifyclientleftview" => {
                for g in &cmd.groups {
                    if let Some(cid) = id(g, "clid") {
                        self.clients.remove(&cid);
                    }
                }
            }
            "notifystreaminfo" | "notifystreamstarted" | "notifystreamstopped" => {
                let sid = cmd
                    .get("id")
                    .or_else(|| cmd.get("stream_id"))
                    .filter(|s| !s.is_empty() && s.len() <= 256);
                let stopped = cmd.name == "notifystreamstopped";
                let clid = cmd.get("clid").and_then(|v| v.parse().ok()).or_else(|| {
                    if stopped {
                        self.clients
                            .iter()
                            .find(|(_, c)| {
                                sid.is_some()
                                    && c.fields.get("stream_id").map(String::as_str) == sid
                            })
                            .map(|(id, _)| *id)
                    } else {
                        None
                    }
                });
                let Some(c) = clid.and_then(|id| self.clients.get_mut(&id)) else {
                    return false;
                };
                if stopped {
                    c.fields.remove("stream_id");
                } else if let Some(s) = sid {
                    c.fields.insert("stream_id".into(), s.into());
                } else {
                    return false;
                }
                c.fields.insert(
                    "client_is_streaming".into(),
                    if stopped { "0" } else { "1" }.into(),
                );
            }
            "notifytalkstatuschange" => {
                for g in &cmd.groups {
                    if let Some(cid) = id(g, "clid")
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.fields
                            .insert("talking".into(), value(g, "status").unwrap_or("0").into());
                    }
                }
            }
            "notifyservergrouplist"
            | "servergrouplist"
            | "notifychannelgrouplist"
            | "channelgrouplist" => {
                let (groups, key) = if cmd.name.contains("server") {
                    (&mut self.server_groups, "sgid")
                } else {
                    (&mut self.channel_groups, "cgid")
                };
                read_groups(groups, key, &cmd.groups, None);
            }
            name if name.starts_with("sgid=") || name.starts_with("cgid=") => {
                let (key, num) = name.split_once('=').unwrap();
                let groups = if key == "sgid" {
                    &mut self.server_groups
                } else {
                    &mut self.channel_groups
                };
                read_groups(groups, key, &cmd.groups, num.parse().ok());
            }
            "notifyservergroupclientadded" | "notifyservergroupclientdeleted" => {
                for g in &cmd.groups {
                    if let Some(cid) = id(g, "clid")
                        && let Some(sgid) = id(g, "sgid")
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        let mut ids: Vec<u32> = text(&c.fields, "client_servergroups")
                            .split(',')
                            .filter_map(|s| s.parse().ok())
                            .filter(|v| *v != sgid)
                            .collect();
                        if cmd.name == "notifyservergroupclientadded" {
                            ids.push(sgid);
                        }
                        c.fields.insert(
                            "client_servergroups".into(),
                            ids.iter().map(u32::to_string).collect::<Vec<_>>().join(","),
                        );
                    }
                }
            }
            "notifyclientchannelgroupchanged" => {
                for g in &cmd.groups {
                    if let Some(cid) = id(g, "clid")
                        && let Some(cgid) = id(g, "cgid")
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.fields
                            .insert("client_channel_group_id".into(), cgid.to_string());
                    }
                }
            }
            _ => return false,
        }
        true
    }
    /// Build adjacency once per snapshot, then traverse at bounded depth.
    pub fn tree(&self) -> Vec<Node> {
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let mut members: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&id, c) in &self.channels {
            children.entry(c.parent).or_default().push(id);
        }
        for (&id, c) in &self.clients {
            if int(&c.fields, "client_type", 0) == 0 {
                members.entry(c.channel).or_default().push(id);
            }
        }
        for ids in members.values_mut() {
            ids.sort_by_cached_key(|id| {
                let f = &self.clients[id].fields;
                (
                    std::cmp::Reverse(int(f, "client_talk_power", 0)),
                    text(f, "client_nickname").to_lowercase(),
                )
            });
        }
        for ids in children.values_mut() {
            let after: BTreeMap<_, _> = ids
                .iter()
                .map(|id| (self.channels[id].order, *id))
                .collect();
            let mut seen = BTreeSet::new();
            let mut ordered = vec![];
            let mut prev = 0;
            while let Some(&id) = after.get(&prev) {
                if !seen.insert(id) {
                    break;
                }
                ordered.push(id);
                prev = id;
            }
            ordered.extend(ids.iter().copied().filter(|id| !seen.contains(id)));
            *ids = ordered;
        }
        fn build(
            parent: u32,
            depth: u8,
            children: &BTreeMap<u32, Vec<u32>>,
            members: &BTreeMap<u32, Vec<u32>>,
        ) -> Vec<Node> {
            if depth > 64 {
                return vec![];
            }
            children
                .get(&parent)
                .into_iter()
                .flatten()
                .map(|&id| Node {
                    id,
                    clients: members.get(&id).cloned().unwrap_or_default(),
                    children: build(id, depth + 1, children, members),
                })
                .collect()
        }
        build(0, 0, &children, &members)
    }
}
fn read_groups(
    groups: &mut BTreeMap<u32, Fields>,
    key: &str,
    params: &[Parameters],
    first: Option<u32>,
) {
    for (i, g) in params.iter().enumerate() {
        let Some(gid) = id(g, key).or(if i == 0 { first } else { None }) else {
            continue;
        };
        if groups.len() >= MAX_ENTRIES && !groups.contains_key(&gid) {
            continue;
        }
        let fields = groups.entry(gid).or_default();
        for k in ["name", "iconid", "sortid"] {
            if let Some(v) = value(g, k)
                && v.len() <= MAX_FIELD
            {
                fields.insert(k.into(), v.into());
            }
        }
    }
}
pub fn unsigned_icon(s: &str) -> i64 {
    s.parse::<i64>()
        .ok()
        .map_or(0, |v| if v < 0 { v + (1i64 << 32) } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn apply(m: &mut ServerModel, raw: &str) {
        assert!(m.apply(&crate::command::codec::parse(raw).unwrap()));
    }
    #[test]
    fn initial_tree_order_members_groups_and_password_privacy() {
        let mut m = ServerModel::default();
        apply(
            &mut m,
            "initserver aclid=7 virtualserver_name=Fixture virtualserver_password=private",
        );
        assert_eq!(m.password_required, Some(true));
        assert!(!m.server.contains_key("virtualserver_password"));
        apply(
            &mut m,
            "channellist cid=2 pid=0 channel_order=1 channel_name=Second|cid=1 pid=0 channel_order=0 channel_name=First|cid=3 pid=1 channel_order=0 channel_name=Child",
        );
        apply(
            &mut m,
            "notifycliententerview ctid=1 clid=7 client_nickname=Z client_talk_power=4|clid=8 client_nickname=A client_talk_power=4|clid=9 client_type=1 client_nickname=Query|ctid=3 clid=10 client_nickname=Child",
        );
        apply(&mut m, "sgid=3 name=Guest iconid=-1|sgid=4 name=Other");
        apply(
            &mut m,
            "notifyclientupdated clid=7 client_servergroups=3 client_away=1",
        );
        let tree = m.tree();
        assert_eq!(tree.iter().map(|n| n.id).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(tree[0].clients, vec![8, 7]);
        assert_eq!(tree[0].children[0].id, 3);
        assert_eq!(tree[0].children[0].clients, vec![10]);
        assert_eq!(m.own_channel(), 1);
        assert_eq!(text(&m.server_groups[&3], "name"), "Guest");
        assert_eq!(
            unsigned_icon(text(&m.server_groups[&3], "iconid")),
            4294967295
        );
        apply(&mut m, "notifyclientmoved clid=7 ctid=3");
        assert_eq!(m.own_channel(), 3);
        apply(&mut m, "notifyclientleftview clid=10");
        assert_eq!(m.tree()[0].children[0].clients, vec![7]);
        apply(&mut m, "notifychanneldeleted cid=1");
        assert_eq!(m.tree().iter().map(|n| n.id).collect::<Vec<_>>(), vec![2]);
    }
    #[test]
    fn malformed_hierarchy_does_not_recurse_or_expose_orphans() {
        let mut m = ServerModel::default();
        apply(
            &mut m,
            "channellist cid=1 pid=0 channel_order=0|cid=2 pid=3|cid=3 pid=2|cid=4 pid=4|cid=5 pid=99|cid=6 pid=0 channel_order=6",
        );
        assert_eq!(
            m.tree().iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![1, 6]
        );
        assert!(m.bounded());
    }
}
#[cfg(test)]
mod password_tests {
    use super::*;
    #[test]
    fn password_state_only_boolean_or_null() {
        let mut m = ServerModel::default();
        assert_eq!(m.password_required, None);
        m.apply(
            &crate::command::codec::parse("initserver aclid=7 virtualserver_password=").unwrap(),
        );
        assert_eq!(m.password_required, Some(false));
        m.apply(
            &crate::command::codec::parse(
                "notifyserverupdated virtualserver_password=synthetic-secret",
            )
            .unwrap(),
        );
        assert_eq!(m.password_required, Some(true));
        assert!(!m.server.contains_key("virtualserver_password"));
    }
}
