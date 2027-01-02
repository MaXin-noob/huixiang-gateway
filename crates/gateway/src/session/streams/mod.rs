use super::Session;
pub(super) use crate::rtc::stream_bridge::Bridge;
use crate::rtc::stream_bridge::Effect;
use serde_json::Value;
use tsproto::command::codec::Command;
impl Session {
    fn stream_effects(&mut self, steps: Vec<Effect>) {
        for step in steps {
            match step {
                Effect::Tab(v) => self.emit(v),
                Effect::Ts(cmd) => {
                    if !self.send(cmd) {
                        self.outbound.abort();
                        break;
                    }
                }
            }
        }
    }
    pub(super) fn stream_input(&mut self, v: &Value) {
        if self.phase == "connected" {
            let effects = self.streams.input(self.model.own_id.into(), v);
            self.stream_effects(effects);
        }
    }
    pub(super) fn stream_command(&mut self, c: &Command) {
        let effects = self.streams.command(self.model.own_id.into(), c);
        self.stream_effects(effects);
    }
}
