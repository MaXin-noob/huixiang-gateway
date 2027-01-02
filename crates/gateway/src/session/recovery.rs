use serde_json::{Value, json};
use tsproto::client::End;
pub fn disconnect_info(end: &End, recovering: bool) -> Value {
    let (reason, refusal, retry) = match end {
        End::NoAnswer => ("NO_ANSWER", None, true),
        End::NoSuchHost => ("NO_SUCH_HOST", None, true),
        End::CantConnect => ("CANT_CONNECT", None, true),
        End::Network => ("NETWORK_ERROR", None, true),
        End::ServerSilent => ("SERVER_SILENT", None, true),
        End::ServerStopped => ("SERVER_STOPPED", None, true),
        End::Lost => ("LOST", None, true),
        End::Handshake => ("HANDSHAKE", None, false),
        End::Capacity => ("BY_SERVER", None, false),
        End::Left => return Value::Null,
        End::Refused { code, .. } => ("REFUSED", Some(code.as_str()), recovering && code == "521"),
        End::ByServer { reason, .. } => {
            let kind = match reason.as_str() {
                "4" => "KICKED_CHANNEL",
                "5" => "KICKED",
                "6" => "BANNED",
                "11" => "SHUT_DOWN",
                _ => "BY_SERVER",
            };
            (kind, None, kind == "SHUT_DOWN")
        }
    };
    json!({"reason":reason,"refusal":refusal,"retryable":retry})
}
pub fn channel_failure(id: &str) -> &'static str {
    match id {
        "777" | "778" => "原频道人数已满",
        "768" => "原频道不存在",
        "781" => "频道密码不正确",
        "2568" => "没有进入原频道的权限",
        _ => "未能返回原频道",
    }
}
pub fn detail(end: &End) -> String {
    match end {
        End::NoAnswer => {
            "Couldn't connect: no answer from the server. Check the address and port.".into()
        }
        End::NoSuchHost => {
            "Couldn't connect: no server found at the address. Check the address.".into()
        }
        End::CantConnect => "Couldn't connect to the server".into(),
        End::Network => "Network error".into(),
        End::Lost => "Connection lost".into(),
        End::ServerSilent => "The server didn't answer".into(),
        End::ServerStopped => "The server stopped answering".into(),
        End::Handshake => "Handshake failed".into(),
        End::Capacity => "Connection resource limit".into(),
        End::Left => String::new(),
        End::Refused { code, detail } => {
            if detail.is_empty() {
                format!("The server refused the connection ({code})")
            } else {
                detail.clone()
            }
        }
        End::ByServer { reason, detail } => {
            let label = match reason.as_str() {
                "4" => "Kicked from the channel",
                "5" => "Kicked from the server",
                "6" => "Banned from the server",
                "11" => "The server shut down",
                _ => "Disconnected by the server",
            };
            if detail.is_empty() {
                label.into()
            } else if matches!(reason.as_str(), "4" | "5" | "6" | "11") {
                format!("{label}: {detail}")
            } else {
                detail.clone()
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_only_transient() {
        for end in [
            End::Lost,
            End::ByServer {
                reason: "11".into(),
                detail: "".into(),
            },
            End::Network,
            End::NoAnswer,
            End::NoSuchHost,
            End::CantConnect,
            End::ServerSilent,
            End::ServerStopped,
        ] {
            assert_eq!(disconnect_info(&end, false)["retryable"], true)
        }
        for end in [
            End::ByServer {
                reason: "6".into(),
                detail: "".into(),
            },
            End::ByServer {
                reason: "5".into(),
                detail: "".into(),
            },
            End::ByServer {
                reason: "1".into(),
                detail: "".into(),
            },
            End::Refused {
                code: "1028".into(),
                detail: "".into(),
            },
            End::Handshake,
            End::Capacity,
        ] {
            assert_eq!(disconnect_info(&end, true)["retryable"], false)
        }
        assert!(disconnect_info(&End::Left, false).is_null());
        for recovering in [false, true] {
            assert_eq!(
                disconnect_info(
                    &End::Refused {
                        code: "521".into(),
                        detail: String::new()
                    },
                    recovering
                )["retryable"],
                recovering
            );
        }
    }
    #[test]
    fn channel_refusal() {
        for (id, want) in [
            ("777", "原频道人数已满"),
            ("778", "原频道人数已满"),
            ("781", "频道密码不正确"),
            ("768", "原频道不存在"),
            ("2568", "没有进入原频道的权限"),
            ("9999", "未能返回原频道"),
        ] {
            assert_eq!(channel_failure(id), want);
        }
    }
}
