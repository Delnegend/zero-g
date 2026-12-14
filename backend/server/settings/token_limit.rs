use crate::storage::VirtualKey;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Recurring reset window presets for virtual key token limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TokenLimitWindow {
    /// Resets every hour (3,600 seconds).
    Hourly,
    /// Resets every 24 hours (86,400 seconds).
    Daily,
    /// Resets every 7 days (604,800 seconds).
    Weekly,
    /// Resets every 30 days (2,592,000 seconds).
    Monthly,
}

impl TokenLimitWindow {
    /// Duration of this recurring window in seconds.
    pub(crate) const fn seconds(self) -> i64 {
        match self {
            Self::Hourly => 3_600,
            Self::Daily => 86_400,
            Self::Weekly => 604_800,
            Self::Monthly => 2_592_000,
        }
    }

    /// Maps a stored window duration in seconds back to its preset.
    pub(crate) const fn from_seconds(secs: i64) -> Option<Self> {
        match secs {
            3_600 => Some(Self::Hourly),
            86_400 => Some(Self::Daily),
            604_800 => Some(Self::Weekly),
            2_592_000 => Some(Self::Monthly),
            _ => None,
        }
    }
}

/// Effective token usage state for the active window at a given timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowState {
    /// Tokens consumed in the active window (`0` once a recurring window rolls over).
    pub(crate) tokens_used: i64,
    /// Start timestamp in Unix seconds of the active window, if recurring.
    pub(crate) window_start: Option<i64>,
    /// Next reset timestamp in Unix seconds, if recurring.
    pub(crate) reset_at: Option<i64>,
}

/// Computes effective usage and active window bounds at `now`, rolling over expired windows lazily.
pub(crate) fn window_state(
    tokens_used: i64,
    window_start: Option<i64>,
    window_secs: Option<i64>,
    now: i64,
) -> WindowState {
    let used = tokens_used.max(0);
    let Some(window) = window_secs.filter(|&secs| secs > 0) else {
        return WindowState {
            tokens_used: used,
            window_start: None,
            reset_at: None,
        };
    };
    let start = window_start.unwrap_or(now);
    if now <= start {
        return WindowState {
            tokens_used: used,
            window_start: Some(start),
            reset_at: Some(start.saturating_add(window)),
        };
    }
    let elapsed = now.saturating_sub(start);
    if elapsed >= window {
        let periods = elapsed.checked_div(window).unwrap_or(0);
        let current_start = start.saturating_add(periods.saturating_mul(window));
        WindowState {
            tokens_used: 0,
            window_start: Some(current_start),
            reset_at: Some(current_start.saturating_add(window)),
        }
    } else {
        WindowState {
            tokens_used: used,
            window_start: Some(start),
            reset_at: Some(start.saturating_add(window)),
        }
    }
}

/// Whether the key has reached or exceeded its configured token limit at `now`.
pub(crate) fn is_exceeded(
    token_limit: Option<i64>,
    tokens_used: i64,
    window_start: Option<i64>,
    window_secs: Option<i64>,
    now: i64,
) -> bool {
    let Some(limit) = token_limit else {
        return false;
    };
    window_state(tokens_used, window_start, window_secs, now).tokens_used >= limit
}

/// Adds newly consumed tokens to the key's current window, rolling over if expired.
pub(crate) fn add_usage(
    tokens_used: i64,
    window_start: Option<i64>,
    window_secs: Option<i64>,
    delta: i64,
    now: i64,
) -> (i64, Option<i64>) {
    let state = window_state(tokens_used, window_start, window_secs, now);
    (
        state.tokens_used.saturating_add(delta.max(0)),
        state.window_start,
    )
}

/// Records token usage against a token-limited virtual key inside an open transaction.
pub(crate) async fn record_token_usage(
    tx: &mut toasty::Transaction<'_>,
    key_id: &str,
    tokens: i64,
    now: i64,
) -> toasty::Result<()> {
    if tokens <= 0 {
        return Ok(());
    }
    let Some(mut row) = VirtualKey::filter_by_id(key_id).first().exec(tx).await? else {
        return Ok(());
    };
    if row.token_limit.is_none() {
        return Ok(());
    }
    let (used, window_start) = add_usage(
        row.tokens_used,
        row.tokens_window_start,
        row.token_limit_window_secs,
        tokens,
        now,
    );
    let window_changed = window_start != row.tokens_window_start;
    let mut update = row.update();
    update.set_tokens_used(used);
    if window_changed {
        update.set_tokens_window_start(window_start);
    }
    update.exec(tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifetime_limit_never_rolls_over() {
        let state = window_state(500, Some(100), None, 10_000_000);
        assert_eq!(state.tokens_used, 500);
        assert_eq!(state.window_start, None);
        assert_eq!(state.reset_at, None);
        assert!(is_exceeded(Some(500), 500, None, None, 10_000_000));
        assert!(!is_exceeded(Some(501), 500, None, None, 10_000_000));
        assert!(!is_exceeded(None, 500, None, None, 10_000_000));
    }

    #[test]
    fn recurring_window_rolls_over_cleanly_across_multiple_periods() {
        let hourly = TokenLimitWindow::Hourly.seconds();
        // Inside first window
        let active = window_state(900, Some(1_000), Some(hourly), 4_599);
        assert_eq!(active.tokens_used, 900);
        assert_eq!(active.window_start, Some(1_000));
        assert_eq!(active.reset_at, Some(4_600));
        assert!(is_exceeded(
            Some(900),
            900,
            Some(1_000),
            Some(hourly),
            4_599
        ));

        // Exact boundary rolls over
        let rolled = window_state(900, Some(1_000), Some(hourly), 4_600);
        assert_eq!(rolled.tokens_used, 0);
        assert_eq!(rolled.window_start, Some(4_600));
        assert_eq!(rolled.reset_at, Some(8_200));
        assert!(!is_exceeded(
            Some(900),
            900,
            Some(1_000),
            Some(hourly),
            4_600
        ));

        // Multiple skipped periods stay anchored to original cadence
        let skipped = add_usage(900, Some(1_000), Some(hourly), 120, 1_000 + 3 * hourly + 50);
        assert_eq!(skipped, (120, Some(1_000 + 3 * hourly)));
    }

    #[test]
    fn preset_round_trip() {
        for preset in [
            TokenLimitWindow::Hourly,
            TokenLimitWindow::Daily,
            TokenLimitWindow::Weekly,
            TokenLimitWindow::Monthly,
        ] {
            assert_eq!(
                TokenLimitWindow::from_seconds(preset.seconds()),
                Some(preset)
            );
        }
        assert_eq!(TokenLimitWindow::from_seconds(42), None);
    }
}
