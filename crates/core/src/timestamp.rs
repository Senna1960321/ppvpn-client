//! Core API timestamp compatibility on `time`.
//!
//! Keep the established RFC 3339 strings rather than `time`'s default serde
//! tuple or variable-width fractional output. A leap second needs one bit:
//! `time` otherwise folds `:60` into the preceding nanosecond.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::{Date, Month, OffsetDateTime, Time, UtcOffset};

/// An instant used by Core API v1. JSON remains a UTC RFC 3339 string, with
/// `Z` and zero, three, six or nine fractional digits. Each enclosing field
/// keeps its existing null/omission policy. This replaces the former public
/// `chrono::DateTime<Utc>` type.
///
/// Construct from [`SystemTime`], parse an RFC 3339 string, or use [`Self::now`].
/// Comparisons and [`Self::timestamp_millis`] use the instant, not its offset.
#[derive(Debug, Clone, Copy)]
pub struct Timestamp {
    value: OffsetDateTime,
    leap: bool,
}

impl Timestamp {
    pub const UNIX_EPOCH: Self = Self {
        value: OffsetDateTime::UNIX_EPOCH,
        leap: false,
    };
    // Keep the previous scheduling saturation bound, not time's larger bound.
    pub const MAX_UTC: Self = Self {
        value: time::macros::datetime!(+262142-12-31 23:59:59.999999999 UTC),
        leap: false,
    };

    pub fn now() -> Self {
        Self::from(SystemTime::now())
    }

    pub fn timestamp_millis(self) -> i64 {
        self.value.unix_timestamp() * 1000
            + i64::from(self.value.nanosecond() / 1_000_000)
            + if self.leap { 1000 } else { 0 }
    }

    pub(crate) fn checked_add(self, duration: Duration) -> Option<Self> {
        let delta = time::Duration::try_from(duration).ok()?;
        let value = self.value.checked_add(delta)?;
        let leap =
            self.leap && duration.as_nanos() + u128::from(self.value.nanosecond()) < 1_000_000_000;
        let result = Self { value, leap };
        (result <= Self::MAX_UTC).then_some(result)
    }

    pub(crate) fn duration_since(self, earlier: Self) -> Option<Duration> {
        // Saturated schedules can exceed the Windows SystemTime range.
        // Fold leap seconds exactly as the SystemTime conversion does.
        let leap = i64::from(self.leap) - i64::from(earlier.leap);
        Duration::try_from((self.value - earlier.value) + time::Duration::seconds(leap)).ok()
    }

    fn key(self) -> (i64, bool, u32) {
        (
            self.value.unix_timestamp(),
            self.leap,
            self.value.nanosecond(),
        )
    }

    fn utc(self) -> Self {
        Self {
            value: self.value.to_offset(UtcOffset::UTC),
            ..self
        }
    }
}

impl From<SystemTime> for Timestamp {
    fn from(value: SystemTime) -> Self {
        let value = OffsetDateTime::from(value);
        assert!(
            (-262143..=262142).contains(&value.year()),
            "timestamp out of range"
        );
        Self { value, leap: false }
    }
}
impl From<Timestamp> for SystemTime {
    fn from(value: Timestamp) -> Self {
        SystemTime::from(value.value) + Duration::from_secs(u64::from(value.leap))
    }
}

impl PartialEq for Timestamp {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for Timestamp {}
impl PartialOrd for Timestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Timestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl std::ops::Add<Duration> for Timestamp {
    type Output = Self;
    fn add(self, rhs: Duration) -> Self {
        self.checked_add(rhs).expect("timestamp overflow")
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let utc = self.utc();
        let t = utc.value;
        let year = t.year();
        if (0..=9999).contains(&year) {
            write!(f, "{year:04}")?;
        } else {
            write!(f, "{year:+05}")?;
        }
        write!(
            f,
            "-{:02}-{:02}T{:02}:{:02}:{:02}",
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second() + u8::from(utc.leap)
        )?;
        let nanos = t.nanosecond();
        if nanos != 0 {
            if nanos.is_multiple_of(1_000_000) {
                write!(f, ".{:03}", nanos / 1_000_000)?;
            } else if nanos.is_multiple_of(1_000) {
                write!(f, ".{:06}", nanos / 1_000)?;
            } else {
                write!(f, ".{nanos:09}")?;
            }
        }
        f.write_str("Z")
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Invalid calendar, clock or offset in a Core API timestamp.
#[derive(Debug, Clone, Copy)]
pub struct ParseTimestampError;
impl fmt::Display for ParseTimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid RFC 3339 timestamp")
    }
}
impl std::error::Error for ParseTimestampError {}

impl FromStr for Timestamp {
    type Err = ParseTimestampError;
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        parse_offset(input).map(Self::utc)
    }
}

pub(crate) fn profile_time<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Timestamp>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|text| parse_offset(&text).map_err(serde::de::Error::custom))
        .transpose()
}

// The established profile/serde reader also accepts unpadded components,
// whitespace, lowercase t/z, UTC and offsets without a colon. Keep that
// small lexical adapter; time still validates the calendar and clock.
fn parse_offset(input: &str) -> Result<Timestamp, ParseTimestampError> {
    let bad = ParseTimestampError;
    let mut s = input;
    fn number(s: &mut &str, max: usize) -> Result<i32, ParseTimestampError> {
        *s = s.trim_start();
        let len = s.bytes().take(max).take_while(u8::is_ascii_digit).count();
        if len == 0 {
            return Err(ParseTimestampError);
        }
        let value = s[..len].parse().map_err(|_| ParseTimestampError)?;
        *s = &s[len..];
        Ok(value)
    }
    fn delimiter(s: &mut &str, c: char) -> Result<(), ParseTimestampError> {
        *s = s.trim_start();
        *s = s.strip_prefix(c).ok_or(ParseTimestampError)?;
        Ok(())
    }
    s = s.trim_start();
    let signed = s.starts_with(['+', '-']);
    let sign = if let Some(rest) = s.strip_prefix('-') {
        s = rest;
        -1
    } else {
        s = s.strip_prefix('+').unwrap_or(s);
        1
    };
    if signed && !s.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return Err(bad);
    }
    let year = number(&mut s, if signed { usize::MAX } else { 4 })?
        .checked_mul(sign)
        .ok_or(bad)?;
    if !(-262143..=262142).contains(&year) {
        return Err(bad);
    }
    delimiter(&mut s, '-')?;
    let month = number(&mut s, 2)?;
    delimiter(&mut s, '-')?;
    let day = number(&mut s, 2)?;
    let separator = s.as_bytes().first().copied().ok_or(bad)?;
    if !matches!(separator, b'T' | b't' | b' ') {
        return Err(bad);
    }
    s = &s[1..];
    let hour = number(&mut s, 2)?;
    delimiter(&mut s, ':')?;
    let minute = number(&mut s, 2)?;
    delimiter(&mut s, ':')?;
    let second = number(&mut s, 2)?;
    if second > 60 {
        return Err(bad);
    }
    let mut nanos = 0;
    if let Some(rest) = s.strip_prefix('.') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Err(bad);
        }
        let keep = digits.min(9);
        nanos = rest[..keep].parse::<u32>().map_err(|_| bad)? * 10_u32.pow((9 - keep) as u32);
        s = &rest[digits..];
    }
    s = s.trim_start();
    let offset = if s
        .get(..3)
        .is_some_and(|zone| zone.eq_ignore_ascii_case("UTC"))
    {
        s = &s[3..];
        UtcOffset::UTC
    } else if s.starts_with(['Z', 'z']) {
        s = &s[1..];
        UtcOffset::UTC
    } else {
        let sign = if let Some(rest) = s.strip_prefix('+') {
            s = rest;
            1
        } else if let Some(rest) = s.strip_prefix('-').or_else(|| s.strip_prefix('−')) {
            s = rest;
            -1
        } else {
            return Err(bad);
        };
        fn pair(s: &mut &str) -> Result<i32, ParseTimestampError> {
            if !s
                .as_bytes()
                .get(..2)
                .is_some_and(|v| v.iter().all(u8::is_ascii_digit))
            {
                return Err(ParseTimestampError);
            }
            let n = s[..2].parse().map_err(|_| ParseTimestampError)?;
            *s = &s[2..];
            Ok(n)
        }
        let hours = pair(&mut s)?;
        s = s.trim_start_matches(|c: char| c == ':' || c.is_whitespace());
        let minutes = pair(&mut s)?;
        if hours > 23 || minutes > 59 {
            return Err(bad);
        }
        UtcOffset::from_whole_seconds(sign * (hours * 3600 + minutes * 60)).map_err(|_| bad)?
    };
    if !s.trim().is_empty() {
        return Err(bad);
    }
    let date = Date::from_calendar_date(
        year,
        Month::try_from(month as u8).map_err(|_| bad)?,
        day as u8,
    )
    .map_err(|_| bad)?;
    let time = Time::from_hms_nano(hour as u8, minute as u8, second.min(59) as u8, nanos)
        .map_err(|_| bad)?;
    let value = date.with_time(time).assume_offset(offset);
    if !(-262143..=262142).contains(&value.to_offset(UtcOffset::UTC).year()) {
        return Err(bad);
    }
    Ok(Timestamp {
        value,
        leap: second == 60,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_utc_and_fractional_precision_are_unchanged() {
        for (input, expected) in [
            ("2026-12-09T12:34:56+08:00", "2026-12-09T04:34:56Z"),
            ("2026-12-09T12:34:56.1Z", "2026-12-09T12:34:56.100Z"),
            ("2026-12-09T12:34:56.0012Z", "2026-12-09T12:34:56.001200Z"),
            (
                "2026-12-09T12:34:56.000000001Z",
                "2026-12-09T12:34:56.000000001Z",
            ),
            (
                "2026-12-09T12:34:56.123456789999Z",
                "2026-12-09T12:34:56.123456789Z",
            ),
        ] {
            let at: Timestamp = input.parse().unwrap();
            assert_eq!(serde_json::to_value(at).unwrap(), json!(expected));
            assert_eq!(
                serde_json::from_value::<Timestamp>(json!(expected)).unwrap(),
                at
            );
        }
    }

    #[test]
    fn relaxed_profile_time_retains_offsets_and_optional_fields() {
        let expected: Timestamp = "2026-01-02T03:04:05Z".parse().unwrap();
        for input in [
            "2026-1-2 3:4:5 UTC",
            "2026-01-02t03:04:05z",
            "2026-01-02T11:04:05+0800",
            "2026- 1 -2T3: 4 :5Z ",
        ] {
            let profile: crate::profile::Profile =
                serde_json::from_value(json!({"generated_at": input})).unwrap();
            assert_eq!(profile.generated_at, Some(expected), "{input}");
            assert_eq!(profile.expires_at, None);
        }
        let profile: crate::profile::Profile = serde_json::from_value(
            json!({"generated_at": "2026-01-02T11:04:05+08:00", "expires_at": null}),
        )
        .unwrap();
        assert_eq!(
            profile.generated_at.unwrap().value.offset().whole_seconds(),
            8 * 3600
        );
        assert_eq!(profile.expires_at, None);
        assert!(
            serde_json::from_value::<crate::profile::Profile>(json!({"expires_at": 0})).is_err()
        );
    }

    #[test]
    fn null_and_utc_time_are_preserved_in_public_values() {
        let traffic = crate::Traffic {
            upload_bytes: 1,
            download_bytes: 2,
            measured_at: "2026-01-02T03:04:05.500Z".parse().unwrap(),
        };
        assert_eq!(
            serde_json::to_value(traffic).unwrap(),
            json!({"upload_bytes": 1, "download_bytes": 2, "measured_at": "2026-01-02T03:04:05.500Z"})
        );
        assert_eq!(
            serde_json::to_value(Option::<Timestamp>::None).unwrap(),
            json!(null)
        );
        assert!(serde_json::from_value::<Timestamp>(json!(null)).is_err());
        let status: crate::IngressStatus = serde_json::from_value(json!({
            "endpoint_key": "entry", "role": "primary", "switched_at": null
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!({"endpoint_key": "entry", "role": "primary"})
        );
        let status: crate::IngressStatus = serde_json::from_value(json!({
            "endpoint_key": "entry", "role": "primary"
        }))
        .unwrap();
        assert_eq!(status.switched_at, None);
        let event = crate::Event::CoreStarted {
            at: "2026-01-02T03:04:05.001200Z".parse().unwrap(),
        };
        assert_eq!(
            serde_json::to_value(event).unwrap()["at"],
            json!("2026-01-02T03:04:05.001200Z")
        );
    }

    #[test]
    fn leap_second_ordering_and_serialization_do_not_fold_into_a_neighbor() {
        let before: Timestamp = "2016-12-31T23:59:59.999999999Z".parse().unwrap();
        let leap: Timestamp = "2017-01-01T07:59:60+08:00".parse().unwrap();
        let fraction: Timestamp = "2016-12-31T23:59:60.1Z".parse().unwrap();
        let after: Timestamp = "2017-01-01T00:00:00Z".parse().unwrap();
        assert!(before < leap && leap < fraction && fraction < after);
        assert_eq!(leap.to_string(), "2016-12-31T23:59:60Z");
        assert_eq!(fraction.to_string(), "2016-12-31T23:59:60.100Z");
        assert_eq!(SystemTime::from(leap), SystemTime::from(after));
    }

    #[test]
    fn system_time_and_negative_epoch_milliseconds_round_trip() {
        // Windows SystemTime has 100 ns resolution. Keep sub-tick rounding
        // coverage in Timestamp itself, without truncating through SystemTime.
        let sub_tick: Timestamp = "1969-12-31T23:59:59.999999999Z".parse().unwrap();
        assert_eq!(sub_tick.timestamp_millis(), -1);
        for (delta, millis) in [
            (Duration::from_nanos(100), -1),
            (Duration::from_millis(500), -500),
            (Duration::from_millis(1001), -1001),
        ] {
            let system = SystemTime::UNIX_EPOCH - delta;
            let at = Timestamp::from(system);
            assert_eq!(at.timestamp_millis(), millis);
            assert_eq!(SystemTime::from(at), system);
            assert_eq!(at.to_string().parse::<Timestamp>().unwrap(), at);
        }
    }

    #[test]
    fn schedule_intervals_do_not_require_platform_clock_conversion() {
        let max = Timestamp::MAX_UTC;
        let epoch = Timestamp::UNIX_EPOCH;
        assert_eq!(
            max.duration_since(epoch),
            Some(Duration::new(
                max.value.unix_timestamp() as u64,
                999_999_999
            ))
        );
        assert_eq!(epoch.duration_since(max), None);
        assert_eq!(max.duration_since(max), Some(Duration::ZERO));

        let before: Timestamp = "2016-12-31T23:59:59.999999999Z".parse().unwrap();
        let leap: Timestamp = "2016-12-31T23:59:60Z".parse().unwrap();
        let after: Timestamp = "2017-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(leap.duration_since(before), Some(Duration::from_nanos(1)));
        assert_eq!(before.duration_since(leap), None);
        assert_eq!(after.duration_since(leap), Some(Duration::ZERO));
    }

    #[test]
    fn schedule_overflow_keeps_the_previous_maximum() {
        for input in ["-0001-01-01T00:00:00Z", "+10000-01-01T00:00:00Z"] {
            assert_eq!(input.parse::<Timestamp>().unwrap().to_string(), input);
        }
        assert_eq!(
            "+00000000002026-01-01T00:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .to_string(),
            "2026-01-01T00:00:00Z"
        );
        assert!("+ 2026-01-01T00:00:00Z".parse::<Timestamp>().is_err());
        assert_eq!(
            Timestamp::MAX_UTC.to_string(),
            "+262142-12-31T23:59:59.999999999Z"
        );
        assert_eq!(
            Timestamp::MAX_UTC.to_string().parse::<Timestamp>().unwrap(),
            Timestamp::MAX_UTC
        );
        assert_eq!(
            Timestamp::MAX_UTC.checked_add(Duration::from_nanos(1)),
            None
        );
        assert_eq!(Timestamp::UNIX_EPOCH.checked_add(Duration::MAX), None);
        assert_eq!(
            Timestamp::UNIX_EPOCH
                .checked_add(Duration::from_millis(500))
                .unwrap()
                .timestamp_millis(),
            500
        );
    }

    #[test]
    fn profile_expiry_keeps_offset_and_exact_boundary_semantics() {
        let mut value: serde_json::Value = serde_json::from_str(include_str!(
            "../../../testdata/golden/contract/profiles/base.json"
        ))
        .unwrap();
        value["generated_at"] = json!("2026-12-09T08:00:00+08:00");
        value["expires_at"] = json!("2026-12-09T08:00:01.000000001+08:00");
        let profile: crate::profile::Profile = serde_json::from_value(value.clone()).unwrap();
        crate::profile::validate(&profile, "2026-12-09T00:00:01Z".parse().unwrap()).unwrap();
        let error =
            crate::profile::validate(&profile, "2026-12-09T00:00:01.000000001Z".parse().unwrap())
                .unwrap_err();
        assert_eq!(error.code, crate::codes::PROFILE_EXPIRED);
        value["expires_at"] = value["generated_at"].clone();
        let profile = serde_json::from_value(value).unwrap();
        assert_eq!(
            crate::profile::validate(&profile, "2026-12-08T00:00:00Z".parse().unwrap())
                .unwrap_err()
                .code,
            crate::codes::TIME_RANGE_INVALID
        );
    }

    #[test]
    fn malformed_dates_and_separators_are_rejected() {
        for input in [
            "2026-02-30T00:00:00Z",
            "2026-01-01X00:00:00Z",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:00:61Z",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:00+080",
            "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00:00Z garbage",
        ] {
            assert!(input.parse::<Timestamp>().is_err(), "{input}");
        }
    }

    #[test]
    fn the_supported_calendar_range_applies_to_local_and_utc_dates() {
        for input in [
            "+262142-12-31T23:59:59-00:01",
            "-262143-01-01T00:00:00+00:01",
            "+262143-01-01T00:00:00+01:00",
        ] {
            assert!(input.parse::<Timestamp>().is_err(), "{input}");
        }
        let leap = "+262142-12-31T23:59:60Z";
        assert_eq!(leap.parse::<Timestamp>().unwrap().to_string(), leap);
        // Windows cannot represent this calendar boundary in SystemTime.
        // Check our conversion guard only when the platform can supply it.
        let beyond_epoch =
            Duration::from_secs(Timestamp::MAX_UTC.value.unix_timestamp() as u64 + 1);
        if let Some(beyond) = SystemTime::UNIX_EPOCH.checked_add(beyond_epoch) {
            assert!(std::panic::catch_unwind(|| Timestamp::from(beyond)).is_err());
        }
    }
}
