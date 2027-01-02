//! One logical operation, per-command return codes, one terminal result; no timeout retry.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::{Duration, Instant},
};
pub const TIMEOUT: &str = "操作结果尚未确认，请检查服务器状态后再试";
pub const BUSY: &str = "操作请求过多，请稍后重试";
const DEADLINE: Duration = Duration::from_secs(15);
#[derive(Debug)]
pub struct Ticket {
    pub id: String,
    pub codes: Vec<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Finished {
    pub id: String,
    pub label: String,
    pub ok: bool,
    pub error: Option<String>,
}
#[derive(Debug)]
pub enum Reply {
    Done(Finished),
    Icon {
        id: String,
        code: String,
        cid: u32,
        icon_id: i64,
    },
}
struct Operation {
    label: String,
    generation: u64,
    awaiting: BTreeSet<String>,
    deadline: Instant,
    icon_id: Option<i64>,
}
pub struct PendingOperations {
    seq: u64,
    operations: BTreeMap<String, Operation>,
    by_code: HashMap<String, String>,
    capacity: usize,
}
impl Default for PendingOperations {
    fn default() -> Self {
        Self::new(256)
    }
}
impl PendingOperations {
    pub fn new(capacity: usize) -> Self {
        Self {
            seq: 0,
            operations: Default::default(),
            by_code: Default::default(),
            capacity,
        }
    }
    pub fn count(&self) -> usize {
        self.operations.len()
    }
    pub fn next_id(&mut self, prefix: &str) -> String {
        self.seq = self
            .seq
            .checked_add(1)
            .expect("operation sequence overflow");
        format!("{prefix}-{}", self.seq)
    }
    pub fn begin(
        &mut self,
        now: Instant,
        generation: u64,
        label: &str,
        commands: usize,
        icon_id: Option<i64>,
        prefix: &str,
    ) -> Option<Ticket> {
        if commands == 0 || commands > 8 || self.operations.len() >= self.capacity {
            return None;
        }
        let id = self.next_id(prefix);
        let codes = (1..=commands)
            .map(|i| format!("{id}-{i}"))
            .collect::<Vec<_>>();
        self.operations.insert(
            id.clone(),
            Operation {
                label: label.into(),
                generation,
                awaiting: codes.iter().cloned().collect(),
                deadline: now + DEADLINE,
                icon_id,
            },
        );
        for code in &codes {
            self.by_code.insert(code.clone(), id.clone());
        }
        Some(Ticket { id, codes })
    }
    pub fn accept(
        &mut self,
        now: Instant,
        generation: u64,
        code: &str,
        error: Option<String>,
        cid: Option<u32>,
    ) -> Option<Reply> {
        let id = self.by_code.get(code)?.clone();
        let op = self.operations.get_mut(&id)?;
        if op.generation != generation {
            return None;
        }
        if now >= op.deadline {
            return self.finish(&id, Some(TIMEOUT.into())).map(Reply::Done);
        }
        if !op.awaiting.remove(code) {
            return None;
        }
        self.by_code.remove(code);
        if let Some(err) = error {
            return self.finish(&id, Some(err)).map(Reply::Done);
        }
        if !op.awaiting.is_empty() {
            return None;
        }
        if let Some(icon_id) = op.icon_id.take() {
            let Some(cid) = cid.filter(|v| *v > 0) else {
                return self
                    .finish(&id, Some("频道已创建，但图标设置结果尚未确认".into()))
                    .map(Reply::Done);
            };
            let code = format!("{id}-icon");
            op.awaiting.insert(code.clone());
            op.deadline = now + DEADLINE;
            self.by_code.insert(code.clone(), id.clone());
            return Some(Reply::Icon {
                id,
                code,
                cid,
                icon_id,
            });
        }
        self.finish(&id, None).map(Reply::Done)
    }
    pub fn expire(&mut self, now: Instant, generation: u64) -> Vec<Finished> {
        let ids: Vec<_> = self
            .operations
            .iter()
            .filter(|(_, o)| o.generation == generation && now >= o.deadline)
            .map(|(id, _)| id.clone())
            .collect();
        ids.iter()
            .filter_map(|id| self.finish(id, Some(TIMEOUT.into())))
            .collect()
    }
    pub fn clear(&mut self) {
        self.operations.clear();
        self.by_code.clear();
    }
    pub fn finish(&mut self, id: &str, error: Option<String>) -> Option<Finished> {
        let op = self.operations.remove(id)?;
        for code in op.awaiting {
            self.by_code.remove(&code);
        }
        Some(Finished {
            id: id.into(),
            label: op.label,
            ok: error.is_none(),
            error,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn done(r: Option<Reply>) -> Finished {
        if let Some(Reply::Done(f)) = r {
            f
        } else {
            panic!("expected terminal")
        }
    }
    #[test]
    fn multi_command_duplicate_and_failure_have_one_terminal_result() {
        let mut p = PendingOperations::default();
        let now = Instant::now();
        let t = p.begin(now, 1, "edit", 3, None, "chop").unwrap();
        assert_eq!(
            t.codes
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            3
        );
        assert!(p.accept(now, 1, &t.codes[0], None, None).is_none());
        assert!(p.accept(now, 1, &t.codes[0], None, None).is_none());
        assert!(p.accept(now, 1, &t.codes[1], None, None).is_none());
        let completed = done(p.accept(now, 1, &t.codes[2], None, None));
        assert!(completed.ok);
        assert_eq!(completed.id, t.id);
        assert!(p.accept(now, 1, &t.codes[2], None, None).is_none());
        assert_eq!(p.count(), 0);
        let f = p.begin(now, 1, "delete", 2, None, "chop").unwrap();
        assert!(!done(p.accept(now, 1, &f.codes[0], Some("denied".into()), None)).ok);
        assert!(p.accept(now, 1, &f.codes[1], None, None).is_none());
        assert_eq!(p.count(), 0);
    }
    #[test]
    fn deadline_and_icon_second_stage_use_monotonic_time() {
        let mut p = PendingOperations::default();
        let now = Instant::now();
        let o = p.begin(now, 7, "create", 1, Some(1234), "chop").unwrap();
        let Some(Reply::Icon {
            cid, code, icon_id, ..
        }) = p.accept(
            now + Duration::from_secs(14),
            7,
            &o.codes[0],
            None,
            Some(42),
        )
        else {
            panic!("icon")
        };
        assert_eq!((cid, icon_id), (42, 1234));
        assert!(
            p.accept(
                now + Duration::from_secs(14),
                7,
                &o.codes[0],
                None,
                Some(42)
            )
            .is_none()
        );
        assert!(p.expire(now + Duration::from_secs(16), 7).is_empty());
        assert_eq!(
            p.expire(now + Duration::from_secs(29), 7)[0]
                .error
                .as_deref(),
            Some(TIMEOUT)
        );
        assert!(
            p.accept(now + Duration::from_secs(29), 7, &code, None, None)
                .is_none()
        );
        let t = p.begin(now, 7, "create", 1, Some(1234), "chop").unwrap();
        let Some(Reply::Icon { code, .. }) = p.accept(now, 7, &t.codes[0], None, Some(12)) else {
            panic!()
        };
        assert!(done(p.accept(now, 7, &code, None, None)).ok);
        assert_eq!(p.count(), 0);
    }
    #[test]
    fn expired_reply_and_concurrent_completion_have_single_result() {
        let mut p = PendingOperations::new(1);
        let now = Instant::now();
        let t = p.begin(now, 9, "poke", 1, None, "poke").unwrap();
        assert!(p.begin(now, 9, "over", 1, None, "chop").is_none());
        assert!(p.accept(now, 10, &t.codes[0], None, None).is_none());
        let deadline = now + DEADLINE;
        assert_eq!(
            done(p.accept(deadline, 9, &t.codes[0], None, None))
                .error
                .as_deref(),
            Some(TIMEOUT)
        );
        assert!(p.expire(deadline, 9).is_empty());
        assert_eq!(p.count(), 0);
        let t = p.begin(now, 10, "ban", 1, None, "chop").unwrap();
        p.clear();
        assert!(p.accept(now, 10, &t.codes[0], None, None).is_none());
        assert_eq!(p.count(), 0);
    }
    #[test]
    fn simultaneous_operations_reply_in_reverse_without_mismatch() {
        let mut p = PendingOperations::default();
        let now = Instant::now();
        let a = p.begin(now, 1, "a", 2, None, "chop").unwrap();
        let b = p.begin(now, 1, "b", 1, None, "poke").unwrap();
        assert_eq!(done(p.accept(now, 1, &b.codes[0], None, None)).id, b.id);
        assert!(p.accept(now, 1, &a.codes[1], None, None).is_none());
        assert_eq!(done(p.accept(now, 1, &a.codes[0], None, None)).id, a.id);
    }
}
