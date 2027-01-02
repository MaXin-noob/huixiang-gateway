use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    InvalidLength,
    InvalidPacket,
    InvalidAddress,
    InvalidKey,
    InvalidLicense,
    Authentication,
    InvalidCompression,
    Capacity,
    Timeout,
    Cancelled,
    Network,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLength => "invalid protocol length",
            Self::InvalidPacket => "invalid protocol packet",
            Self::InvalidAddress => "invalid address",
            Self::InvalidKey => "invalid identity or key",
            Self::InvalidLicense => "invalid license",
            Self::Authentication => "authentication failed",
            Self::InvalidCompression => "invalid compression",
            Self::Capacity => "capacity exceeded",
            Self::Timeout => "protocol timeout",
            Self::Cancelled => "cancelled",
            Self::Network => "network failure",
        })
    }
}
impl std::error::Error for ProtocolError {}
pub type Result<T> = std::result::Result<T, ProtocolError>;
