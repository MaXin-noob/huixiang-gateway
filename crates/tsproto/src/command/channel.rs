//! Channel settings and exact TeamSpeak command formats from Kotlin ChannelEdits.
use crate::{
    command::codec::build,
    handshake::crypto,
    model::{Channel, flag, int, text, unsigned_icon},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Permanent,
    Semi,
    Temporary,
}
impl Kind {
    pub fn parse(v: &str, fallback: Self) -> Self {
        match v {
            "permanent" => Self::Permanent,
            "semi" => Self::Semi,
            "temporary" => Self::Temporary,
            _ => fallback,
        }
    }
}
#[derive(Clone)]
pub struct Settings {
    pub name: String,
    pub description: String,
    pub kind: Kind,
    pub password: bool,
    pub new_password: String,
    pub codec: i32,
    pub quality: i32,
    pub max_clients: i32,
    pub parent: u32,
    pub after: u32,
    pub icon_id: i64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            kind: Kind::Permanent,
            password: false,
            new_password: String::new(),
            codec: 4,
            quality: 6,
            max_clients: -1,
            parent: 0,
            after: 0,
            icon_id: 0,
        }
    }
}
impl Settings {
    pub fn from_channel(id: u32, ch: &Channel) -> Self {
        let f = &ch.fields;
        Self {
            name: f
                .get("channel_name")
                .cloned()
                .unwrap_or_else(|| format!("Channel {id}")),
            description: text(f, "channel_description").into(),
            kind: if flag(f, "channel_flag_permanent", true) {
                Kind::Permanent
            } else if flag(f, "channel_flag_semi_permanent", false) {
                Kind::Semi
            } else {
                Kind::Temporary
            },
            password: flag(f, "channel_flag_password", false),
            new_password: String::new(),
            codec: int(f, "channel_codec", 4) as i32,
            quality: int(f, "channel_codec_quality", 6) as i32,
            max_clients: if flag(f, "channel_flag_maxclients_unlimited", false) {
                -1
            } else {
                int(f, "channel_maxclients", -1) as i32
            },
            parent: ch.parent,
            after: ch.order,
            icon_id: unsigned_icon(text(f, "channel_icon_id")),
        }
    }
}
pub struct Edit {
    pub name: &'static str,
    pub params: Vec<(&'static str, String)>,
}
impl Edit {
    pub fn new(name: &'static str, params: Vec<(&'static str, String)>) -> Self {
        Self { name, params }
    }
    pub fn wire(&self, code: Option<&str>) -> Vec<u8> {
        let mut params: Vec<_> = self
            .params
            .iter()
            .map(|(k, v)| (*k, Some(v.as_str())))
            .collect();
        params.push(("return_code", code));
        build(self.name, &params).into_bytes()
    }
}
fn flags(kind: Kind, both: bool) -> Vec<(&'static str, String)> {
    match kind {
        Kind::Permanent => {
            let mut p = vec![("channel_flag_permanent", "1".into())];
            if both {
                p.push(("channel_flag_semi_permanent", "0".into()));
            }
            p
        }
        Kind::Semi => {
            let mut p = vec![("channel_flag_semi_permanent", "1".into())];
            if both {
                p.push(("channel_flag_permanent", "0".into()));
            }
            p
        }
        Kind::Temporary => {
            if both {
                vec![
                    ("channel_flag_permanent", "0".into()),
                    ("channel_flag_semi_permanent", "0".into()),
                ]
            } else {
                vec![]
            }
        }
    }
}
fn limits(n: i32) -> Vec<(&'static str, String)> {
    if n < 0 {
        vec![("channel_flag_maxclients_unlimited", "1".into())]
    } else {
        vec![
            ("channel_flag_maxclients_unlimited", "0".into()),
            ("channel_maxclients", n.to_string()),
        ]
    }
}
pub fn create(s: &Settings) -> Edit {
    let mut p = vec![("channel_name", s.name.trim().into())];
    if s.parent != 0 {
        p.push(("cpid", s.parent.to_string()));
    }
    p.push(("channel_order", s.after.to_string()));
    if !s.description.trim().is_empty() {
        p.push(("channel_description", s.description.trim().into()));
    }
    p.push(("channel_codec", s.codec.to_string()));
    p.push(("channel_codec_quality", s.quality.to_string()));
    if s.password && !s.new_password.is_empty() {
        p.push(("channel_password", crypto::hash_password(&s.new_password)));
    }
    p.extend(flags(s.kind, false));
    p.extend(limits(s.max_clients));
    Edit::new("channelcreate", p)
}
pub fn icon_perm(cid: u32, icon_id: i64) -> Edit {
    let mut p = vec![("cid", cid.to_string()), ("permsid", "i_icon_id".into())];
    if icon_id > 0 {
        p.push(("permvalue", icon_id.to_string()));
        Edit::new("channeladdperm", p)
    } else {
        Edit::new("channeldelperm", p)
    }
}
pub fn edit(cid: u32, old: &Settings, s: &Settings) -> Vec<Edit> {
    let mut edits = vec![];
    let mut p = vec![("cid", cid.to_string())];
    if s.name.trim() != old.name {
        p.push(("channel_name", s.name.trim().into()));
    }
    if s.description.trim() != old.description.trim() {
        p.push(("channel_description", s.description.trim().into()));
    }
    if s.kind != old.kind {
        p.extend(flags(s.kind, true));
    }
    if !s.password && old.password {
        p.push(("channel_password", String::new()));
    } else if s.password && !s.new_password.is_empty() {
        p.push(("channel_password", crypto::hash_password(&s.new_password)));
    }
    if s.codec != old.codec {
        p.push(("channel_codec", s.codec.to_string()));
    }
    if s.quality != old.quality {
        p.push(("channel_codec_quality", s.quality.to_string()));
    }
    if s.max_clients != old.max_clients {
        p.extend(limits(s.max_clients));
    }
    if p.len() > 1 {
        edits.push(Edit::new("channeledit", p));
    }
    if s.icon_id != old.icon_id {
        edits.push(icon_perm(cid, s.icon_id));
    }
    if s.parent != old.parent {
        edits.push(Edit::new(
            "channelmove",
            vec![
                ("cid", cid.to_string()),
                ("cpid", s.parent.to_string()),
                ("order", s.after.to_string()),
            ],
        ));
    } else if s.after != old.after {
        edits.push(Edit::new(
            "channeledit",
            vec![
                ("cid", cid.to_string()),
                ("channel_order", s.after.to_string()),
            ],
        ));
    }
    edits
}
pub fn delete(cid: u32) -> Edit {
    Edit::new(
        "channeldelete",
        vec![("cid", cid.to_string()), ("force", "1".into())],
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icon_perm_adds_permission_when_positive() {
        let e = icon_perm(42, 12345);
        assert_eq!(e.name, "channeladdperm");
        assert_eq!(
            e.params,
            vec![
                ("cid", "42".into()),
                ("permsid", "i_icon_id".into()),
                ("permvalue", "12345".into())
            ]
        );
    }
    #[test]
    fn icon_perm_deletes_permission_when_cleared() {
        let e = icon_perm(7, 0);
        assert_eq!(e.name, "channeldelperm");
        assert_eq!(
            e.params,
            vec![("cid", "7".into()), ("permsid", "i_icon_id".into())]
        );
    }
    #[test]
    fn create_does_not_send_read_only_channel_icon_id() {
        let s = Settings {
            name: "x".into(),
            icon_id: 99,
            ..Default::default()
        };
        let e = create(&s);
        assert_eq!(e.name, "channelcreate");
        assert!(
            !e.params
                .iter()
                .any(|(k, _)| matches!(*k, "channel_icon_id" | "i_icon_id"))
        );
    }
    #[test]
    fn edit_differences_reorder_and_hashed_password() {
        let old = Settings {
            name: "old".into(),
            parent: 1,
            after: 2,
            password: true,
            icon_id: 5,
            ..Default::default()
        };
        let mut s = old.clone();
        s.name = "new ".into();
        s.kind = Kind::Semi;
        s.new_password = "fixture".into();
        s.icon_id = 0;
        s.after = 9;
        let e = edit(6, &old, &s);
        assert_eq!(
            e.iter().map(|e| e.name).collect::<Vec<_>>(),
            vec!["channeledit", "channeldelperm", "channeledit"]
        );
        assert!(
            e[0].params
                .contains(&("channel_password", crypto::hash_password("fixture")))
        );
        assert_eq!(
            e[2].params,
            vec![("cid", "6".into()), ("channel_order", "9".into())]
        );
        s.parent = 3;
        let e = edit(6, &old, &s);
        assert_eq!(e[2].name, "channelmove");
        assert_eq!(
            e[2].params,
            vec![
                ("cid", "6".into()),
                ("cpid", "3".into()),
                ("order", "9".into())
            ]
        );
        assert!(edit(6, &old, &old).is_empty());
    }
}
