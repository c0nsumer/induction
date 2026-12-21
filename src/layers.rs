//! Shared layers: the web page's list of heatmap layers, stored in the
//! database so that every visitor sees them. The page keeps its own list in
//! the browser. These are the same records.
//!
//! The list is replaced as a whole. Nothing saved yet is `None`, which is
//! not the same as a saved list: a saved list always has the layer `all`.
//!
//! The list has a version, 0 until it's first saved, and one more after each
//! save. A save can say which version it was made from. If that isn't the
//! version which is saved now, another tab saved in between, and the save
//! is refused rather than undoing the other one.

use std::str::FromStr;

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Deserializer, Serialize};

use crate::db::Database;
use crate::filter::PropertyFilter;
use crate::raster::{self, LinearGradient};

/// The id of "All activities", which is always in the list.
pub const ALL: &str = "all";
/// The most layers in a list: `all`, and 32 more.
pub const MAX_LAYERS: usize = 33;
/// The most characters in a name, once trimmed.
pub const MAX_NAME_CHARS: usize = 100;
/// The longest filter, in bytes. The filter language limits the number of
/// terms, but not how long a value is.
pub const MAX_FILTER_BYTES: usize = 4096;
/// The longest custom gradient, in bytes.
pub const MAX_GRADIENT_BYTES: usize = 1024;
/// The longest id, in bytes.
pub const MAX_ID_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub id: String,
    pub name: String,
    // Each of these must be given, if only as `null`.
    #[serde(deserialize_with = "nullable")]
    pub filter: Option<String>,
    /// The name of a gradient preset.
    #[serde(deserialize_with = "nullable")]
    pub color: Option<String>,
    /// A custom gradient, as `LinearGradient` reads it.
    #[serde(deserialize_with = "nullable")]
    pub gradient: Option<String>,
    pub shown: bool,
}

/// Without `#[serde(default)]`, a field read with this must be present.
fn nullable<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(d)
}

/// What `PUT /api/layers` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub layers: Vec<Layer>,
    /// The version the list was made from, if the sender says.
    pub version: Option<i64>,
}

/// Read a list of layers from JSON, as `PUT /api/layers` gets it, and check
/// it. The error is a sentence for the person who sent it, naming the layer.
pub fn parse(body: &[u8]) -> Result<Put, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        layers: Vec<serde_json::Value>,
        // Absent is no version. `null` isn't a version, so it's refused.
        #[serde(default, deserialize_with = "present")]
        version: Option<u64>,
    }

    let body: Body = serde_json::from_slice(body).map_err(|err| {
        format!("expected {{\"layers\": [...]}}, and optionally \"version\": a number: {err}")
    })?;
    // Versions are stored as SQLite integers, which are `i64`.
    let version = body
        .version
        .map(i64::try_from)
        .transpose()
        .map_err(|_| "the version is larger than any version can be".to_owned())?;
    // Before each layer is read, so that a long list is refused cheaply.
    check_count(body.layers.len())?;

    // One at a time, so that a mistake can say which layer it's in.
    let mut layers = Vec::with_capacity(body.layers.len());
    for (i, value) in body.layers.into_iter().enumerate() {
        let layer: Layer =
            serde_json::from_value(value).map_err(|err| format!("layer {}: {err}", i + 1))?;
        layers.push(layer);
    }
    validate(&mut layers)?;
    Ok(Put { layers, version })
}

/// A value which, when present, must not be `null`.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}

fn check_count(count: usize) -> Result<(), String> {
    if count > MAX_LAYERS {
        return Err(format!(
            "{count} layers, and at most {MAX_LAYERS} can be shared"
        ));
    }
    Ok(())
}

/// Check every rule, and trim the names. Every list which is saved, from
/// the web page or the command line, goes through this.
pub fn validate(layers: &mut [Layer]) -> Result<(), String> {
    check_count(layers.len())?;
    for (i, layer) in layers.iter_mut().enumerate() {
        let which = format!("layer {} ({:?})", i + 1, layer.id);

        let id_ok = (1..=MAX_ID_BYTES).contains(&layer.id.len())
            && layer
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !id_ok {
            return Err(format!(
                "{which}: an id is 1 to {MAX_ID_BYTES} of the letters A-Z and a-z, the digits, \
                 `_`, and `-`"
            ));
        }

        let name = layer.name.trim();
        let chars = name.chars().count();
        if !(1..=MAX_NAME_CHARS).contains(&chars) {
            return Err(format!(
                "{which}: a name is 1 to {MAX_NAME_CHARS} characters, not counting spaces at \
                 either end"
            ));
        }
        if name.chars().any(char::is_control) {
            return Err(format!("{which}: the name has a control character in it"));
        }
        layer.name = name.to_owned();

        if let Some(filter) = &mut layer.filter {
            *filter = crate::filter::straighten_quotes(filter);
            if layer.id == ALL {
                return Err(format!("{which}: \"All activities\" can't have a filter"));
            }
            if filter.len() > MAX_FILTER_BYTES {
                return Err(format!(
                    "{which}: the filter is longer than {MAX_FILTER_BYTES} bytes"
                ));
            }
            PropertyFilter::from_str(filter)
                .map_err(|err| format!("{which}: the filter can't be read: {err}"))?;
        }

        match (&layer.color, &layer.gradient) {
            (Some(_), Some(_)) => {
                return Err(format!("{which}: give a color or a gradient, not both"));
            }
            (Some(color), None) if raster::preset(color).is_none() => {
                return Err(format!("{which}: there is no color named {color:?}"));
            }
            (None, Some(gradient))
                if gradient.len() > MAX_GRADIENT_BYTES
                    || LinearGradient::from_str(gradient).is_err() =>
            {
                return Err(format!("{which}: the gradient can't be read"));
            }
            _ => {}
        }
    }

    for (i, layer) in layers.iter().enumerate() {
        if layers[..i].iter().any(|other| other.id == layer.id) {
            return Err(format!(
                "layer {} ({:?}): another layer has the same id",
                i + 1,
                layer.id
            ));
        }
    }
    if !layers.iter().any(|layer| layer.id == ALL) {
        return Err(format!(
            "there is no layer with the id {ALL:?} (\"All activities\")"
        ));
    }
    Ok(())
}

/// The saved list and its version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Saved {
    /// In its order, or `None` if nothing was ever saved.
    pub layers: Option<Vec<Layer>>,
    pub version: i64,
}

impl Saved {
    /// `{"layers": [...] or null, "version": N}`, as `GET /api/layers`
    /// answers and `induction layers list --json` prints.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable")
    }
}

/// What [`save`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Saved, as this version.
    Saved(i64),
    /// Not saved: the version asked for isn't the saved one, which is this.
    Conflict(Saved),
}

/// The saved list, and its version.
pub fn load(db: &Database) -> Result<Saved> {
    let mut conn = db.connection()?;
    // The list and the version as they were at one moment.
    let tx = conn.transaction()?;
    let saved = load_in(&tx)?;
    tx.commit()?;
    Ok(saved)
}

fn load_in(conn: &rusqlite::Connection) -> Result<Saved> {
    let mut stmt = conn.prepare(
        "SELECT id, name, filter, color, gradient, shown FROM saved_layers ORDER BY position",
    )?;
    let layers = stmt
        .query_map([], |row| {
            Ok(Layer {
                id: row.get(0)?,
                name: row.get(1)?,
                filter: row.get(2)?,
                color: row.get(3)?,
                gradient: row.get(4)?,
                shown: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Saved {
        layers: (!layers.is_empty()).then_some(layers),
        version: version_in(conn)?,
    })
}

fn version_in(conn: &rusqlite::Connection) -> Result<i64> {
    // No row until the first save.
    Ok(conn
        .query_row(
            "SELECT version FROM saved_layers_version WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Replace the saved list with `layers`, which must have passed
/// [`validate`], if the saved version is `expected` (or always, if
/// `expected` is `None`). The check and the write are one transaction, so
/// of two saves made from the same version, only one is kept.
pub fn save(db: &Database, layers: &[Layer], expected: Option<i64>) -> Result<Outcome> {
    let mut conn = db.connection()?;
    // Immediate: the write lock is taken before the version is read.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version = version_in(&tx)?;
    if expected.is_some_and(|expected| expected != version) {
        let saved = load_in(&tx)?;
        tx.commit()?;
        return Ok(Outcome::Conflict(saved));
    }

    let next = write_in(&tx, layers, version)?;
    tx.commit()?;
    Ok(Outcome::Saved(next))
}

/// Replace the saved list, which is at `version`, with `layers`. Gives the
/// new version.
fn write_in(tx: &rusqlite::Connection, layers: &[Layer], version: i64) -> Result<i64> {
    tx.execute("DELETE FROM saved_layers", [])?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO saved_layers (position, id, name, filter, color, gradient, shown) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )?;
        for (position, layer) in layers.iter().enumerate() {
            stmt.execute(params![
                position as i64,
                layer.id,
                layer.name,
                layer.filter,
                layer.color,
                layer.gradient,
                layer.shown,
            ])?;
        }
    }
    let next = version
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("the shared layers' version can't go higher"))?;
    tx.execute(
        "INSERT OR REPLACE INTO saved_layers_version (id, version) VALUES (1, ?)",
        [next],
    )?;
    Ok(next)
}

/// "All activities", as the web page makes it.
pub fn all_layer() -> Layer {
    Layer {
        id: ALL.to_owned(),
        name: "All activities".to_owned(),
        filter: None,
        color: None,
        gradient: None,
        shown: true,
    }
}

/// An id for a new layer, made the way the web page makes them: `l`, the
/// time in milliseconds, and a random number up to 36^4, both in base 36.
pub fn new_id() -> String {
    use std::hash::BuildHasher;

    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    // A hasher with a random key is random enough for this, and needs no
    // dependency.
    let random = std::collections::hash_map::RandomState::new().hash_one(millis) % 36u64.pow(4);
    format!("l{}{}", base36(millis), base36(u128::from(random)))
}

fn base36(mut n: u128) -> String {
    let mut digits = vec![];
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).expect("a digit"));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

/// Change the saved list: `change` is given the list as it's saved now
/// (`None` if nothing was ever saved), and gives the list to save. That is
/// checked by [`validate`] and saved as the next version. The read and the
/// write are one transaction, so nothing saved in between is undone, and a
/// page which made its changes from the version before gets a conflict on
/// its next save, as it would from another tab.
///
/// Whether a layer is shown is each visitor's own, so as the page does,
/// every record is saved shown if it's "All activities" and hidden if not.
///
/// Gives the list and version as saved.
pub fn edit(
    db: &Database,
    change: impl FnOnce(Option<Vec<Layer>>) -> Result<Vec<Layer>, String>,
) -> Result<Saved> {
    let mut conn = db.connection()?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let saved = load_in(&tx)?;

    let mut layers = change(saved.layers).map_err(anyhow::Error::msg)?;
    for layer in &mut layers {
        layer.shown = layer.id == ALL;
    }
    validate(&mut layers).map_err(anyhow::Error::msg)?;

    let version = write_in(&tx, &layers, saved.version)?;
    tx.commit()?;
    Ok(Saved {
        layers: Some(layers),
        version,
    })
}

// The changes `induction layers` makes, each to the saved list (`None` if
// nothing was ever saved), for [`edit`]. Each gives the list to save, or a
// sentence saying why not. What every list must be is left to `validate`.

/// The list a change is made to: the saved one, or, if nothing was ever
/// saved, "All activities" alone, which is what the web page's first save
/// starts from too.
fn or_first(saved: Option<Vec<Layer>>) -> Vec<Layer> {
    saved.unwrap_or_else(|| vec![all_layer()])
}

/// Where the layer `id` is in `layers`.
fn position_of(layers: &[Layer], id: &str) -> Result<usize, String> {
    layers
        .iter()
        .position(|layer| layer.id == id)
        .ok_or_else(|| format!("there is no shared layer with the id {id:?}"))
}

/// Check that `position` is a place in a list which is `len` long.
fn check_position(position: usize, len: usize) -> Result<(), String> {
    if position >= len {
        return Err(format!(
            "position {position} is past the end of the list: 0 is the top, and {} the bottom",
            len - 1
        ));
    }
    Ok(())
}

/// Put `layer` in the list at `position` (0 is the top).
pub fn add(saved: Option<Vec<Layer>>, layer: Layer, position: usize) -> Result<Vec<Layer>, String> {
    let mut layers = or_first(saved);
    check_position(position, layers.len() + 1)?;
    layers.insert(position, layer);
    Ok(layers)
}

/// What [`change`] changes in a layer. `None` leaves a field as it is.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub name: Option<String>,
    /// `Some(None)` takes the filter away.
    pub filter: Option<Option<String>>,
    /// The color and the gradient, which are one choice: setting one takes
    /// away the other.
    pub look: Option<(Option<String>, Option<String>)>,
}

/// Change the layer `id`.
pub fn change(saved: Option<Vec<Layer>>, id: &str, changes: Changes) -> Result<Vec<Layer>, String> {
    let mut layers = or_first(saved);
    let index = position_of(&layers, id)?;
    let layer = &mut layers[index];
    if let Some(name) = changes.name {
        if layer.id == ALL {
            return Err(
                "\"All activities\" keeps its name: the web page always calls it that".to_owned(),
            );
        }
        layer.name = name;
    }
    if let Some(filter) = changes.filter {
        layer.filter = filter;
    }
    if let Some((color, gradient)) = changes.look {
        layer.color = color;
        layer.gradient = gradient;
    }
    Ok(layers)
}

/// Move the layer `id` to `position` (0 is the top).
pub fn move_to(saved: Option<Vec<Layer>>, id: &str, position: usize) -> Result<Vec<Layer>, String> {
    let mut layers = or_first(saved);
    let from = position_of(&layers, id)?;
    check_position(position, layers.len())?;
    let layer = layers.remove(from);
    layers.insert(position, layer);
    Ok(layers)
}

/// Take the layer `id` out of the list.
pub fn remove(saved: Option<Vec<Layer>>, id: &str) -> Result<Vec<Layer>, String> {
    if id == ALL {
        return Err(
            "\"All activities\" (`all`) can't be removed: it's always in the list".to_owned(),
        );
    }
    let mut layers = or_first(saved);
    layers.remove(position_of(&layers, id)?);
    Ok(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn all() -> serde_json::Value {
        json!({"id": "all", "name": "All activities", "filter": null, "color": null,
               "gradient": null, "shown": true})
    }

    fn rides() -> serde_json::Value {
        json!({"id": "rides-1", "name": "  Rides ", "filter": "activity_type = cycling",
               "color": "blue-red", "gradient": null, "shown": false})
    }

    fn body(layers: &[serde_json::Value]) -> Vec<u8> {
        serde_json::to_vec(&json!({ "layers": layers })).unwrap()
    }

    fn with(base: serde_json::Value, key: &str, value: serde_json::Value) -> serde_json::Value {
        let mut base = base;
        base[key] = value;
        base
    }

    fn saved(layers: Option<Vec<Layer>>, version: i64) -> Saved {
        Saved { layers, version }
    }

    #[test]
    fn test_round_trip() {
        let db = Database::memory().unwrap();
        assert_eq!(load(&db).unwrap(), saved(None, 0));

        let put = parse(&body(&[rides(), all()])).unwrap();
        assert_eq!(put.version, None);
        let layers = put.layers;
        assert_eq!(layers[0].name, "Rides", "names are trimmed");
        assert_eq!(save(&db, &layers, None).unwrap(), Outcome::Saved(1));
        assert_eq!(load(&db).unwrap(), saved(Some(layers.clone()), 1));

        let gradient = with(
            with(all(), "gradient", json!("1:ff0000;50:ffffff")),
            "shown",
            json!(false),
        );
        let fewer = parse(&body(&[gradient])).unwrap().layers;
        assert_eq!(save(&db, &fewer, Some(1)).unwrap(), Outcome::Saved(2));
        assert_eq!(load(&db).unwrap(), saved(Some(fewer.clone()), 2));

        // Made from an older version: refused, with what's saved now.
        assert_eq!(
            save(&db, &layers, Some(1)).unwrap(),
            Outcome::Conflict(saved(Some(fewer.clone()), 2))
        );
        assert_eq!(
            save(&db, &layers, Some(3)).unwrap(),
            Outcome::Conflict(saved(Some(fewer), 2))
        );
        // Without a version, it's saved whatever the version is.
        assert_eq!(save(&db, &layers, None).unwrap(), Outcome::Saved(3));
        assert_eq!(load(&db).unwrap(), saved(Some(layers), 3));
    }

    #[test]
    fn test_version_in_the_body() {
        let with_version = |version: serde_json::Value| {
            serde_json::to_vec(&json!({ "layers": [all()], "version": version })).unwrap()
        };
        assert_eq!(parse(&with_version(json!(0))).unwrap().version, Some(0));
        assert_eq!(parse(&with_version(json!(41))).unwrap().version, Some(41));
        assert_eq!(
            parse(&with_version(json!(i64::MAX))).unwrap().version,
            Some(i64::MAX)
        );
        for wrong in [
            json!(-1),
            json!(1.5),
            json!("1"),
            json!(null),
            json!(true),
            json!([1]),
        ] {
            let err = parse(&with_version(wrong.clone())).unwrap_err();
            assert!(
                err.starts_with("expected {\"layers\": [...]}"),
                "{wrong}: {err}"
            );
        }
        let err = parse(&with_version(json!(u64::MAX))).unwrap_err();
        assert!(err.contains("larger than any version"), "{err}");
        let err = parse(br#"{"layers": [], "version": 18446744073709551616}"#).unwrap_err();
        assert!(err.starts_with("expected"), "{err}");
    }

    #[test]
    fn test_rejected() {
        let long_name = "x".repeat(MAX_NAME_CHARS + 1);
        let long_filter = format!("a = \"{}\"", "x".repeat(MAX_FILTER_BYTES));
        let mut too_many = vec![all()];
        too_many.extend((0..MAX_LAYERS).map(|i| with(rides(), "id", json!(format!("l{i}")))));
        let mut missing_field = rides();
        missing_field.as_object_mut().unwrap().remove("gradient");

        let cases: Vec<(Vec<serde_json::Value>, &str)> = vec![
            (vec![rides()], "no layer with the id \"all\""),
            (vec![], "no layer with the id \"all\""),
            (vec![all(), all()], "same id"),
            (
                vec![all(), rides(), rides()],
                "layer 3 (\"rides-1\"): another",
            ),
            (too_many, "at most 33"),
            (vec![all(), with(rides(), "id", json!(""))], "layer 2"),
            (vec![all(), with(rides(), "id", json!("a b"))], "an id is"),
            (
                vec![all(), with(rides(), "id", json!("x".repeat(65)))],
                "an id is",
            ),
            (vec![all(), with(rides(), "id", json!("é"))], "an id is"),
            (
                vec![all(), with(rides(), "id", json!(7))],
                "layer 2: invalid type",
            ),
            (
                vec![all(), with(rides(), "name", json!("   "))],
                "a name is",
            ),
            (
                vec![all(), with(rides(), "name", json!(long_name))],
                "a name is",
            ),
            (
                vec![all(), with(rides(), "name", json!("a\u{7}b"))],
                "control",
            ),
            (vec![all(), with(rides(), "name", json!("a\nb"))], "control"),
            (
                vec![with(all(), "filter", json!("a = 1"))],
                "can't have a filter",
            ),
            (
                vec![all(), with(rides(), "filter", json!("a ="))],
                "filter can't be read",
            ),
            (
                vec![all(), with(rides(), "filter", json!(long_filter))],
                "longer than",
            ),
            (
                vec![all(), with(rides(), "color", json!("nope"))],
                "no color named",
            ),
            (
                vec![all(), with(rides(), "gradient", json!("1:ff0000"))],
                "not both",
            ),
            (
                vec![
                    all(),
                    with(with(rides(), "color", json!(null)), "gradient", json!("zz")),
                ],
                "gradient can't be read",
            ),
            (
                vec![all(), with(rides(), "shown", json!("yes"))],
                "layer 2: invalid type",
            ),
            (
                vec![all(), with(rides(), "shown", json!(null))],
                "layer 2: invalid type",
            ),
            (
                vec![all(), with(rides(), "extra", json!(1))],
                "layer 2: unknown field",
            ),
            (
                vec![all(), missing_field],
                "layer 2: missing field `gradient`",
            ),
        ];
        for (layers, expected) in cases {
            let err = parse(&body(&layers)).unwrap_err();
            assert!(err.contains(expected), "{err:?} for {layers:?}");
        }

        for wrong in [
            &b"{}"[..],
            b"{\"layers\": null}",
            b"{\"layers\": {}}",
            b"[]",
            b"{\"layers\": [], \"more\": 1}",
            b"not json",
        ] {
            let err = parse(wrong).unwrap_err();
            assert!(err.starts_with("expected {\"layers\": [...]}"), "{err}");
        }
    }

    fn layer(id: &str, name: &str) -> Layer {
        Layer {
            id: id.to_owned(),
            name: name.to_owned(),
            filter: None,
            color: None,
            gradient: None,
            shown: false,
        }
    }

    fn ids(layers: &[Layer]) -> Vec<&str> {
        layers.iter().map(|layer| layer.id.as_str()).collect()
    }

    #[test]
    fn test_first_change_starts_from_all_activities() {
        // As the page's first save: the new layer on top of "All activities".
        let layers = add(None, layer("rides", "Rides"), 0).unwrap();
        assert_eq!(ids(&layers), ["rides", "all"]);
        assert_eq!(layers[1], all_layer());
        assert_eq!(
            ids(&add(None, layer("rides", "Rides"), 1).unwrap()),
            ["all", "rides"]
        );
        let err = add(None, layer("rides", "Rides"), 2).unwrap_err();
        assert!(err.contains("position 2 is past the end"), "{err}");
    }

    #[test]
    fn test_list_changes() {
        let saved = Some(vec![layer("a", "A"), all_layer(), layer("b", "B")]);

        let moved = move_to(saved.clone(), "b", 0).unwrap();
        assert_eq!(ids(&moved), ["b", "a", "all"]);
        assert!(move_to(saved.clone(), "b", 3).is_err());
        assert!(
            move_to(saved.clone(), "nope", 0)
                .unwrap_err()
                .contains("no shared layer")
        );

        assert_eq!(ids(&remove(saved.clone(), "a").unwrap()), ["all", "b"]);
        assert!(
            remove(saved.clone(), "all")
                .unwrap_err()
                .contains("can't be removed")
        );
        assert!(
            remove(saved.clone(), "nope")
                .unwrap_err()
                .contains("\"nope\"")
        );

        let mut filtered = saved.clone().unwrap();
        filtered[0].filter = Some("a = 1".to_owned());
        filtered[0].gradient = Some("1:ff0000".to_owned());
        let changed = change(
            Some(filtered),
            "a",
            Changes {
                name: Some("Renamed".to_owned()),
                filter: Some(None),
                look: Some((Some("orange".to_owned()), None)),
            },
        )
        .unwrap();
        assert_eq!(changed[0].name, "Renamed");
        assert_eq!(changed[0].filter, None);
        assert_eq!(
            (changed[0].color.as_deref(), changed[0].gradient.as_deref()),
            (Some("orange"), None)
        );

        // Only what's given changes.
        let same = change(saved.clone(), "b", Changes::default()).unwrap();
        assert_eq!(Some(same), saved);

        let renamed = Changes {
            name: Some("Everything".to_owned()),
            ..Changes::default()
        };
        assert!(
            change(saved.clone(), "all", renamed)
                .unwrap_err()
                .contains("keeps its name")
        );
    }

    #[test]
    fn test_edit_checks_and_counts_like_a_save() {
        let db = Database::memory().unwrap();
        let saved = edit(&db, |saved| add(saved, layer("rides", " Rides "), 0)).unwrap();
        assert_eq!(saved.version, 1);
        let layers = saved.layers.unwrap();
        assert_eq!(layers[0].name, "Rides", "checked, so trimmed");
        // Shown as the page sends it: "All activities", and nothing else.
        assert_eq!(
            layers.iter().map(|l| l.shown).collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(
            load(&db).unwrap(),
            Saved {
                layers: Some(layers.clone()),
                version: 1
            }
        );

        // A list which `validate` refuses is refused, with its reason, and
        // nothing changes.
        let mut bad = layer("bad", "Bad");
        bad.filter = Some("a =".to_owned());
        let err = edit(&db, |saved| add(saved, bad, 0))
            .unwrap_err()
            .to_string();
        assert!(err.contains("the filter can't be read"), "{err}");
        let mut bad = layer("bad", "Bad");
        bad.color = Some("nope".to_owned());
        assert!(edit(&db, |saved| add(saved, bad, 0)).is_err());
        assert!(edit(&db, |saved| add(saved, layer("rides", "Again"), 0)).is_err());
        let err = edit(&db, |saved| {
            (0..MAX_LAYERS)
                .try_fold(saved, |list, i| {
                    add(list, layer(&format!("l{i}"), "x"), 0).map(Some)
                })
                .map(Option::unwrap)
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("at most 33"), "{err}");
        assert_eq!(load(&db).unwrap().version, 1);

        // A page which made its changes from version 1 is now told to merge.
        edit(&db, |saved| move_to(saved, "all", 0)).unwrap();
        assert!(
            matches!(save(&db, &layers, Some(1)).unwrap(), Outcome::Conflict(saved) if saved.version == 2)
        );
    }

    #[test]
    fn test_new_ids_are_valid_and_differ() {
        let ids: std::collections::HashSet<String> = (0..50).map(|_| new_id()).collect();
        assert!(ids.len() > 45, "{ids:?}");
        for id in &ids {
            let mut layers = vec![all_layer(), layer(id, "x")];
            validate(&mut layers).unwrap();
            assert!(id.starts_with('l'), "{id}");
        }
    }

    #[test]
    fn test_json_is_what_parse_reads() {
        let saved = Saved {
            layers: Some(vec![layer("a", "A"), all_layer()]),
            version: 7,
        };
        let json = saved.to_json();
        assert!(
            json.starts_with(r#"{"layers":[{"id":"a","name":"A","filter":null,"#),
            "{json}"
        );
        assert!(json.ends_with(r#"],"version":7}"#), "{json}");
        let put = parse(json.as_bytes()).unwrap();
        assert_eq!((Some(put.layers), put.version), (saved.layers, Some(7)));
        assert_eq!(
            Saved {
                layers: None,
                version: 0
            }
            .to_json(),
            r#"{"layers":null,"version":0}"#
        );
    }
}
