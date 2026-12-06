//! Small rate limiters for retries and logging (pure, unit tested).
use std::time::{Duration, Instant};

/// Allows one attempt per `every`.
#[derive(Debug, Clone)]
pub struct RetryGate {
    every: Duration,
    last: Option<Instant>,
}

impl RetryGate {
    pub fn new(every: Duration) -> Self {
        RetryGate { every, last: None }
    }

    /// True (and records the attempt) when no attempt was made in the last `every`.
    pub fn try_now(&mut self, now: Instant) -> bool {
        if self.last.is_some_and(|t| now.saturating_duration_since(t) < self.every) {
            return false;
        }
        self.last = Some(now);
        true
    }

    /// Forget the last attempt: the next `try_now` succeeds.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Decides whether a recurring error is worth a log line: when the message differs from the
/// last logged one, or at most once per `every` for the same message.
#[derive(Debug, Clone)]
pub struct LogGate {
    every: Duration,
    last: Option<(String, Instant)>,
}

impl LogGate {
    pub fn new(every: Duration) -> Self {
        LogGate { every, last: None }
    }

    pub fn should_log(&mut self, msg: &str, now: Instant) -> bool {
        if let Some((m, t)) = &self.last {
            if m == msg && now.saturating_duration_since(*t) < self.every {
                return false;
            }
        }
        self.last = Some((msg.to_string(), now));
        true
    }

    /// The error condition is over. Returns true when an error had been logged (so the caller
    /// can log the recovery once).
    pub fn clear(&mut self) -> bool {
        self.last.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_gate_limits_attempts() {
        // Defect 4: at most one reconnect attempt every 2 s.
        let t = Instant::now();
        let s = Duration::from_millis;
        let mut g = RetryGate::new(Duration::from_secs(2));
        assert!(g.try_now(t));
        for ms in [0, 66, 1000, 1999] {
            assert!(!g.try_now(t + s(ms)), "{ms}");
        }
        assert!(g.try_now(t + s(2000)));
        assert!(!g.try_now(t + s(2100)));
        g.reset();
        assert!(g.try_now(t + s(2100)));
    }

    #[test]
    fn log_gate_logs_on_change_or_once_a_minute() {
        // Defect 3: a persistent error at 15 Hz logs once, then at most once per minute.
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut g = LogGate::new(s(60));
        assert!(g.should_log("ENETUNREACH", t));
        let logged = (1..=59 * 15).filter(|k| g.should_log("ENETUNREACH", t + Duration::from_millis(k * 66))).count();
        assert_eq!(logged, 0);
        assert!(g.should_log("ENETUNREACH", t + s(61)));
        assert!(g.should_log("EACCES", t + s(62)), "different error: log at once");
        assert!(!g.should_log("EACCES", t + s(63)));
        assert!(g.clear(), "was failing -> caller logs recovery");
        assert!(!g.clear());
        assert!(g.should_log("EACCES", t + s(64)), "after recovery: log again");
    }
}
