//! Claude subscription usage, read from the rate-limit headers of ordinary chat replies.
//!
//! Anthropic puts the 5-hour and 7-day usage on every reply, so Zero-G needs no separate call
//! to the usage endpoint, which answers only clients that claim to be Claude Code. The numbers
//! stay in memory: a restart only means the card waits for the next chat reply.
//!
//! The headers carry no plan name, no per-model weekly caps (their scopes are unnamed hashes)
//! and no extra-usage balance, so the card shows the two shared windows only.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderMap;

use crate::provider::quota::{QuotaGroup, QuotaSnapshot, QuotaWindow};

/// A usage window as the headers last reported it.
#[derive(Clone, Copy)]
struct Seen {
    /// Share of the window already used, from 0 to 1.
    used: f64,
    /// Unix seconds at which the window resets.
    reset_at: i64,
}

/// The latest reading of each shared window of one account.
#[derive(Clone, Copy, Default)]
struct Latest {
    /// The 5-hour window.
    five_hour: Option<Seen>,
    /// The 7-day window.
    weekly: Option<Seen>,
    /// Unix seconds at which a reply last reported either window.
    updated_at: i64,
}

/// Latest reading per credential identifier.
static LATEST: LazyLock<Mutex<HashMap<String, Latest>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Lock the map, recovering it if a panicking holder poisoned the lock.
fn latest() -> MutexGuard<'static, HashMap<String, Latest>> {
    LATEST.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read one window (`5h` or `7d`) from the unified rate-limit headers.
fn window(headers: &HeaderMap, name: &str) -> Option<Seen> {
    let read = |suffix: &str| {
        headers
            .get(format!("anthropic-ratelimit-unified-{name}-{suffix}"))
            .and_then(|value| value.to_str().ok())
    };
    let used: f64 = read("utilization")?.trim().parse().ok()?;
    let reset_at: i64 = read("reset")?.trim().parse().ok()?;
    used.is_finite().then(|| Seen {
        used: used.clamp(0.0, 1.0),
        reset_at,
    })
}

/// Remember the usage a reply to this credential reported. Replies without it change nothing.
pub(super) fn record(credential: &str, headers: &HeaderMap) {
    let five_hour = window(headers, "5h");
    let weekly = window(headers, "7d");
    if five_hour.is_none() && weekly.is_none() {
        return;
    }
    let mut map = latest();
    let entry = map.entry(credential.to_owned()).or_default();
    entry.five_hour = five_hour.or(entry.five_hour);
    entry.weekly = weekly.or(entry.weekly);
    entry.updated_at = now();
    drop(map);
}

/// When a reply last reported this credential's usage, if one has since startup.
pub(crate) fn updated_at(credential: &str) -> Option<i64> {
    latest().get(credential).map(|reading| reading.updated_at)
}

/// Current Unix time in seconds.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Show a reading as remaining quota. A window that has reset since it was read has had no
/// traffic through Zero-G since, so it is full again.
fn show(label: &str, seen: Seen, now: i64) -> QuotaWindow {
    if seen.reset_at <= now {
        return QuotaWindow {
            label: label.to_owned(),
            remaining_percent: Some(100.0),
            reset_at: None,
        };
    }
    QuotaWindow {
        label: label.to_owned(),
        remaining_percent: Some(seen.used.mul_add(-100.0, 100.0)),
        reset_at: Some(seen.reset_at),
    }
}

/// Turn a credential's latest reading into the shared quota format.
fn snapshot(latest: Latest, now: i64) -> Result<QuotaSnapshot, String> {
    let windows: Vec<QuotaWindow> = [("5 hours", latest.five_hour), ("Weekly", latest.weekly)]
        .into_iter()
        .filter_map(|(label, seen)| seen.map(|seen| show(label, seen, now)))
        .collect();
    if windows.is_empty() {
        return Err("No usage yet: it appears after this account serves a request".to_owned());
    }
    Ok(QuotaSnapshot::GroupedQuota {
        groups: vec![QuotaGroup {
            label: "Claude subscription".to_owned(),
            windows,
        }],
    })
}

/// The usage last seen on this credential's chat replies.
pub(super) fn fetch(credential: &str) -> Result<QuotaSnapshot, String> {
    let reading = latest().get(credential).copied().unwrap_or_default();
    snapshot(reading, now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    /// Headers as Anthropic sends them on a subscription reply.
    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    /// Windows of a snapshot as `(label, remaining, reset)`.
    fn windows(snapshot: QuotaSnapshot) -> Vec<(String, Option<f64>, Option<i64>)> {
        let QuotaSnapshot::GroupedQuota { groups } = snapshot else {
            panic!("expected grouped quota")
        };
        groups[0]
            .windows
            .iter()
            .map(|w| (w.label.clone(), w.remaining_percent, w.reset_at))
            .collect()
    }

    /// Utilization is a fraction, so `0.01` is 1% used, matching the old usage endpoint.
    #[test]
    fn headers_become_remaining_percent_and_reset() {
        record(
            "reads-headers",
            &headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "0.0"),
                ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
                ("anthropic-ratelimit-unified-7d-utilization", "0.25"),
                ("anthropic-ratelimit-unified-7d-reset", "4102444900"),
            ]),
        );
        let shown = windows(fetch("reads-headers").unwrap());
        assert_eq!(
            shown,
            [
                ("5 hours".to_owned(), Some(100.0), Some(4_102_444_800)),
                ("Weekly".to_owned(), Some(75.0), Some(4_102_444_900)),
            ]
        );
    }

    /// A reply without usage headers keeps the previous reading instead of blanking the card.
    #[test]
    fn replies_without_headers_keep_the_last_reading() {
        record(
            "keeps-last",
            &headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "0.5"),
                ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
            ]),
        );
        record("keeps-last", &HeaderMap::new());
        let shown = windows(fetch("keeps-last").unwrap());
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].1, Some(50.0));
    }

    /// A credential nobody has used yet reports that, instead of inventing a number.
    #[test]
    fn unseen_credential_is_an_error() {
        let error = fetch("never-used").unwrap_err();
        assert!(error.contains("No usage yet"), "{error}");
        assert_eq!(updated_at("never-used"), None);
    }

    /// The card can say when the numbers were last read.
    #[test]
    fn records_when_usage_was_last_read() {
        let before = now();
        record(
            "stamped",
            &headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "0.1"),
                ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
            ]),
        );
        let stamp = updated_at("stamped").unwrap();
        assert!(stamp >= before && stamp <= now());
    }

    /// A window whose reset time has passed is full again, with no reset time to show.
    #[test]
    fn expired_window_shows_full() {
        let latest = Latest {
            five_hour: Some(Seen {
                used: 0.9,
                reset_at: 100,
            }),
            weekly: None,
            updated_at: 0,
        };
        let shown = windows(snapshot(latest, 200).unwrap());
        assert_eq!(shown, [("5 hours".to_owned(), Some(100.0), None)]);
    }

    /// Garbage values are ignored and out-of-range usage is clamped, never shown as-is.
    #[test]
    fn malformed_values_are_ignored_or_clamped() {
        assert!(
            window(
                &headers(&[
                    ("anthropic-ratelimit-unified-5h-utilization", "lots"),
                    ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
                ]),
                "5h"
            )
            .is_none()
        );
        let seen = window(
            &headers(&[
                ("anthropic-ratelimit-unified-5h-utilization", "1.7"),
                ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
            ]),
            "5h",
        )
        .unwrap();
        assert!((seen.used - 1.0).abs() < f64::EPSILON);
    }
}
