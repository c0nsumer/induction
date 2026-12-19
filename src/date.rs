use std::fmt::Formatter;
use std::marker::PhantomData;

use serde::Deserializer;
use serde::de::Error;
use time::Date;

pub const YYYY_MM_DD: &[time::format_description::FormatItem<'static>] =
    time::macros::format_description!("[year]-[month]-[day]");

struct Visitor<T>(PhantomData<T>);

pub mod parse {
    use super::*;

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Date>, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_str(Visitor::<Option<Date>>(PhantomData))
    }
}

impl<'de> serde::de::Visitor<'de> for Visitor<Option<Date>> {
    type Value = Option<Date>;

    fn expecting(&self, formatter: &mut Formatter) -> std::fmt::Result {
        formatter.write_str("a date formatted in YYYY-MM-DD")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: Error,
    {
        try_parse(v).map_err(Error::custom).map(Some)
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

#[cfg(test)]
mod tests {
    use super::*;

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
