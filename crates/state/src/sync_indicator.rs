//! Hysteresis controller for sync activity indicators (inspired by `matrix-sdk-ui::sync_service::SyncIndicator`).
//!
//! Prevents brief network round-trips or transient reconnect flaps from flickering a
//! loading indicator: the indicator becomes visible only after syncing continues past
//! `show_delay_ms`, and hides only after remaining idle for `hide_delay_ms`.

/// Visible state of a debounced sync indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncIndicatorState {
    /// Indicator should stay hidden.
    #[default]
    Hidden,
    /// Indicator should be shown to the user.
    Visible,
}

/// Delay thresholds controlling indicator show/hide hysteresis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncIndicatorConfig {
    /// How long syncing must stay active before showing the indicator (ms).
    pub show_delay_ms: i64,
    /// How long syncing must stay idle before hiding the indicator (ms).
    pub hide_delay_ms: i64,
}

impl Default for SyncIndicatorConfig {
    fn default() -> Self {
        Self {
            show_delay_ms: 2_000,
            hide_delay_ms: 500,
        }
    }
}

/// Pure, clock-injected hysteresis state machine for sync indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncIndicator {
    config: SyncIndicatorConfig,
    state: SyncIndicatorState,
    syncing: bool,
    pending_since_ms: Option<i64>,
}

impl Default for SyncIndicator {
    fn default() -> Self {
        Self::new(SyncIndicatorConfig::default())
    }
}

impl SyncIndicator {
    /// Creates a hidden indicator with the supplied thresholds.
    #[must_use]
    pub const fn new(config: SyncIndicatorConfig) -> Self {
        Self {
            config,
            state: SyncIndicatorState::Hidden,
            syncing: false,
            pending_since_ms: None,
        }
    }

    /// Current indicator visibility without advancing time.
    #[must_use]
    pub const fn state(&self) -> SyncIndicatorState {
        self.state
    }

    /// Marks the underlying sync loop as active at `now_ms`.
    pub fn on_syncing(&mut self, now_ms: i64) {
        self.syncing = true;
        match self.state {
            SyncIndicatorState::Hidden => {
                self.pending_since_ms.get_or_insert(now_ms);
            }
            SyncIndicatorState::Visible => {
                self.pending_since_ms = None;
            }
        }
    }

    /// Marks the underlying sync loop as idle at `now_ms`.
    pub fn on_idle(&mut self, now_ms: i64) {
        self.syncing = false;
        match self.state {
            SyncIndicatorState::Visible => {
                self.pending_since_ms.get_or_insert(now_ms);
            }
            SyncIndicatorState::Hidden => {
                self.pending_since_ms = None;
            }
        }
    }

    /// Advances the state machine to `now_ms` and returns the updated visibility.
    pub fn poll(&mut self, now_ms: i64) -> SyncIndicatorState {
        let Some(since) = self.pending_since_ms else {
            return self.state;
        };
        let elapsed = now_ms.saturating_sub(since);
        match (self.state, self.syncing) {
            (SyncIndicatorState::Hidden, true) if elapsed >= self.config.show_delay_ms => {
                self.state = SyncIndicatorState::Visible;
                self.pending_since_ms = None;
            }
            (SyncIndicatorState::Visible, false) if elapsed >= self.config.hide_delay_ms => {
                self.state = SyncIndicatorState::Hidden;
                self.pending_since_ms = None;
            }
            _ => {}
        }
        self.state
    }

    /// Remaining milliseconds until the next scheduled transition, if one is pending.
    #[must_use]
    pub fn next_transition_in_ms(&self, now_ms: i64) -> Option<i64> {
        let since = self.pending_since_ms?;
        let delay = match (self.state, self.syncing) {
            (SyncIndicatorState::Hidden, true) => self.config.show_delay_ms,
            (SyncIndicatorState::Visible, false) => self.config.hide_delay_ms,
            _ => return None,
        };
        let elapsed = now_ms.saturating_sub(since);
        Some(delay.saturating_sub(elapsed).max(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_sync_never_shows_and_sustained_sync_hides_with_delay() {
        let mut ind = SyncIndicator::default();
        assert_eq!(ind.poll(0), SyncIndicatorState::Hidden);

        // Short sync finishes before show_delay_ms (2000ms).
        ind.on_syncing(100);
        assert_eq!(ind.poll(1_500), SyncIndicatorState::Hidden);
        assert_eq!(ind.next_transition_in_ms(1_500), Some(600));
        ind.on_idle(1_800);
        assert_eq!(ind.poll(5_000), SyncIndicatorState::Hidden);
        assert_eq!(ind.next_transition_in_ms(5_000), None);

        // Sustained sync shows after 2000ms and stays visible during brief idle.
        ind.on_syncing(10_000);
        assert_eq!(ind.poll(11_999), SyncIndicatorState::Hidden);
        assert_eq!(ind.poll(12_000), SyncIndicatorState::Visible);

        ind.on_idle(13_000);
        assert_eq!(ind.poll(13_499), SyncIndicatorState::Visible);
        assert_eq!(ind.next_transition_in_ms(13_499), Some(1));
        assert_eq!(ind.poll(13_500), SyncIndicatorState::Hidden);
    }
}
