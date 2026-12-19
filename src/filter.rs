//! Property filter expression language.
//!
//! ```text
//! <expr>   := <expr> || <expr>
//!           | <expr> && <expr>
//!           | !(<expr>)
//!           | (<expr>)
//!           | <key> <op> <value>
//!           | <key> <op> <number> <unit>
//!           | <key> in [<value>, ...]
//!           | <key> like <string>
//!           | has? <key>
//!
//! <op>     := = | != | < | <= | > | >=
//! <key>    := <word> | <string>
//! <value>  := <word> | <string> | <number> | true | false
//! <string> := "..." | '...'
//! <word>   := [a-zA-Z0-9_]+
//! <unit>   := km | mi | m | ft | kmh | mph | h | min | s
//! ```
//!
//! A unit goes only with a property whose unit is known (see [`UNITS`]), and
//! the number is changed to the unit the property is stored in:
//! `total_distance > 50mi`. Without one, the number is in that unit already.
//!
//! A string holds the quote it's written in by doubling it, as in SQL:
//! `"a 5"" tire"`. Typographic quotes around a string (eg: pasted from a
//! document) are read as plain ones. See [`straighten_quotes`].

use std::str::{Chars, FromStr};

use anyhow::{Result, anyhow};
use rusqlite::ToSql;
use rusqlite::types::ToSqlOutput;
use serde::{Deserialize, Deserializer};

const MAX_EXPR_TERMS: usize = 32;

/// How many of the stored unit one of each unit is.
type Units = &'static [(&'static str, f64)];

const KILOMETERS: Units = &[
    ("km", 1.0),
    ("mi", 1.609344),
    ("m", 0.001),
    ("ft", 0.0003048),
];
const METERS: Units = &[("m", 1.0), ("ft", 0.3048), ("km", 1000.0), ("mi", 1609.344)];
const KILOMETERS_PER_HOUR: Units = &[("kmh", 1.0), ("mph", 1.609344)];
const SECONDS: Units = &[("s", 1.0), ("min", 60.0), ("h", 3600.0)];

/// The properties which can be compared with a number in a unit, and the
/// units each takes, starting with the one it's stored in. They are the ones
/// `track_stats` computes: what another property is in isn't known.
/// `main.js` has the same list.
const UNITS: &[(&str, Units)] = &[
    ("total_distance", KILOMETERS),
    ("elevation_gain", METERS),
    ("elevation_loss", METERS),
    ("min_elevation", METERS),
    ("max_elevation", METERS),
    ("average_speed", KILOMETERS_PER_HOUR),
    ("max_speed", KILOMETERS_PER_HOUR),
    ("elapsed_time", SECONDS),
    ("moving_time", SECONDS),
];

/// A number in the first unit of `key`, as it's written in a filter
fn unit_example(key: &str) -> String {
    let unit = UNITS
        .iter()
        .find(|(name, _)| *name == key)
        .map_or("", |(_, units)| units[0].0);
    format!("5{unit}")
}

/// How many of the unit `key` is stored in one `unit` is
fn unit_scale(key: &str, unit: &str) -> Result<f64> {
    let Some((_, units)) = UNITS.iter().find(|(name, _)| *name == key) else {
        anyhow::bail!("{key:?} takes a number without a unit, got {unit:?}");
    };
    match units.iter().find(|(name, _)| *name == unit) {
        Some((_, scale)) => Ok(*scale),
        None => {
            let names: Vec<_> = units.iter().map(|(name, _)| *name).collect();
            anyhow::bail!(
                "{unit:?} isn't a unit of {key}, which takes {}",
                names.join(", ")
            )
        }
    }
}

#[derive(Debug, Clone)]
pub struct PropertyFilter {
    expr: FilterExpr,
}

impl PropertyFilter {
    pub fn to_sql(&self) -> (String, Vec<&dyn ToSql>) {
        let mut str = String::with_capacity(128);
        let mut params = Vec::new();

        self.expr.to_sql(&mut str, &mut params);
        (str, params)
    }
}

#[derive(Debug, Clone)]
enum Value {
    String(String),
    Number(f64),
    Bool(bool),
}

#[derive(Debug, Copy, Clone)]
enum ComparisonOp {
    Lt,
    Lte,
    Gt,
    Gte,
    Eq,
    Neq,
}

#[derive(Debug, Clone)]
enum FilterExpr {
    Comparison(String, ComparisonOp, Value),
    OneOf(String, Vec<Value>),
    HasKey(String),
    Like(String, String),
    And(Box<FilterExpr>, Box<FilterExpr>),
    Or(Box<FilterExpr>, Box<FilterExpr>),
    Not(Box<FilterExpr>),
}

impl FilterExpr {
    fn parse(input: &str) -> Result<Self> {
        let input = straighten_quotes(input);
        let mut parser = FilterParser::new(&input);

        let expr = parser
            .read_or_expr()
            .map_err(|err| anyhow!("parse error at position {}: {:?}", parser.pos, err))?;

        if parser.peek().is_some() {
            anyhow::bail!("unexpected: {:?}", parser.rest());
        }

        Ok(expr)
    }

    fn to_sql<'a>(&'a self, str: &mut String, params: &mut Vec<&'a dyn ToSql>) {
        str.push('(');
        match self {
            FilterExpr::And(lhs, rhs) => {
                lhs.to_sql(str, params);
                str.push_str(" AND ");
                rhs.to_sql(str, params);
            }
            FilterExpr::Or(lhs, rhs) => {
                lhs.to_sql(str, params);
                str.push_str(" OR ");
                rhs.to_sql(str, params);
            }
            FilterExpr::Not(expr) => {
                // Comparing a property which an activity doesn't have gives
                // NULL, and so does `NOT NULL`. What doesn't match a filter
                // has to match its opposite, as with `!=`.
                str.push_str("NOT coalesce(");
                expr.to_sql(str, params);
                str.push_str(", 0)");
            }
            FilterExpr::Comparison(key, op, value) => {
                let op_str = match op {
                    ComparisonOp::Lt => "<",
                    ComparisonOp::Lte => "<=",
                    ComparisonOp::Gt => ">",
                    ComparisonOp::Gte => ">=",
                    ComparisonOp::Eq => "=",
                    ComparisonOp::Neq => "IS NOT",
                };

                push_property(str, key);
                str.push(' ');
                str.push_str(op_str);
                str.push_str(" ?");

                params.push(key);
                params.push(value);
            }
            FilterExpr::OneOf(key, values) => {
                push_property(str, key);
                str.push_str(" IN (");
                params.push(key);

                for (i, value) in values.iter().enumerate() {
                    if i > 0 {
                        str.push_str(", ");
                    }
                    str.push('?');
                    params.push(value);
                }
                str.push(')');
            }
            FilterExpr::HasKey(key) => {
                push_property(str, key);
                str.push_str(" IS NOT NULL");
                params.push(key);
            }
            FilterExpr::Like(key, pattern) => {
                push_property(str, key);
                str.push_str(" LIKE ?");
                params.push(key);
                params.push(pattern);
            }
        }
        str.push(')');
    }
}

/// The filter with the typographic quotes around its strings (`“a b”`,
/// `‘a b’`) made plain. Word processors and phones put them in, and nothing
/// else in a filter can be one.
///
/// Inside a string they're left as they are, since they're part of what is
/// looked for (eg: `title = "Steve’s ride"`). `main.js` has the same function.
pub fn straighten_quotes(filter: &str) -> String {
    const DOUBLE: [char; 5] = ['"', '\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}'];
    const SINGLE: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];

    let mut out = String::with_capacity(filter.len());
    let mut chars = filter.chars().peekable();
    while let Some(open) = chars.next() {
        let (plain, kind) = if DOUBLE.contains(&open) {
            ('"', &DOUBLE)
        } else if SINGLE.contains(&open) {
            ('\'', &SINGLE)
        } else {
            out.push(open);
            continue;
        };

        out.push(plain);
        while let Some(ch) = chars.next() {
            if open == plain {
                // Plain already: as it is, up to the quote which ends it. One
                // which is doubled starts the next string, which comes to the
                // same.
                out.push(ch);
                if ch == plain {
                    break;
                }
            } else if kind.contains(&ch)
                // Not the apostrophe of `‘Steve’s ride’`
                && !(plain == '\'' && chars.peek().is_some_and(|next| next.is_alphanumeric()))
            {
                out.push(plain);
                break;
            } else {
                out.push(ch);
                if ch == plain {
                    out.push(plain);
                }
            }
        }
    }
    out
}

/// Write the SQL for the value of the property `key`, which is to be the
/// next parameter.
///
/// `->>` takes most keys as they are. One which starts with `$` or `[` is a
/// path to it (and an error if it's a bad one), and it doesn't find one
/// with a quote or a backslash. Those are looked up by name, which works for
/// any key but is slower.
fn push_property(str: &mut String, key: &str) {
    if key.starts_with(['$', '[']) || key.contains(['"', '\\']) {
        str.push_str("(SELECT value FROM json_each(properties) WHERE key = ?)");
    } else {
        str.push_str("properties ->> ?");
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::String(s) => write!(f, "{s:?}"),
            Value::Number(n) => write!(f, "{n}"),
            Value::Bool(b) => write!(f, "{b}"),
        }
    }
}

impl ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self {
            Value::String(s) => ToSqlOutput::from(s.as_str()),
            Value::Number(n) => (*n).into(),
            Value::Bool(b) => (*b).into(),
        })
    }
}

#[derive(Debug)]
struct FilterParser<'a> {
    chars: Chars<'a>,
    pos: usize,
    terms: usize,
}

impl<'a> FilterParser<'a> {
    fn new(input: &'a str) -> Self {
        FilterParser {
            chars: input.chars(),
            pos: 0,
            terms: 0,
        }
    }

    fn rest(&self) -> &'a str {
        self.chars.as_str()
    }

    fn read_or_expr(&mut self) -> Result<FilterExpr> {
        let mut lhs = self.read_and_expr()?;
        while self.consume("||") {
            let rhs = self.read_and_expr()?;
            lhs = FilterExpr::Or(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn read_and_expr(&mut self) -> Result<FilterExpr> {
        let mut lhs = self.read_unary()?;
        while self.consume("&&") {
            let rhs = self.read_unary()?;
            lhs = FilterExpr::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn read_unary(&mut self) -> Result<FilterExpr> {
        self.terms += 1;
        if self.terms > MAX_EXPR_TERMS {
            anyhow::bail!(
                "hit expression recursion limit (at {:?})",
                self.peek().unwrap_or_default()
            )
        }

        self.skip_whitespace();

        if self.consume("!") {
            self.expect("(")?;
            let expr = self.read_or_expr()?;
            self.expect(")")?;
            Ok(FilterExpr::Not(Box::new(expr)))
        } else if self.consume("has?") {
            let key = self.read_key()?;
            Ok(FilterExpr::HasKey(key))
        } else {
            self.read_expr()
        }
    }

    fn read_expr(&mut self) -> Result<FilterExpr> {
        self.skip_whitespace();

        if self.consume("(") {
            let expr = self.read_or_expr()?;
            self.expect(")")?;
            return Ok(expr);
        }

        let key = self.read_key()?;

        let expr = if self.consume("in") {
            let list = self.read_list()?;
            FilterExpr::OneOf(key, list)
        } else if self.consume("like") {
            let pattern = self.read_string()?;
            FilterExpr::Like(key, pattern)
        } else {
            let op = self.read_binary_op()?;
            let rhs = match self.read_value()? {
                Value::Number(number) => Value::Number(number * self.read_unit(&key)?),
                // SQLite has every number below any text, so this would
                // quietly match nothing, or everything
                value if UNITS.iter().any(|(name, _)| *name == key) => {
                    let unit = unit_example(&key);
                    anyhow::bail!(
                        "{key} is compared with a number, with no quotes (eg: {unit}), got {value}"
                    )
                }
                value => value,
            };
            FilterExpr::Comparison(key, op, rhs)
        };

        Ok(expr)
    }

    fn read_key(&mut self) -> Result<String> {
        self.skip_whitespace();
        match self.read_value()? {
            // SQLite has no path for a property with an empty name, so
            // `properties ->> ''` fails the whole query.
            Value::String(s) if s.is_empty() => anyhow::bail!("empty key"),
            // SQLite reads the path up to the first NUL. A key which starts
            // with one is the empty key again, and one with a NUL further in
            // would quietly be looked up as only what comes before it.
            Value::String(s) if s.contains('\0') => anyhow::bail!("NUL character in key"),
            Value::String(s) => Ok(s),
            x => anyhow::bail!("expected key, got {:?}", x),
        }
    }

    fn read_list(&mut self) -> Result<Vec<Value>> {
        self.skip_whitespace();
        self.expect("[")?;

        let mut items = vec![];
        while let Some(ch) = self.peek()
            && ch != ']'
        {
            items.push(self.read_value()?);
            if !self.consume(",") {
                break;
            }
        }
        self.expect("]")?;

        if items.is_empty() {
            anyhow::bail!("empty list in `in` expression");
        }

        Ok(items)
    }

    fn read_value(&mut self) -> Result<Value> {
        self.skip_whitespace();

        Ok(match self.peek() {
            Some(ch) if ch == '"' || ch == '\'' => Value::String(self.read_string()?),
            Some(ch) if ch.is_numeric() || ch == '-' => Value::Number(self.read_number()?),
            Some(_) => {
                let word = self.read_word()?;
                match word.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    _ => Value::String(word),
                }
            }
            None => anyhow::bail!("expected value, hit eof"),
        })
    }

    /// What to multiply the number just read by: 1 if no unit follows it
    fn read_unit(&mut self, key: &str) -> Result<f64> {
        self.skip_whitespace();
        match self.peek() {
            Some(ch) if ch.is_alphanumeric() || ch == '_' => unit_scale(key, &self.read_word()?),
            _ => Ok(1.0),
        }
    }

    fn read_binary_op(&mut self) -> Result<ComparisonOp> {
        self.skip_whitespace();

        match (self.next(), self.peek()) {
            (Some('<'), Some('=')) => {
                self.drop(1);
                Ok(ComparisonOp::Lte)
            }
            (Some('>'), Some('=')) => {
                self.drop(1);
                Ok(ComparisonOp::Gte)
            }
            (Some('!'), Some('=')) => {
                self.drop(1);
                Ok(ComparisonOp::Neq)
            }
            (Some('='), _) => Ok(ComparisonOp::Eq),
            (Some('<'), _) => Ok(ComparisonOp::Lt),
            (Some('>'), _) => Ok(ComparisonOp::Gt),
            (_, _) => anyhow::bail!("unknown operator"),
        }
    }

    fn read_word(&mut self) -> Result<String> {
        self.skip_whitespace();

        let word: String = self
            .chars
            .clone()
            .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
            .collect();

        if word.is_empty() {
            anyhow::bail!("empty identifier");
        }

        self.drop(word.chars().count());
        Ok(word)
    }

    fn read_string(&mut self) -> Result<String> {
        self.skip_whitespace();
        let Some(delim) = self.next() else {
            return Err(anyhow!("expected string"));
        };

        let mut str = String::new();
        loop {
            match self.next() {
                None => anyhow::bail!("unterminated string"),
                Some(ch) if ch != delim => str.push(ch),
                // Twice is one which is part of the string
                Some(_) if self.peek() == Some(delim) => {
                    self.next();
                    str.push(delim);
                }
                Some(_) => return Ok(str),
            }
        }
    }

    fn read_number(&mut self) -> Result<f64> {
        self.skip_whitespace();

        let slice = self.chars.as_str();

        // `is_numeric` matches more than ASCII digits (eg: '½' or '٣'), so
        // count chars and bytes separately. Slicing by char count would land
        // inside a multi-byte char and panic.
        let (num_chars, num_bytes) = slice
            .chars()
            .take_while(|ch| ch.is_numeric() || *ch == '.' || *ch == '-')
            .fold((0, 0), |(chars, bytes), ch| {
                (chars + 1, bytes + ch.len_utf8())
            });

        self.drop(num_chars);

        slice[..num_bytes]
            .parse()
            .map_err(|_| anyhow!("invalid number: {:?}", &slice[..num_bytes]))
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.peek()
            && ch.is_whitespace()
        {
            self.next();
        }
    }

    fn expect(&mut self, s: &str) -> Result<()> {
        if !self.consume(s) {
            anyhow::bail!("expected {:?}, got {:?}", s, self.rest());
        }

        Ok(())
    }

    fn consume(&mut self, s: &str) -> bool {
        self.skip_whitespace();
        if self.rest().starts_with(s) {
            self.drop(s.len());
            return true;
        }

        false
    }

    fn peek(&self) -> Option<char> {
        self.chars.clone().next()
    }

    fn next(&mut self) -> Option<char> {
        self.chars.next().inspect(|_| self.pos += 1)
    }

    fn drop(&mut self, sz: usize) {
        self.pos += sz;
        let _ = self.chars.nth(sz - 1);
    }
}

impl FromStr for PropertyFilter {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let expr = FilterExpr::parse(s)?;
        Ok(PropertyFilter { expr })
    }
}

impl<'de> Deserialize<'de> for PropertyFilter {
    fn deserialize<D>(deserializer: D) -> Result<PropertyFilter, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(|err| serde::de::Error::custom(format!("invalid filter: {:?}", err)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nested(open: &str, mid: &str, n: usize) -> String {
        format!("{}{mid}{}", open.repeat(n), ")".repeat(n))
    }

    #[test]
    fn test_invalid_filters() {
        let filters = [
            "",
            "key =",
            "key = '",
            "1.23 < 4",
            "key < 4.1.2",
            "key < 1-2",
            "key < 123abc",
            "!key = value",
            "key",
            "k in [",
            "k in []",
            "k in [1 2]",
            "x=y&&",
            // An empty key can't be looked up
            "\"\" = 1",
            "'' in [1]",
            "has? ''",
            "'' like 'a%'",
            // Nor can one with a NUL in it: SQLite stops reading there
            "'\0' = 1",
            "'\0a' < b",
            "'a\0b' = 1",
            "has? 'a\0'",
            // Non-ASCII numerics are not numbers
            "x > ½",
            "x > 1½",
            "x = ٣",
            "x in [1, ½]",
            &["a=1"; MAX_EXPR_TERMS + 1].join(" && "),
            &["a=1"; MAX_EXPR_TERMS + 1].join(" || "),
            &nested("(", "a=1", MAX_EXPR_TERMS),
            &nested("(", "", MAX_EXPR_TERMS),
            &nested("!(", "a=1", MAX_EXPR_TERMS),
        ];

        for f in filters.iter() {
            FilterExpr::parse(f).expect_err(f);
        }
    }

    #[test]
    fn test_units() {
        for (filter, stored) in [
            ("total_distance > 50", 50.0),
            ("total_distance > 50km", 50.0),
            ("total_distance > 50mi", 80.4672),
            ("total_distance > 50 mi", 80.4672),
            ("\"total_distance\" >= 26.2mi", 42.1648128),
            ("total_distance < 800m", 0.8),
            ("total_distance < 5280ft", 1.609344),
            ("elevation_gain > 3000ft", 914.4),
            ("elevation_loss != 100m", 100.0),
            ("min_elevation < -10ft", -3.048),
            ("max_elevation > 1mi", 1609.344),
            ("average_speed > 18mph", 28.968192),
            ("max_speed > 60kmh", 60.0),
            ("elapsed_time > 2h", 7200.0),
            ("moving_time <= 90min", 5400.0),
            ("moving_time = 30s", 30.0),
            ("(total_distance > 50mi)", 80.4672),
        ] {
            match FilterExpr::parse(filter).expect(filter) {
                FilterExpr::Comparison(_, _, Value::Number(number)) => {
                    assert!((number - stored).abs() < 1e-9, "{filter}: {number}");
                }
                other => panic!("{filter}: {other:?}"),
            }
        }

        FilterExpr::parse("total_distance>50mi&&elevation_gain<1000ft||moving_time>1h").unwrap();

        for (filter, says) in [
            // The wrong kind of unit, or not one
            ("total_distance > 2h", "takes km, mi, m, ft"),
            ("elapsed_time > 90m", "takes s, min, h"),
            ("average_speed > 20km", "takes kmh, mph"),
            ("total_distance > 50miles", "isn't a unit"),
            ("total_distance > 50MI", "isn't a unit"),
            ("total_distance > 5e1", "isn't a unit"),
            // What others are in isn't known
            ("avg_power > 200w", "without a unit"),
            ("total_ascent > 100ft", "without a unit"),
            ("total_distance > 50mi mi", "unexpected"),
            // Text, which no number is above and every number is below
            (
                "total_distance > \"5mi\"",
                "no quotes (eg: 5km), got \"5mi\"",
            ),
            ("total_distance = mi", "is compared with a number"),
            ("moving_time != true", "is compared with a number"),
        ] {
            let err = format!("{:?}", FilterExpr::parse(filter).expect_err(filter));
            assert!(err.contains(says), "{filter}: {err}");
        }
        // Where the unit isn't known, text which looks like one is text
        assert!(matches!(
            FilterExpr::parse("gear = \"50mi\"").unwrap(),
            FilterExpr::Comparison(_, _, Value::String(_))
        ));
        // Lists take plain numbers
        FilterExpr::parse("total_distance in [50mi]").expect_err("a unit in a list");
    }

    /// The units are for what `track_stats` computes, all of it
    #[test]
    fn test_units_cover_the_computed_properties() {
        let source = include_str!("track_stats.rs");
        for (key, units) in UNITS {
            assert!(source.contains(&format!("(\"{key}\", self.")), "{key}");
            assert_eq!(units[0].1, 1.0, "{key}: the stored unit is first");
        }
        assert_eq!(source.matches(".into()),").count(), UNITS.len());
    }

    #[test]
    fn test_quotes() {
        for (filter, plain, value) in [
            (r#"k = "a b""#, r#"k = "a b""#, "a b"),
            // Doubled, in either kind
            (r#"k = "5"" tire""#, r#"k = "5"" tire""#, "5\" tire"),
            ("k = 'it''s'", "k = 'it''s'", "it's"),
            (r#"k = "it's 5""""#, r#"k = "it's 5""""#, "it's 5\""),
            // Typographic
            ("k = “a b”", r#"k = "a b""#, "a b"),
            ("k = „a b“", r#"k = "a b""#, "a b"),
            ("k = ”a b\"", r#"k = "a b""#, "a b"),
            ("k = ‘a b’", "k = 'a b'", "a b"),
            ("k = ‘Steve’s ride’", "k = 'Steve’s ride'", "Steve’s ride"),
            ("k = “it's”", r#"k = "it's""#, "it's"),
            // Inside plain quotes they're what is looked for
            (
                "k = \"Steve’s “ride”\"",
                "k = \"Steve’s “ride”\"",
                "Steve’s “ride”",
            ),
            ("‘k’ = 'a'", "'k' = 'a'", "a"),
        ] {
            assert_eq!(straighten_quotes(filter), plain);
            match FilterExpr::parse(filter).expect(filter) {
                FilterExpr::Comparison(key, _, Value::String(found)) => {
                    assert_eq!((key.as_str(), found.as_str()), ("k", value), "{filter}");
                }
                other => panic!("{filter}: {other:?}"),
            }
        }
        assert_eq!(
            straighten_quotes("a in [“b c”, ‘d’]"),
            "a in [\"b c\", 'd']"
        );
        for filter in ["k = “a", "k = \"a\"\"", "k = ‘a’s", "k = “", "”"] {
            FilterExpr::parse(filter).expect_err(filter);
        }
    }

    #[test]
    fn test_parse_comparisons() {
        let valid_filters = [
            // Comparisons
            "key = value",
            " key  =  value ",
            r#""key" = 'value'"#,
            r#""key" = ''"#,
            "key!=true",
            "key!=false",
            "key < 1",
            "key <= 1.234",
            "key >= value",
            "key > -1.234",
            // key in [value]
            "key in [val1, 'val2', 1.23, false]",
            // has? key
            "has? my_key_1",
            "has? 'my key 2'",
            // key like "foo"
            r#"name like "foo%""#,
            // && and || chains
            "key = value && key2 = 3.14",
            "a = 1 && b = 2 && c = 3",
            "(a = 1 && (b = 2 || c = 3))",
            r#"((key = value)) || x = 1"#,
            "a = 1 || b = 2 || c = 3",
            // negations
            "!(key = value)",
            "!(a = 1 && b = 2)",
            // Up to the term limit
            &["a=1"; MAX_EXPR_TERMS].join(" && "),
            &nested("!(", "a=1", MAX_EXPR_TERMS - 1),
        ];

        // Just check if they parse, assertions about the AST shape are
        // implicitly tested by the SQL generation tests below
        for filter in valid_filters.iter() {
            FilterExpr::parse(filter).expect(filter);
        }
    }

    macro_rules! assert_sql {
        ($input:expr, $expected_sql:expr, [$($param:expr),* $(,)?]) => {
            let expr = FilterExpr::parse($input)
                .expect(&format!("expected valid filter {:?}", $input));

            let mut sql = String::new();
            let mut params: Vec<&dyn ToSql> = Vec::new();
            expr.to_sql(&mut sql, &mut params);
            assert_eq!(sql, $expected_sql);

            let expected = vec![$(ToSqlOutput::from($param)),*];
            let actual: Vec<_> = params.iter().map(|p| p.to_sql().unwrap()).collect();
            assert_eq!(actual, expected);
        };
    }

    #[test]
    fn test_sql_generation() {
        assert_sql!(
            "avg_speed > 18",
            "(properties ->> ? > ?)",
            ["avg_speed", 18.0]
        );
        assert_sql!(
            "activity = ride",
            "(properties ->> ? = ?)",
            ["activity", "ride"]
        );
        assert_sql!(
            r#"city = "東京""#,
            "(properties ->> ? = ?)",
            ["city", "東京"]
        );
        assert_sql!(
            "名前 = 'こんにちは'",
            "(properties ->> ? = ?)",
            ["名前", "こんにちは"]
        );
        assert_sql!(
            "commute = true",
            "(properties ->> ? = ?)",
            ["commute", true]
        );
        assert_sql!(
            "activity_type in [gravel, 'road']",
            "(properties ->> ? IN (?, ?))",
            ["activity_type", "gravel", "road"]
        );
        assert_sql!(
            "has? heart_rate_data",
            "(properties ->> ? IS NOT NULL)",
            ["heart_rate_data"]
        );
        assert_sql!(
            r#"activity_type like "virtual%""#,
            "(properties ->> ? LIKE ?)",
            ["activity_type", "virtual%"]
        );
        assert_sql!(
            "avg_speed > 18 && distance >= 100",
            "((properties ->> ? > ?) AND (properties ->> ? >= ?))",
            ["avg_speed", 18.0, "distance", 100.0]
        );
        assert_sql!(
            "avg_speed < 13 || avg_speed > 65",
            "((properties ->> ? < ?) OR (properties ->> ? > ?))",
            ["avg_speed", 13.0, "avg_speed", 65.0]
        );
        assert_sql!(
            "!(gear = fixed)",
            "(NOT coalesce((properties ->> ? = ?), 0))",
            ["gear", "fixed"]
        );
        assert_sql!(
            "status != deleted",
            "(properties ->> ? IS NOT ?)",
            ["status", "deleted"]
        );
        assert_sql!(
            "(avg_speed > 18 && gear = fixed) || commute = true",
            "(((properties ->> ? > ?) AND (properties ->> ? = ?)) OR (properties ->> ? = ?))",
            ["avg_speed", 18.0, "gear", "fixed", "commute", true]
        );
        // && binds tighter than ||
        assert_sql!(
            "a = 1 && b = 2 || c = 3",
            "(((properties ->> ? = ?) AND (properties ->> ? = ?)) OR (properties ->> ? = ?))",
            ["a", 1.0, "b", 2.0, "c", 3.0]
        );
        assert_sql!(
            "a = 1 || b = 2 && c = 3",
            "((properties ->> ? = ?) OR ((properties ->> ? = ?) AND (properties ->> ? = ?)))",
            ["a", 1.0, "b", 2.0, "c", 3.0]
        );
    }
}
