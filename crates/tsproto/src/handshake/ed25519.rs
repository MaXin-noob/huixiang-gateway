//! TS license uses Edwards point arithmetic, not X25519 or EdDSA signing.
use crate::error::{ProtocolError as E, Result};
use curve25519_dalek::{
    constants::ED25519_BASEPOINT_POINT,
    edwards::{CompressedEdwardsY, EdwardsPoint},
    scalar::Scalar,
    traits::IsIdentity,
};

fn point(raw: &[u8; 32]) -> Result<EdwardsPoint> {
    let p = CompressedEdwardsY(*raw).decompress().ok_or(E::InvalidKey)?;
    // For valid prime-subgroup points reducing scalar modulo the group order is exact.
    // Reject invalid encodings and small-order/torsion-containing inputs instead of weakening authentication.
    if p.compress().to_bytes() != *raw || !p.is_torsion_free() || p.is_identity() {
        return Err(E::InvalidKey);
    }
    Ok(p)
}
fn scalar(raw: &[u8; 32]) -> Scalar {
    let mut raw = *raw;
    raw[31] &= 0x7f;
    Scalar::from_bytes_mod_order(raw)
}
fn output(p: EdwardsPoint) -> Result<[u8; 32]> {
    if p.is_identity() {
        Err(E::InvalidKey)
    } else {
        Ok(p.compress().to_bytes())
    }
}
pub fn scalar_mul(raw: &[u8; 32], input: &[u8; 32]) -> Result<[u8; 32]> {
    output(point(input)? * scalar(raw))
}
pub fn scalar_mul_base(raw: &[u8; 32]) -> Result<[u8; 32]> {
    output(ED25519_BASEPOINT_POINT * scalar(raw))
}
pub fn add(a: &[u8; 32], b: &[u8; 32]) -> Result<[u8; 32]> {
    output(point(a)? + point(b)?)
}
