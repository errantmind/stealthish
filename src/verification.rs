//! One bounded encounter per tab. Navigation and request replay are never verification actions.
use crate::data::*;
use arrayvec::ArrayString;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub struct Verification {
    pub id: ArrayString<32>,
    pub started: Instant,
    pub actions: u32,
    pub fault: Option<Fault>,
    pub initial_rule: ArrayString<96>,
    pub failed: bool,
}
impl Verification {
    pub fn new(fault: Fault, rule: &str) -> Result<Self> {
        assert!(matches!(
            fault.0,
            "VERIFICATION_PENDING" | "CHALLENGE_REQUIRED"
        ));
        Ok(Self {
            id: identifier()?,
            started: Instant::now(),
            actions: 0,
            fault: Some(fault),
            initial_rule: ArrayString::from(rule).map_err(|_| Fault("INVALID_OBSERVATION"))?,
            failed: false,
        })
    }
    pub fn exhausted(&self, actions: u32, timeout: f64) -> bool {
        assert!(actions > 0);
        assert!(timeout.is_finite() && timeout > 0.0);
        self.actions >= actions || self.started.elapsed() >= Duration::from_secs_f64(timeout)
    }
    pub fn details(&self, actions: u32, timeout: f64) -> Value {
        let exhausted = self.exhausted(actions, timeout);
        let cleared = self.fault.is_none();
        let waiting = self.fault.is_some_and(|f| f.0 == "VERIFICATION_PENDING");
        let state = if cleared {
            "cleared"
        } else if self.failed {
            "failed"
        } else if exhausted {
            "exhausted"
        } else if waiting {
            "waiting"
        } else {
            "interactive"
        };
        json!({"verificationId":self.id.as_str(), "state":state,
            "allowInput":!cleared && !self.failed && !exhausted && !waiting,
            "allowWait":!cleared && !self.failed && !exhausted && waiting,
            "remainingActions":actions.saturating_sub(self.actions),
            "remainingSeconds":(timeout-self.started.elapsed().as_secs_f64()).max(0.0).ceil() as u64,
            "elapsedMs":self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            "initialRule":self.initial_rule.as_str()})
    }
}

#[derive(Clone, Copy)]
pub struct PendingSearch {
    pub engine: usize,
    pub limit: usize,
    pub save_on_truncation: bool,
}

pub fn is_pause(fault: Fault) -> bool {
    matches!(
        fault.0,
        "CHALLENGE_REQUIRED"
            | "VERIFICATION_PENDING"
            | "VERIFICATION_EXHAUSTED"
            | "VERIFICATION_FAILED"
            | "AUTH_REQUIRED"
            | "CONSENT_REQUIRED"
            | "ACCESS_DENIED"
            | "RATE_LIMITED"
    )
}
