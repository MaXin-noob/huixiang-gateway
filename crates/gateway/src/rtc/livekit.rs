use super::sign;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as URL64};
use serde_json::{Value, json};
pub(super) fn issue(url: &str, key: &str, secret: &str, grant: &super::Grant<'_>) -> Option<Value> {
    let super::Grant {
        room,
        identity,
        name,
        publish,
        now,
    } = *grant;
    let header = URL64.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = json!({"iss":key,"sub":identity,"name":name,"nbf":now.saturating_sub(10),"exp":now+21600,
                    "video":{"room":room,"roomJoin":true,"canPublish":publish,"canSubscribe":true,"canPublishData":false}});
    let data = format!("{header}.{}", URL64.encode(claims.to_string()));
    Some(
        json!({"ok":true,"provider":"livekit","url":url,"token":format!("{data}.{}",URL64.encode(sign(secret,data.as_bytes()).as_ref()))}),
    )
}
