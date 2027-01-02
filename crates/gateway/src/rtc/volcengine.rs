use super::sign;
use base64::{Engine, engine::general_purpose::STANDARD};
use rand_core::{OsRng, RngCore};
use serde_json::{Value, json};
pub(super) fn issue(app: &str, secret: &str, grant: &super::Grant<'_>) -> Option<Value> {
    let super::Grant {
        room,
        identity,
        publish,
        now,
        ..
    } = *grant;
    let now = u32::try_from(now).ok()?;
    let mut msg = Vec::with_capacity(92);
    for n in [OsRng.next_u32(), now, now.checked_add(21600)?] {
        msg.extend(n.to_le_bytes());
    }
    bytes(&mut msg, room.as_bytes())?;
    bytes(&mut msg, identity.as_bytes())?;
    let first = if publish { 0u16 } else { 4u16 };
    msg.extend((5 - first).to_le_bytes());
    for privilege in first..=4 {
        msg.extend(privilege.to_le_bytes());
        msg.extend(0u32.to_le_bytes());
    }
    let mut signed = Vec::new();
    bytes(&mut signed, &msg)?;
    bytes(&mut signed, sign(secret, &msg).as_ref())?;
    Some(
        json!({"ok":true,"provider":"volcengine","appId":app,"room":room,"userId":identity,"token":format!("001{app}{}",STANDARD.encode(signed))}),
    )
}
fn bytes(out: &mut Vec<u8>, data: &[u8]) -> Option<()> {
    out.extend(u16::try_from(data.len()).ok()?.to_le_bytes());
    out.extend(data);
    Some(())
}
