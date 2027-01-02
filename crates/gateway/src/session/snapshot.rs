use super::Session;
use serde_json::{Value, json};
use tsproto::model::{Fields, ServerModel, flag, int, text, unsigned_icon};
fn nullable_int(f: &Fields, key: &str) -> Value {
    f.get(key)
        .and_then(|v| v.parse::<i64>().ok())
        .map_or(Value::Null, |v| json!(v))
}
fn nullable_text(f: &Fields, key: &str) -> Value {
    f.get(key).map_or(Value::Null, |v| json!(v))
}
fn valid_https(v: &str) -> bool {
    v.to_ascii_lowercase().starts_with("https://")
}
fn server(m: &ServerModel, cached: Option<&str>) -> Value {
    let f = &m.server;
    let gfx = text(f, "virtualserver_hostbanner_gfx_url");
    let link = text(f, "virtualserver_hostbanner_url");
    let host = text(f, "virtualserver_hostbutton_url");
    let tooltip = text(f, "virtualserver_hostbutton_tooltip");
    json!({"maxClients":nullable_int(f,"virtualserver_maxclients"),"clientsOnline":nullable_int(f,"virtualserver_clientsonline"),
    "channelsOnline":nullable_int(f,"virtualserver_channelsonline"),"uptime":nullable_int(f,"virtualserver_uptime"),"receivedAt":m.received_at,
    "createdAt":nullable_int(f,"virtualserver_created"),"platform":nullable_text(f,"virtualserver_platform"),"version":nullable_text(f,"virtualserver_version"),
    "passwordRequired":m.password_required,"bannerUrl":if valid_https(gfx){Some(gfx)}else{cached},"bannerLink":valid_https(link).then_some(link),
    "hostbuttonUrl":host.starts_with("http").then_some(host),"hostbuttonTooltip":(!tooltip.trim().is_empty()).then_some(tooltip)})
}
pub(super) fn client(m: &ServerModel, id: u32) -> Value {
    let f = &m.clients[&id].fields;
    let cg = int(f, "client_channel_group_id", 0) as u32;
    let group = m.channel_groups.get(&cg);
    let sg: Vec<_> = text(f, "client_servergroups")
        .split(',')
        .filter_map(|s| s.trim().parse::<u32>().ok())
        .filter_map(|id| m.server_groups.get(&id).map(|f| (id, f)))
        .collect();
    let mut badges = vec![];
    let mut add = |v| {
        if v > 0 && !badges.contains(&v) {
            badges.push(v)
        }
    };
    if let Some(g) = group {
        add(unsigned_icon(text(g, "iconid")))
    }
    let mut sorted = sg.clone();
    sorted.sort_by_key(|(id, g)| (int(g, "sortid", 0), *id));
    for (_, g) in sorted {
        add(unsigned_icon(text(g, "iconid")))
    }
    add(unsigned_icon(text(f, "client_icon_id")));
    let tag = serde_json::from_str::<Value>(text(f, "client_user_tag"))
        .ok()
        .and_then(|x| {
            x.get("tag")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
        })
        .unwrap_or_default();
    let avatar = text(f, "client_base64HashClientUID");
    let avatar = if (32..=128).contains(&avatar.len())
        && avatar.bytes().all(|b| (b'a'..=b'p').contains(&b))
    {
        avatar
    } else {
        ""
    };
    let picture = text(f, "client_myteamspeak_avatar");
    let picture = picture.split_once(',').map_or(picture, |(_, s)| s);
    let picture = picture
        .strip_prefix("https://storage.googleapis.com/ts-sys-myts-avatars/")
        .and_then(|s| s.split_once('/'))
        .filter(|(a, b)| {
            !a.is_empty()
                && a.len() <= 64
                && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !b.is_empty()
                && b.len() <= 20
                && b.bytes().all(|b| b.is_ascii_digit())
        })
        .map_or("", |_| picture);
    json!({"id":id,"nickname":f.get("client_nickname").cloned().unwrap_or_else(||format!("Client {id}")),"uid":text(f,"client_unique_identifier"),
    "talking":flag(f,"talking",false),"away":flag(f,"client_away",false),"awayMessage":text(f,"client_away_message"),
    "inputMuted":flag(f,"client_input_muted",false),"outputMuted":flag(f,"client_output_muted",false),"talkPower":int(f,"client_talk_power",0),
    "isTalker":flag(f,"client_is_talker",false),"priority":flag(f,"client_is_priority_speaker",false),"streaming":flag(f,"client_is_streaming",false),
    "avatar":text(f,"client_flag_avatar"),"avatarName":avatar,"myTeamSpeakAvatar":picture,"userTag":tag,"description":text(f,"client_description"),
    "country":text(f,"client_country"),"platform":text(f,"client_platform"),"version":text(f,"client_version"),"connectionTime":int(f,"client_connection_start_time",0),
    "channelGroup":group.map_or("",|g|text(g,"name")),"serverGroups":sg.iter().map(|(_,g)|text(g,"name")).collect::<Vec<_>>(),"badges":badges})
}
fn tree(m: &ServerModel, nodes: &[tsproto::model::Node]) -> Vec<Value> {
    nodes.iter().map(|node|{let id=node.id;
        let ch=&m.channels[&id];let f=&ch.fields;let parent=ch.parent;
        let name=f.get("channel_name").cloned().unwrap_or_else(||format!("Channel {id}"));
        let permanent=flag(f,"channel_flag_permanent",true);
        let spacer=name.strip_prefix('[').and_then(|s|s.split_once(']')).filter(|(a,_)|a.to_ascii_lowercase().contains("spacer"));
        json!({"id":id,"parent":parent,"name":name,"display":spacer.map_or(name.as_str(),|(_,s)|s),"spacer":parent==0&&permanent&&spacer.is_some(),
        "password":flag(f,"channel_flag_password",false),"topic":text(f,"channel_topic"),"codec":int(f,"channel_codec",4),"quality":int(f,"channel_codec_quality",6),
        "description":text(f,"channel_description"),"kind":if permanent{"permanent"}else if flag(f,"channel_flag_semi_permanent",false){"semi"}else{"temporary"},
        "order":ch.order,"iconId":unsigned_icon(text(f,"channel_icon_id")),"neededTalkPower":int(f,"channel_needed_talk_power",0),
        "maxClients":if flag(f,"channel_flag_maxclients_unlimited",false){-1}else{int(f,"channel_maxclients",-1)},
        "clients":node.clients.iter().map(|cid|client(m,*cid)).collect::<Vec<_>>(),"children":tree(m,&node.children)})
    }).collect()
}
pub fn snapshot(s: &Session) -> Value {
    let m = &s.model;
    let own = m.clients.get(&u32::from(m.own_id));
    json!({"t":"state","phase":s.phase,"recovery":s.recovery,"voiceUid":s.voice_uid,"disconnect":s.disconnect,"joinError":s.join_error,"error":s.error,
    "address":s.address,"nickname":s.nickname,"serverName":text(&m.server,"virtualserver_name"),"welcome":text(&m.server,"virtualserver_welcomemessage"),
    "ownId":m.own_id,"ownChannel":m.own_channel(),"inputMuted":s.input_muted,"outputMuted":s.output_muted,
    "away":own.is_some_and(|c|flag(&c.fields,"client_away",false)),"awayMessage":own.map_or("",|c|text(&c.fields,"client_away_message")),
    "clientCount":m.clients.values().filter(|c|int(&c.fields,"client_type",0)==0).count(),"fileToken":s.handle.file_token(),"avatarToken":s.handle.avatar_token(),
    "webLive":s.rtc.list(s.handle.lease()),"server":server(m,s.banner_url.as_deref()),"tree":tree(m,&m.tree())})
}
