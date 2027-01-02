//! HTTP server settings enter the same session owner as WebSocket events.
use super::{Session, pending_operations::BUSY, registry::ConnectionLease};
use std::time::Instant;
use tokio::sync::oneshot;
use tsproto::command::codec::{self, Command};
use zeroize::Zeroizing;
pub const DISCONNECTED: &str = "连接已断开";
pub const NOT_CONNECTED: &str = "还没有连上服务器";
pub const WAIT_TIMEOUT: &str = "等待服务器回应超时，请确认是否有权限修改服务器设置";
pub struct HttpCommand {
    pub lease: ConnectionLease,
    pub password: Zeroizing<String>,
    pub deadline: Instant,
    pub reply: oneshot::Sender<Result<(), String>>,
}
pub(super) struct PendingPassword {
    code: String,
    lease: ConnectionLease,
    required: bool,
    revision: u64,
    deadline: Instant,
    reply: oneshot::Sender<Result<(), String>>,
}
pub fn password_error(id: &str) -> String {
    match id {
        "0" => String::new(),
        "2568" => "没有权限修改服务器设置".into(),
        _ => format!(
            "修改服务器密码失败（服务器错误 {}）",
            if id.bytes().all(|b| b.is_ascii_digit()) && id.len() <= 10 && !id.is_empty() {
                id
            } else {
                "未知"
            }
        ),
    }
}
impl Session {
    pub(super) fn http_command(&mut self, c: HttpCommand) {
        if c.reply.is_closed() {
            return;
        }
        if Instant::now() >= c.deadline {
            let _ = c.reply.send(Err(WAIT_TIMEOUT.into()));
            return;
        }
        if !self.registry.current(c.lease) || c.lease != self.handle.lease() {
            let _ = c.reply.send(Err(DISCONNECTED.into()));
            return;
        }
        if self.phase != "connected" {
            let _ = c.reply.send(Err(NOT_CONNECTED.into()));
            return;
        }
        if self.server_password_pending.is_some() || self.operation_count() >= 256 {
            let _ = c.reply.send(Err(BUSY.into()));
            return;
        }
        let code = self.pending_ops.next_id("server-set");
        let cmd = codec::build(
            "serveredit",
            &[
                ("virtualserver_password", Some(c.password.as_str())),
                ("return_code", Some(&code)),
            ],
        );
        let required = !c.password.is_empty();
        if !self
            .client
            .as_ref()
            .is_some_and(|client| client.send_command(cmd).is_ok())
        {
            let _ = c.reply.send(Err(BUSY.into()));
            return;
        }
        self.server_password_pending = Some(PendingPassword {
            code,
            lease: c.lease,
            required,
            revision: self.model.password_revision,
            deadline: c.deadline,
            reply: c.reply,
        });
    }
    pub(super) fn server_setting_result(&mut self, cmd: &Command) -> bool {
        let Some(rc) = cmd.get("return_code") else {
            return false;
        };
        if !self
            .server_password_pending
            .as_ref()
            .is_some_and(|p| p.code == rc)
        {
            return false;
        }
        let p = self.server_password_pending.take().unwrap();
        let result = if p.lease != self.handle.lease() || !self.registry.current(p.lease) {
            Err(DISCONNECTED.into())
        } else if Instant::now() >= p.deadline {
            Err(WAIT_TIMEOUT.into())
        } else if cmd.get("id") != Some("0") {
            Err(password_error(cmd.get("id").unwrap_or("")))
        } else {
            // A newer server notification is authoritative. An acknowledgement is not a snapshot of a later edit.
            if self.model.password_revision == p.revision {
                self.model.password_required = Some(p.required);
                self.dirty = true;
            }
            Ok(())
        };
        let _ = p.reply.send(result);
        true
    }
    pub(super) fn expire_server_password(&mut self) {
        if self
            .server_password_pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
        {
            let p = self.server_password_pending.take().unwrap();
            self.outcomes.timeouts += 1;
            let _ = p.reply.send(Err(WAIT_TIMEOUT.into()));
        }
    }
    pub(super) fn fail_server_password(&mut self) {
        if let Some(p) = self.server_password_pending.take() {
            let _ = p.reply.send(Err(DISCONNECTED.into()));
        }
        while let Ok(c) = self.http_rx.try_recv() {
            let _ = c.reply.send(Err(DISCONNECTED.into()));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn password_errors_do_not_echo_secrets() {
        assert_eq!(password_error("2568"), "没有权限修改服务器设置");
        assert_eq!(
            password_error("1234"),
            "修改服务器密码失败（服务器错误 1234）"
        );
        assert!(!password_error("secret").contains("secret"));
    }
}
