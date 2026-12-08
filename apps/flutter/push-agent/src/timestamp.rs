//! Windows toast timestamps, also tested on the other build hosts.

use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

pub(crate) fn display_timestamp(input: &str) -> Option<String> {
    let input = input.trim();
    // time's parser permits any single-byte date/time separator. The old
    // RFC 3339 reader only permits T, t or a space.
    if !matches!(input.as_bytes().get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    // Preserve a real :60 instead of time's preceding-nanosecond stand-in.
    let leap = input.as_bytes().get(17..19) == Some(b"60");
    let mut parseable = input.to_owned();
    if leap {
        parseable.replace_range(17..19, "59");
    }
    if let Some(index) = parseable.rfind('−').filter(|index| *index >= 19) {
        parseable.replace_range(index..index + '−'.len_utf8(), "-");
    }
    let at = OffsetDateTime::parse(&parseable, &Rfc3339)
        .ok()?
        .to_offset(UtcOffset::UTC);
    let year = if (0..=9999).contains(&at.year()) {
        format!("{:04}", at.year())
    } else {
        format!("{:+05}", at.year())
    };
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second() + u8::from(leap)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_time_is_utc_at_second_precision() {
        for (input, expected) in [
            (
                "2026-12-09T12:34:56.999999999+08:00",
                "2026-12-09T04:34:56Z",
            ),
            (" 2026-12-09t01:02:03.1z ", "2026-12-09T01:02:03Z"),
            ("2026-12-09 01:02:03-02:30", "2026-12-09T03:32:03Z"),
            ("2026-12-09T01:02:03−02:30", "2026-12-09T03:32:03Z"),
            ("2016-12-31T23:59:60.5Z", "2016-12-31T23:59:60Z"),
            ("9999-12-31T23:59:59-01:00", "+10000-01-01T00:59:59Z"),
            ("0000-01-01T00:00:00+01:00", "-0001-12-31T23:00:00Z"),
        ] {
            assert_eq!(
                display_timestamp(input).as_deref(),
                Some(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn invalid_or_non_rfc3339_time_is_omitted() {
        for input in [
            "",
            "2026-02-30T00:00:00Z",
            "2026-12-09x01:02:03Z",
            "2026-12-09T01:02:03UTC",
            "2026-12-09T01:02:03+0800",
            "2026-12-09T25:00:00Z",
            "2026-12-09T01:02:03Z trailing",
        ] {
            assert_eq!(display_timestamp(input), None, "{input}");
        }
    }
}
