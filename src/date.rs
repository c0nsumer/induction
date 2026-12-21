use std::fmt::Formatter;
use std::marker::PhantomData;

use serde::Deserializer;
use serde::de::Error;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, UtcOffset};

pub const YYYY_MM_DD: &[time::format_description::FormatItem<'static>] =
    time::macros::format_description!("[year]-[month]-[day]");

struct Visitor<T>(PhantomData<T>);

pub mod parse {
    use super::*;

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<OffsetDateTime>, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(Visitor::<Option<OffsetDateTime>>(PhantomData))
    }
}

impl<'de> serde::de::Visitor<'de> for Visitor<Option<OffsetDateTime>> {
    type Value = Option<OffsetDateTime>;

    fn expecting(&self, formatter: &mut Formatter) -> std::fmt::Result {
        formatter.write_str("a date formatted in YYYY-MM-DD, or a time with an offset")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: Error,
    {
        try_parse_time(v).map_err(Error::custom).map(Some)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: Error,
    {
        Ok(None)
    }

    fn visit_some<D>(self, d: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        d.deserialize_str(self)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: Error,
    {
        Ok(None)
    }
}

pub fn try_parse(value: &str) -> Result<time::Date, String> {
    // A year can have a sign otherwise (eg: "+2024-06-01").
    if !value.starts_with(|ch: char| ch.is_ascii_digit()) {
        return Err("expected a date as YYYY-MM-DD".to_owned());
    }
    Date::parse(value, YYYY_MM_DD).map_err(|err| format!("expected a date as YYYY-MM-DD ({err})"))
}

/// Where a range of activities starts or ends: a date (`YYYY-MM-DD`), which
/// is the start of that day in UTC, or a time which says where it is, as RFC
/// 3339 writes it (`2024-06-01T00:00:00-04:00`). Returned in UTC.
pub fn try_parse_time(value: &str) -> Result<OffsetDateTime, String> {
    const EXPECTED: &str =
        "expected a date as YYYY-MM-DD, or a time with an offset as 2024-06-01T00:00:00-04:00";

    if !value.contains('T') {
        return try_parse(value).map(|date| date.midnight().assume_utc());
    }
    if !value.starts_with(|ch: char| ch.is_ascii_digit()) {
        return Err(EXPECTED.to_owned());
    }
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|err| format!("{EXPECTED} ({err})"))?
        // Outside the years 0 to 9999 once it's in UTC
        .checked_to_offset(UtcOffset::UTC)
        .filter(|time| (0..=9999).contains(&time.year()))
        .ok_or_else(|| EXPECTED.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_date_or_a_time_with_an_offset() {
        use time::macros::datetime;

        // A date is the start of its day in UTC.
        assert_eq!(
            try_parse_time("2024-06-01").unwrap(),
            datetime!(2024-06-01 00:00:00 UTC)
        );
        // A time says where it is, and comes back in UTC: what's stored is
        // compared as text.
        for (text, time) in [
            ("2024-06-01T00:00:00Z", datetime!(2024-06-01 00:00:00 UTC)),
            (
                "2024-06-01T00:00:00-04:00",
                datetime!(2024-06-01 04:00:00 UTC),
            ),
            (
                "2024-06-01T00:00:00.000Z",
                datetime!(2024-06-01 00:00:00 UTC),
            ),
            (
                "2024-01-01T00:00:00+05:30",
                datetime!(2023-12-31 18:30:00 UTC),
            ),
        ] {
            let parsed = try_parse_time(text).unwrap();
            assert_eq!(parsed, time, "{text}");
            assert!(parsed.offset().is_utc(), "{text}");
        }
        for other in [
            "",
            "2024-06-01T00:00",
            "2024-06-01T00:00:00",
            "2024-06-01 00:00:00Z",
            "+2024-06-01T00:00:00Z",
            " 2024-06-01T00:00:00Z",
            "2024-02-30T00:00:00Z",
            // Year 10000 in UTC, and the year before year 0
            "9999-12-31T23:00:00-05:00",
            "0000-01-01T00:00:00+05:00",
        ] {
            assert!(try_parse_time(other).is_err(), "{other:?}");
        }
    }

    #[test]
    fn test_only_one_form_of_date() {
        assert_eq!(
            try_parse("2024-06-01").unwrap(),
            time::macros::date!(2024 - 06 - 01)
        );
        for other in [
            "",
            "20240601",
            "2024-153",
            "2024-W22-6",
            "2024-6-1",
            "+2024-06-01",
            "-2024-06-01",
            "12024-06-01",
            "2024-06-01T00:00",
            " 2024-06-01",
            "2024-02-30",
        ] {
            assert!(try_parse(other).is_err(), "{other:?}");
        }
    }
}
