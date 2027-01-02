//! Only the signed-in user's provider-issued material is used. Proof and server acceptance are distinct.
use super::{
    keys,
    myts::{self, Saved},
    net::Net,
    proto::*,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use curve25519_dalek::{constants::ED25519_BASEPOINT_POINT, scalar::Scalar};
use sha2::{Digest, Sha512};
use tsproto::command::codec;
use zeroize::{ZeroizeOnDrop, Zeroizing};
#[derive(ZeroizeOnDrop)]
pub struct Voice {
    pub id: Vec<u8>,
    pub time: u64,
    public: [u8; 32],
    secret: [u8; 32],
    attestation: Vec<u8>,
}
fn unique(f: &Fields, n: u32) -> R<&[u8]> {
    let mut i = f.items(n);
    let b = i.next().ok_or("MYTS_VOICE_MATERIAL_INVALID")?;
    if i.next().is_some() {
        return Err("MYTS_VOICE_MATERIAL_INVALID".into());
    }
    Ok(b)
}
fn material(s: &Saved) -> R<Fields> {
    let decoded = Zeroizing::new(
        STANDARD
            .decode(
                s.voice_material
                    .as_deref()
                    .ok_or("MYTS_VOICE_MATERIAL_UNAVAILABLE")?,
            )
            .map_err(|_| "MYTS_VOICE_MATERIAL_INVALID")?,
    );
    Fields::parse(&decoded)
}
impl Voice {
    pub fn read(s: &Saved) -> R<Self> {
        let m = material(s)?;
        let f = m.sub(9)?;
        let private = f.sub(2)?;
        let p = if let Some(encrypted) = private.b(1).filter(|b| !b.is_empty()) {
            if encrypted.len() != 112 {
                return Err("MYTS_VOICE_MATERIAL_INVALID".into());
            }
            let k = Zeroizing::new(
                STANDARD
                    .decode(s.sync_key.as_deref().ok_or("MYTS_VOICE_MATERIAL_INVALID")?)
                    .map_err(|_| "MYTS_VOICE_MATERIAL_INVALID")?,
            );
            keys::open_item(&k, encrypted)?
        } else {
            Zeroizing::new(unique(&private, 2)?.to_vec())
        };
        let public = unique(&f, 1)?
            .try_into()
            .map_err(|_| "MYTS_VOICE_MATERIAL_INVALID")?;
        let secret: [u8; 32] = p
            .as_slice()
            .try_into()
            .map_err(|_| "MYTS_VOICE_MATERIAL_INVALID")?;
        let id = unique(&f, 4)?;
        let sig = unique(&f, 5)?;
        let time = f.n(3).unwrap_or(0).swap_bytes();
        if id.len() != 33
            || !(65..=65536).contains(&sig.len())
            || time == 0
            || secret[31] & 0x80 != 0
        {
            return Err("MYTS_VOICE_MATERIAL_INVALID".into());
        }
        let scalar = Zeroizing::new(Scalar::from_bytes_mod_order(secret));
        if *scalar == Scalar::ZERO
            || (ED25519_BASEPOINT_POINT * *scalar).compress().to_bytes() != public
        {
            return Err("MYTS_VOICE_MATERIAL_INVALID".into());
        }
        Ok(Self {
            id: id.to_vec(),
            time,
            public,
            secret,
            attestation: sig.to_vec(),
        })
    }
    pub fn proof(&self, iv: &[u8]) -> Option<String> {
        let k = tsproto::handshake::crypto::derive_key_nonce(true, 0, 0, 8, iv).ok()?;
        let msg = Zeroizing::new([k.key.as_slice(), k.nonce.as_slice(), b"MyTeamSpeakID"].concat());
        let wide = Zeroizing::new(<[u8; 64]>::from(
            Sha512::new()
                .chain_update(self.secret)
                .chain_update(&*msg)
                .finalize(),
        ));
        let nonce = Zeroizing::new(Scalar::from_bytes_mod_order_wide(&wide));
        let first = (ED25519_BASEPOINT_POINT * *nonce).compress().to_bytes();
        let challenge = Scalar::from_bytes_mod_order_wide(
            &Sha512::new()
                .chain_update(first)
                .chain_update(self.public)
                .chain_update(&*msg)
                .finalize()
                .into(),
        );
        let secret = Zeroizing::new(Scalar::from_bytes_mod_order(self.secret));
        let sig = [first, (*nonce + challenge * *secret).to_bytes()].concat();
        Some(codec::build(
            "",
            &[
                ("myTeamspeakId", Some(&STANDARD.encode(&self.id))),
                ("acTime", Some(&self.time.to_string())),
                ("userPubKey", Some(&STANDARD.encode(self.public))),
                ("authSign", Some(&STANDARD.encode(sig))),
                ("pubSign", Some(&STANDARD.encode(&self.attestation[..64]))),
                (
                    "pubSignCert",
                    Some(&STANDARD.encode(&self.attestation[64..])),
                ),
            ],
        ))
    }
}
pub async fn metadata(net: &Net, s: &Saved) -> R<Vec<u8>> {
    let m = material(s)?;
    let cert = m.sub(10)?;
    let cert = unique(&cert, 1)?.to_vec();
    if cert.is_empty() {
        return Err("MYTS_VOICE_METADATA_INVALID".into());
    }
    let avatar = m.b(11).filter(|b| {
        Fields::parse(b).is_ok_and(|f| {
            f.b(1).is_some() && f.n(2).is_some() && f.b(3).is_some_and(|s| s.len() == 64)
        })
    });
    let res = net
        .rpc("user", "getSignedBadges", string(1, &s.token))
        .await
        .ok();
    let badges = res
        .as_ref()
        .filter(|f| f.n(2).unwrap_or(0) == 0)
        .and_then(|f| f.b(1))
        .filter(|b| {
            !b.is_empty()
                && b.len() <= 65536
                && Fields::parse(b).is_ok_and(|f| {
                    f.items(1).all(|b| {
                        Fields::parse(b).is_ok_and(|v| {
                            v.b(1).is_some()
                                && v.n(3).is_some()
                                && v.b(2).is_some_and(|s| s.len() == 64)
                        })
                    })
                })
        });
    Ok(codec::build_bytes(
        "updatemytsdata",
        &[
            ("myts_certificate", Some(&cert)),
            ("myts_avatar", avatar),
            ("myts_signed_badge", badges),
            ("return_code", Some(b"quiet-myts-data")),
        ],
    ))
}
pub async fn chat_tag(net: &Net, s: &Saved) -> R<String> {
    let (_, id, _) = myts::chat_creds(net, s).await?;
    let payload = || [string(1, &s.token), string(2, &id)].concat();
    let list = net
        .rpc("tschat", "getActiveIdentifierList", payload())
        .await?;
    if list.sub(2)?.n(1) != Some(1) {
        return Err("MYTS_TAG_INVALID".into());
    }
    let mut active = vec![];
    for b in list.items(1) {
        let f = Fields::parse(b)?;
        if f.n(3) == Some(1) {
            active.push(f)
        }
    }
    if active.len() != 1 || active[0].s(2) != id {
        return Err("MYTS_TAG_NO_PRIMARY_IDENTIFIER".into());
    }
    let tag = active[0].s(1);
    if tag.trim().is_empty() || tag.chars().count() > 100 || tag.chars().any(char::is_control) {
        return Err("MYTS_TAG_INVALID".into());
    }
    let f = net
        .rpc("tschat", "requestSignedAllowedIdentifierList", payload())
        .await?;
    if f.b(2).is_some() && f.sub(2)?.n(1) != Some(1) {
        return Err("MYTS_TAG_INVALID".into());
    }
    let b = unique(&f, 1)?;
    if b.len() > 8192 {
        return Err("MYTS_TAG_INVALID".into());
    }
    let t = Fields::parse(b)?;
    if unique(&t, 1)?.len() != 64
        || !(1..=4096).contains(&unique(&t, 2)?.len())
        || t.n(3).unwrap_or(0) == 0
        || !t.sub(4)?.items(1).any(|b| b == tag.as_bytes())
    {
        return Err("MYTS_SIGNED_IDENTIFIER_TAG_MISMATCH".into());
    }
    let j=serde_json::json!({"myts_token":STANDARD.encode(b),"tag":tag,"updated":super::oauth::now()}).to_string();
    if j.len() > 1024 {
        return Err("MYTS_TAG_TOO_LARGE".into());
    }
    Ok(codec::build(
        "clientupdate",
        &[
            ("client_user_tag", Some(&j)),
            ("return_code", Some("quiet-myts-tag")),
        ],
    ))
}
