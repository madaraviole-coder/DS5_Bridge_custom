use serde_json::{json, Value};

const REAPPLY_RETRY_MS: [u64; 3] = [250, 650, 1300];
const MAX_SPEAKER_ATTEMPTS: u32 = 3;

#[derive(Default)]
pub struct BridgeSession {
    key: Option<String>,
    path: Option<String>,
    last_uptime: Option<u64>,
    generation: u32,
    active: Option<u32>,
    applied: bool,
    connected: bool,
    attempt: usize,
    next_attempt_ms: u64,
    speaker_applied: bool,
    speaker_attempts: u32,
}

impl BridgeSession {
    pub fn observe(&mut self, path: Option<String>, uptime: u64, now_ms: u64) -> bool {
        let fresh = self.key.is_none()
            || self.path != path
            || self.last_uptime.is_none_or(|previous| uptime < previous);
        self.last_uptime = Some(uptime);
        if fresh {
            self.key = Some(format!("{}:{now_ms}", path.as_deref().unwrap_or("unknown")));
            self.path = path;
            self.reset_reapply();
            self.speaker_applied = false;
            self.speaker_attempts = 0;
        }
        fresh
    }

    pub fn reset(&mut self, disconnected: bool) {
        self.key = None;
        self.path = None;
        self.last_uptime = None;
        if disconnected {
            self.active = None;
        }
        self.reset_reapply();
    }

    fn reset_reapply(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.applied = false;
        self.connected = false;
        self.attempt = 0;
        self.next_attempt_ms = 0;
    }

    pub fn controller_lost(&mut self) {
        if self.connected {
            self.reset_reapply();
        }
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    pub fn applied(&self) -> bool {
        self.applied
    }

    pub fn applying(&self) -> bool {
        self.active.is_some()
    }

    pub fn reapply_is_current(&self, generation: u32) -> bool {
        self.generation == generation && self.active == Some(generation)
    }

    pub fn start_reapply(&mut self, now_ms: u64) -> Value {
        self.connected = true;
        if self.key.is_none()
            || self.active.is_some()
            || self.applied
            || now_ms < self.next_attempt_ms
        {
            return Value::Null;
        }
        self.active = Some(self.generation);
        json!({"generation": self.generation, "expectRevision": self.attempt == 0})
    }

    pub fn finish_reapply(&mut self, generation: u32, success: bool, now_ms: u64) -> bool {
        if self.active != Some(generation) {
            return false;
        }
        self.active = None;
        if generation != self.generation {
            return false;
        }
        if success {
            self.applied = true;
            self.speaker_applied = true;
        } else {
            let delay = REAPPLY_RETRY_MS[self.attempt.min(REAPPLY_RETRY_MS.len() - 1)];
            self.attempt = self.attempt.saturating_add(1);
            self.next_attempt_ms = now_ms.saturating_add(delay);
        }
        true
    }

    pub fn start_speaker(&mut self) -> Option<u32> {
        if self.speaker_applied || self.speaker_attempts >= MAX_SPEAKER_ATTEMPTS {
            return None;
        }
        self.speaker_attempts += 1;
        Some(self.generation)
    }

    pub fn speaker_sent(&mut self, generation: u32) {
        if self.generation == generation {
            self.speaker_applied = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_reapply_retries_and_invalidates_in_flight_work_after_a_reboot() {
        let mut session = BridgeSession::default();
        assert!(session.observe(Some("bridge".into()), 20, 1000));
        let first = session.start_reapply(1000);
        let generation = first["generation"].as_u64().unwrap() as u32;
        assert_eq!(first["expectRevision"], true);
        assert!(session.start_reapply(1001).is_null());
        assert!(session.finish_reapply(generation, false, 1010));
        assert!(session.start_reapply(1259).is_null());
        assert_eq!(session.start_reapply(1260)["expectRevision"], false);
        assert!(session.observe(Some("bridge".into()), 1, 1265));
        assert!(!session.finish_reapply(generation, true, 1270));
        assert!(!session.applied());
        assert_eq!(session.start_reapply(1270)["expectRevision"], true);
    }

    #[test]
    fn full_reapply_supersedes_speaker_preload_for_the_current_bridge() {
        let mut session = BridgeSession::default();
        session.observe(Some("bridge".into()), 1, 1000);
        assert!(session.start_speaker().is_some());
        let task = session.start_reapply(1000);
        assert!(session.finish_reapply(task["generation"].as_u64().unwrap() as u32, true, 1000));
        assert!(session.start_speaker().is_none());
        assert!(session.start_reapply(2000).is_null());
        assert!(!session.observe(Some("bridge".into()), 2, 2000));
        assert!(session.observe(Some("new-bridge".into()), 3, 2001));
        assert!(session.start_speaker().is_some());
    }
}
