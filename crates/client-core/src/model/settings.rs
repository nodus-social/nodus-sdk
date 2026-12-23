//! Instance announcements.
//!
//! Announcements are what the *instance* wants said, which is why they are dismissible
//! per account. Account preferences live in their own module.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// One message from the instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Announcement {
    pub id: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub starts_at: Option<String>,
    #[serde(default)]
    pub ends_at: Option<String>,
    #[serde(default)]
    pub read: Option<bool>,
}

impl Announcement {
    /// Whether this one is worth showing: published, unread, started, and not finished.
    ///
    /// `starts_at` and `ends_at` are parsed as RFC 3339 instants rather than compared as
    /// text: an API timestamp may carry fractional seconds or a numeric UTC offset, and
    /// `...:00.000Z` sorts before `...:00Z` as text even though both name the same moment.
    pub fn should_show(&self, now: &str) -> bool {
        if !self.published || self.read == Some(true) {
            return false;
        }
        let started = self
            .starts_at
            .as_deref()
            .is_none_or(|starts| compare_instants(starts, now) != Ordering::Greater);
        let not_finished = self
            .ends_at
            .as_deref()
            .is_none_or(|ends| compare_instants(ends, now) == Ordering::Greater);
        started && not_finished
    }
}

/// Compares two timestamps as RFC 3339 instants, falling back to text order when either
/// side is not in that format.
fn compare_instants(left: &str, right: &str) -> Ordering {
    match (parse_rfc3339(left), parse_rfc3339(right)) {
        (Some(left_at), Some(right_at)) => left_at.cmp(&right_at),
        _ => left.cmp(right),
    }
}

/// Parses an RFC 3339 timestamp into nanoseconds since the Unix epoch.
///
/// Only the shape an instance can send is accepted (`YYYY-MM-DDTHH:MM:SS[.fraction]`
/// followed by `Z` or `±HH:MM`); anything else is `None`, so the caller can fall back to
/// text order.
fn parse_rfc3339(text: &str) -> Option<i128> {
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    let hour: u32 = text.get(11..13)?.parse().ok()?;
    let minute: u32 = text.get(14..16)?.parse().ok()?;
    let second: u32 = text.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut index = 19;
    let mut nanos = 0_i64;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        let fraction = text.get(start..index)?;
        if fraction.is_empty() {
            return None;
        }
        let mut scale = 1_i64;
        for (position, byte) in fraction.bytes().enumerate() {
            if position < 9 {
                nanos = nanos * 10 + i64::from(byte - b'0');
                scale *= 10;
            }
        }
        while scale < 1_000_000_000 {
            nanos *= 10;
            scale *= 10;
        }
    }

    let offset_seconds: i64 = match bytes.get(index).copied() {
        Some(b'Z' | b'z') => {
            if index + 1 != bytes.len() {
                return None;
            }
            0
        }
        Some(sign @ (b'+' | b'-')) => {
            let zone = text.get(index + 1..)?;
            if zone.len() != 5 || zone.as_bytes()[2] != b':' {
                return None;
            }
            let offset_hour: i64 = zone.get(0..2)?.parse().ok()?;
            let offset_minute: i64 = zone.get(3..5)?.parse().ok()?;
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            let magnitude = offset_hour * 3600 + offset_minute * 60;
            if sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let seconds =
        days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second)
            - offset_seconds;
    Some(i128::from(seconds) * 1_000_000_000 + i128::from(nanos))
}

const fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01, by Howard Hinnant's civil calendar algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year.rem_euclid(400);
    let month_number = i64::from(month);
    let shifted_month = if month_number > 2 {
        month_number - 3
    } else {
        month_number + 9
    };
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_announcement_is_not_shown_again() {
        let announcement = Announcement {
            id: "1".into(),
            content: "hello".into(),
            published: true,
            all_day: false,
            published_at: None,
            starts_at: None,
            ends_at: None,
            read: Some(true),
        };
        assert!(!announcement.should_show("2026-11-07T00:00:00Z"));
    }

    #[test]
    fn an_expired_announcement_is_not_shown() {
        let announcement = announcement(None, Some("2026-01-01T00:00:00Z"));
        assert!(!announcement.should_show("2026-11-07T00:00:00Z"));
        assert!(announcement.should_show("2025-12-31T00:00:00Z"));
    }

    fn announcement(starts_at: Option<&str>, ends_at: Option<&str>) -> Announcement {
        Announcement {
            id: "a".into(),
            content: "notice".into(),
            published: true,
            all_day: false,
            published_at: None,
            starts_at: starts_at.map(str::to_owned),
            ends_at: ends_at.map(str::to_owned),
            read: None,
        }
    }

    #[test]
    fn an_announcement_before_its_start_is_not_shown() {
        let scheduled = announcement(Some("2026-06-01T00:00:00Z"), None);
        assert!(!scheduled.should_show("2026-05-31T23:59:59Z"));
        assert!(scheduled.should_show("2026-06-01T00:00:00Z"));
        assert!(scheduled.should_show("2026-06-02T00:00:00Z"));
    }

    #[test]
    fn fractional_seconds_compare_as_instants_not_text() {
        let ending = announcement(None, Some("2026-01-01T00:00:00Z"));
        assert!(
            !ending.should_show("2026-01-01T00:00:00.000Z"),
            "the same instant with a fractional part has still reached the end"
        );
        let ending = announcement(None, Some("2026-01-01T00:00:00.500Z"));
        assert!(
            ending.should_show("2026-01-01T00:00:00Z"),
            "half a second after now is future, though '.500Z' sorts before 'Z'"
        );
    }

    #[test]
    fn numeric_utc_offsets_compare_as_instants() {
        let scheduled = announcement(Some("2026-06-01T02:00:00+02:00"), None);
        assert!(
            scheduled.should_show("2026-06-01T00:00:00Z"),
            "midnight UTC is the same instant as 02:00+02:00"
        );
        let ending = announcement(None, Some("2026-06-01T02:00:00+02:00"));
        assert!(!ending.should_show("2026-06-01T00:00:00Z"));
        assert!(ending.should_show("2026-05-31T23:59:59Z"));
    }
}
