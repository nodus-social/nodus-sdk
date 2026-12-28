//! High-level sync lifecycle orchestrator (inspired by `matrix-sdk-ui::sync_service`).
//!
//! Coordinates [`Driver`] scheduling, [`SyncIndicator`] hysteresis, online/offline
//! transitions, auth-expiry halts, and send-queue flush triggers without owning a
//! transport or a timer.

use std::time::Duration;

use nodus_state::{SyncIndicator, SyncIndicatorConfig, SyncIndicatorState};
use web_time::Instant;

use crate::driver::Driver;
use crate::scheduler::{OnlineState, Plan, StreamPhase};

/// Coarse lifecycle state exposed to UI shells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncServiceState {
    /// Ready and waiting for the next scheduled refresh or stream frame.
    #[default]
    Idle,
    /// Actively executing a refresh or reconnect cycle.
    Running,
    /// Device/browser reports offline; automatic background work is paused.
    Offline,
    /// Last cycle failed and exponential backoff is active.
    Error,
    /// Token was rejected (`401`); background work stays halted until re-authenticated.
    AuthExpired,
}

/// Decision returned by [`SyncService::tick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncTick {
    /// Current lifecycle state.
    pub state: SyncServiceState,
    /// Debounced indicator visibility.
    pub indicator: SyncIndicatorState,
    /// Underlying scheduler plan for this instant.
    pub plan: Plan,
    /// Whether the caller should flush the persistent send queue now.
    pub flush_send_queue: bool,
    /// Suggested sleep duration before calling [`SyncService::tick`] again.
    pub next_wake: Option<Duration>,
}

/// Framework-agnostic coordinator for background sync, offline recovery, and indicator hysteresis.
#[derive(Debug, Clone)]
pub struct SyncService {
    driver: Driver,
    indicator: SyncIndicator,
    state: SyncServiceState,
    needs_flush: bool,
}

impl Default for SyncService {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncService {
    /// Creates a new idle sync service.
    #[must_use]
    pub fn new() -> Self {
        Self {
            driver: Driver::new(),
            indicator: SyncIndicator::new(SyncIndicatorConfig::default()),
            state: SyncServiceState::Idle,
            needs_flush: false,
        }
    }

    /// Overrides the sync indicator hysteresis thresholds.
    #[must_use]
    pub fn with_indicator_config(mut self, config: SyncIndicatorConfig) -> Self {
        self.indicator = SyncIndicator::new(config);
        self
    }

    /// Current coarse lifecycle state.
    #[must_use]
    pub const fn state(&self) -> SyncServiceState {
        self.state
    }

    /// Current debounced indicator visibility.
    #[must_use]
    pub const fn indicator_state(&self) -> SyncIndicatorState {
        self.indicator.state()
    }

    /// Borrows the underlying [`Driver`].
    #[must_use]
    pub const fn driver(&self) -> &Driver {
        &self.driver
    }

    /// Records connectivity changes; transitioning back online schedules a send-queue flush.
    pub fn set_online(&mut self, online: OnlineState, now_ms: i64) {
        let was_offline = self.driver.online() == OnlineState::Offline;
        self.driver.set_online(online);
        match online {
            OnlineState::Offline => {
                if self.state != SyncServiceState::AuthExpired {
                    self.state = SyncServiceState::Offline;
                }
                self.indicator.on_idle(now_ms);
            }
            OnlineState::Online => {
                if self.state == SyncServiceState::Offline {
                    self.state = SyncServiceState::Idle;
                }
                if was_offline {
                    self.needs_flush = true;
                }
            }
        }
    }

    /// Marks the start of a sync attempt.
    pub fn begin_cycle(&mut self, now: Instant, now_ms: i64) {
        if self.state == SyncServiceState::AuthExpired
            || self.driver.online() == OnlineState::Offline
        {
            return;
        }
        self.driver.record_attempt(now);
        self.state = SyncServiceState::Running;
        self.indicator.on_syncing(now_ms);
    }

    /// Records a successful sync cycle.
    pub fn record_success(&mut self, now: Instant, now_ms: i64, timeline_ok: bool, feed_ok: bool) {
        self.driver.record_cycle(now, timeline_ok, feed_ok, false);
        self.indicator.on_idle(now_ms);
        if self.state != SyncServiceState::AuthExpired {
            self.state = if self.driver.online() == OnlineState::Offline {
                SyncServiceState::Offline
            } else {
                SyncServiceState::Idle
            };
        }
    }

    /// Records a failed sync cycle and moves into [`SyncServiceState::Error`].
    pub fn record_failure(&mut self, now_ms: i64) {
        self.driver.record_failure();
        self.indicator.on_idle(now_ms);
        if self.state != SyncServiceState::AuthExpired
            && self.driver.online() == OnlineState::Online
        {
            self.state = SyncServiceState::Error;
        }
    }

    /// Halts automatic background syncing after an authentication rejection (`401`).
    pub fn record_auth_expired(&mut self, now_ms: i64) {
        self.state = SyncServiceState::AuthExpired;
        self.indicator.on_idle(now_ms);
        self.needs_flush = false;
    }

    /// Resumes syncing after a fresh sign-in / token refresh.
    pub fn reset_after_auth(&mut self, now_ms: i64) {
        self.state = if self.driver.online() == OnlineState::Offline {
            SyncServiceState::Offline
        } else {
            SyncServiceState::Idle
        };
        self.indicator.on_idle(now_ms);
        self.needs_flush = true;
    }

    /// Records the live stream socket phase; connecting triggers a pending send-queue flush.
    pub fn record_stream(&mut self, phase: StreamPhase) {
        let was_idle = self.driver.budget().stream == StreamPhase::Idle;
        self.driver.record_stream(phase);
        if was_idle
            && phase == StreamPhase::Connected
            && self.state != SyncServiceState::AuthExpired
            && self.driver.online() == OnlineState::Online
        {
            self.needs_flush = true;
        }
    }

    /// Computes what the host loop should do at `(now, now_ms)`.
    pub fn tick(&mut self, now: Instant, now_ms: i64) -> SyncTick {
        let indicator = self.indicator.poll(now_ms);
        if self.state == SyncServiceState::AuthExpired
            || self.driver.online() == OnlineState::Offline
        {
            self.needs_flush = false;
            return SyncTick {
                state: self.state,
                indicator,
                plan: Plan {
                    load_timeline: false,
                    refresh_feed: false,
                    retry_in: None,
                    reconnect_in: None,
                },
                flush_send_queue: false,
                next_wake: None,
            };
        }

        let plan = self.driver.plan(now);
        let flush_send_queue = self.needs_flush;
        self.needs_flush = false;
        let next_wake = self.driver.next_wake(now);
        SyncTick {
            state: self.state,
            indicator,
            plan,
            flush_send_queue,
            next_wake,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_recovery_and_auth_expiry_control_flush_and_planning() {
        let now = Instant::now();
        let mut svc = SyncService::new();

        svc.set_online(OnlineState::Offline, 0);
        let off = svc.tick(now, 0);
        assert_eq!(off.state, SyncServiceState::Offline);
        assert!(!off.plan.load_timeline);
        assert!(!off.flush_send_queue);
        assert_eq!(off.next_wake, None);

        svc.set_online(OnlineState::Online, 1_000);
        let back = svc.tick(now, 1_000);
        assert_eq!(back.state, SyncServiceState::Idle);
        assert!(back.plan.load_timeline);
        assert!(back.flush_send_queue);

        svc.begin_cycle(now, 1_000);
        assert_eq!(svc.state(), SyncServiceState::Running);
        assert_eq!(svc.tick(now, 3_000).indicator, SyncIndicatorState::Visible);

        svc.record_auth_expired(3_100);
        let halted = svc.tick(now, 4_000);
        assert_eq!(halted.state, SyncServiceState::AuthExpired);
        assert!(!halted.plan.load_timeline);
        assert!(!halted.flush_send_queue);
        assert_eq!(halted.next_wake, None);

        svc.reset_after_auth(5_000);
        assert!(svc.tick(now, 5_000).flush_send_queue);
    }
}
