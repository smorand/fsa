//! The lock arithmetic (SPEC-0120 FR-NEW-006): five failures lock a key for 15 minutes,
//! each further lock doubles up to 24 hours, a success clears everything.

pub const THRESHOLD: i64 = 5;
pub const BASE_SECONDS: i64 = 900;
pub const MAX_SECONDS: i64 = 86_400;

/// How long the lock lasts when `level` locks came before it: 15 minutes, doubling, at most 24 hours.
pub fn lock_seconds(level: i64) -> i64 {
    BASE_SECONDS.saturating_mul(1i64 << level.clamp(0, 20)).min(MAX_SECONDS)
}

/// What is stored for one key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub failures: i64,
    /// How many locks this key has had since its last success.
    pub level: i64,
    /// Unix seconds; the lock refuses while now is strictly before it.
    pub locked_until: i64,
}

impl Record {
    /// Whole seconds left of a lock standing at `now`.
    pub fn remaining(&self, now: i64) -> Option<i64> {
        (now < self.locked_until).then(|| self.locked_until - now)
    }

    /// The record after one failed attempt at `now`. A locked attempt changes nothing.
    pub fn failed(self, now: i64) -> Record {
        if self.remaining(now).is_some() {
            return self;
        }
        let failures = self.failures + 1;
        if failures < THRESHOLD {
            return Record { failures, ..self };
        }
        Record { failures: 0, level: self.level + 1, locked_until: now + lock_seconds(self.level) }
    }

    /// The record after a success: failures and doubling are cleared.
    pub fn succeeded(self) -> Record {
        Record::default()
    }
}
