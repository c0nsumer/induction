//! The other open source projects Induction is built with, as Help -> About
//! lists them.
//!
//! The versions aren't typed in here: they come from `Cargo.lock`, the
//! vendored folders' names, and SQLite itself, so the list shows what is in
//! this build. The tests fail when a dependency or a vendored package has no
//! entry.

use serde::Serialize;

/// What the page loads from `src/vendor/`: `(package, name, address,
/// license)`. A package's folder is its name and version.
const VENDORED: &[(&str, &str, &str, &str)] = &[
    (
        "maplibre-gl",
        "MapLibre GL JS",
        "https://github.com/maplibre/maplibre-gl-js",
        "BSD-3-Clause",
    ),
    (
        "noto-sans",
        "Noto Sans",
        "https://github.com/notofonts/latin-greek-cyrillic",
        "OFL-1.1",
    ),
    (
        "noto-sans-mono",
        "Noto Sans Mono",
        "https://github.com/notofonts/latin-greek-cyrillic",
        "OFL-1.1",
    ),
    (
        "pmtiles",
        "PMTiles",
        "https://github.com/protomaps/PMTiles",
        "BSD-3-Clause",
    ),
];

/// The crates in `[dependencies]`: `(name, address, license)`.
#[rustfmt::skip]
const CRATES: &[(&str, &str, &str)] = &[
    ("anyhow", "https://github.com/dtolnay/anyhow", "MIT OR Apache-2.0"),
    ("axum", "https://github.com/tokio-rs/axum", "MIT"),
    ("clap", "https://github.com/clap-rs/clap", "MIT OR Apache-2.0"),
    ("clap_mangen", "https://github.com/clap-rs/clap", "MIT OR Apache-2.0"),
    ("csv", "https://github.com/BurntSushi/rust-csv", "Unlicense OR MIT"),
    ("fitparser", "https://github.com/stadelmanma/fitparse-rs", "MIT"),
    ("flate2", "https://github.com/rust-lang/flate2-rs", "MIT OR Apache-2.0"),
    ("geo", "https://github.com/georust/geo", "MIT OR Apache-2.0"),
    ("geo-types", "https://github.com/georust/geo", "MIT OR Apache-2.0"),
    ("getrandom", "https://github.com/rust-random/getrandom", "MIT OR Apache-2.0"),
    ("line_drawing", "https://github.com/expenses/line_drawing", "MIT"),
    ("pmtiles", "https://github.com/stadiamaps/pmtiles-rs", "MIT OR Apache-2.0"),
    ("png", "https://github.com/image-rs/image-png", "MIT OR Apache-2.0"),
    ("quick-xml", "https://github.com/tafia/quick-xml", "MIT"),
    ("r2d2", "https://github.com/sfackler/r2d2", "MIT OR Apache-2.0"),
    ("r2d2_sqlite", "https://github.com/ivanceras/r2d2-sqlite", "MIT"),
    ("rayon", "https://github.com/rayon-rs/rayon", "MIT OR Apache-2.0"),
    ("reqwest", "https://github.com/seanmonstar/reqwest", "MIT OR Apache-2.0"),
    ("rusqlite", "https://github.com/rusqlite/rusqlite", "MIT"),
    ("rust-embed", "https://pyrossh.dev/repos/rust-embed", "MIT"),
    ("serde", "https://github.com/serde-rs/serde", "MIT OR Apache-2.0"),
    ("serde_json", "https://github.com/serde-rs/json", "MIT OR Apache-2.0"),
    ("sha2", "https://github.com/RustCrypto/hashes", "MIT OR Apache-2.0"),
    ("time", "https://github.com/time-rs/time", "MIT OR Apache-2.0"),
    ("tokio", "https://github.com/tokio-rs/tokio", "MIT"),
    ("tower-http", "https://github.com/tower-rs/tower-http", "MIT"),
    ("tracing", "https://github.com/tokio-rs/tracing", "MIT"),
    ("tracing-subscriber", "https://github.com/tokio-rs/tracing", "MIT"),
    ("walkdir", "https://github.com/BurntSushi/walkdir", "Unlicense OR MIT"),
    ("zip", "https://github.com/zip-rs/zip2", "MIT"),
];

/// Induction's own license.
pub(crate) const COPYING: &str = include_str!("../COPYING");

/// The licenses of every crate in the program, and of the ones they use.
/// Written by `scripts/licenses.py`.
const RUST_LIBRARIES: &str = include_str!("../licenses/rust-libraries.txt");

/// What is served under `/static/licenses/`. The texts are in the program, so
/// that they go wherever it does.
pub(crate) fn license_text(name: &str) -> Option<&'static str> {
    match name {
        "COPYING.txt" => Some(COPYING),
        "rust-libraries.txt" => Some(RUST_LIBRARIES),
        _ => None,
    }
}

const CARGO_LOCK: &str = include_str!("../Cargo.lock");

#[derive(Debug, Serialize)]
pub(crate) struct Component {
    name: &'static str,
    url: &'static str,
    version: String,
    license: &'static str,
    /// Where this server has the license's text, for what is vendored.
    license_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Components {
    /// Used by the page.
    page: Vec<Component>,
    /// Used by the program.
    program: Vec<Component>,
}

/// The version of one of our own dependencies in `Cargo.lock`.
///
/// Where the lock file has several versions of a crate, our own entry says
/// which one is ours (`"getrandom 0.4.3"`).
fn locked_version(name: &str) -> Option<&'static str> {
    let field = |package: &'static str, key: &str| {
        package.lines().find_map(|line| {
            line.strip_prefix(key)?
                .strip_prefix(" = \"")?
                .strip_suffix('"')
        })
    };
    let packages = || CARGO_LOCK.split("[[package]]").skip(1);

    let ours = packages().find(|p| field(p, "name") == Some(env!("CARGO_PKG_NAME")))?;
    let mut entry = ours
        .lines()
        .filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\","))
        .map(|dependency| dependency.split(' '))
        .find_map(|mut words| (words.next() == Some(name)).then_some(words))?;

    entry.next().or_else(|| {
        packages()
            .find(|p| field(p, "name") == Some(name))
            .and_then(|p| field(p, "version"))
    })
}

pub(crate) fn all() -> Components {
    let packages = crate::vendor::packages();
    let page = VENDORED
        .iter()
        .filter_map(|&(package, name, url, license)| {
            let (folder, version) = packages.iter().find_map(|folder| {
                let (found, version) = folder.rsplit_once('-')?;
                (found == package).then_some((folder, version))
            })?;
            let text = crate::vendor::files_of(&[folder])
                .into_iter()
                .find(|path| path.contains("/LICENSE"));
            Some(Component {
                name,
                url,
                version: version.to_owned(),
                license,
                license_url: text.map(|path| format!("/static/vendor/{path}")),
            })
        })
        .collect();

    let sqlite = Component {
        name: "SQLite",
        url: "https://sqlite.org/",
        version: rusqlite::version().to_owned(),
        license: "Public domain",
        license_url: None,
    };
    let crates = CRATES.iter().filter_map(|&(name, url, license)| {
        Some(Component {
            name,
            url,
            version: locked_version(name)?.to_owned(),
            license,
            license_url: None,
        })
    });

    Components {
        page,
        program: std::iter::once(sqlite).chain(crates).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_every_dependency_is_listed_with_its_version() {
        let manifest = include_str!("../Cargo.toml");
        let (_, rest) = manifest.split_once("\n[dependencies]\n").unwrap();
        let section = rest.split("\n[").next().unwrap();
        let dependencies: Vec<&str> = section
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| Some(line.split_once(" = ")?.0))
            .collect();
        assert!(dependencies.len() > 20, "{dependencies:?}");

        let program = all().program;
        for name in &dependencies {
            assert!(
                program.iter().any(|c| c.name == *name),
                "{name} has no entry in components.rs"
            );
        }
        // SQLite is the one which isn't a crate. An entry with no version
        // would be missing here.
        assert_eq!(program.len(), dependencies.len() + 1);
        assert_eq!(CRATES.len(), dependencies.len());
    }

    /// If this fails, run `scripts/licenses.py`.
    #[test]
    fn test_license_texts_are_for_what_is_locked() {
        let listed: Vec<(&str, &str)> = RUST_LIBRARIES
            .lines()
            .filter_map(|line| {
                let mut words = line.strip_prefix("- ")?.split(' ');
                let (name, version) = (words.next()?, words.next()?);
                let is_version = version.starts_with(|c: char| c.is_ascii_digit());
                // License texts have lists of their own
                (is_version && version.contains('.')).then_some((name, version))
            })
            .collect();
        assert!(listed.len() > 200, "{}", listed.len());

        for (name, version) in &listed {
            let locked = format!("name = \"{name}\"\nversion = \"{version}\"\n");
            assert!(CARGO_LOCK.contains(&locked), "{name} {version}");
        }
        for (name, ..) in CRATES {
            let version = locked_version(name).unwrap();
            assert!(listed.contains(&(*name, version)), "{name} {version}");
        }
    }

    #[test]
    fn test_locked_version_is_the_one_we_use() {
        let getrandom = locked_version("getrandom").unwrap();
        assert!(getrandom.starts_with("0.4."), "{getrandom}");
        assert_eq!(locked_version("no-such-crate"), None);
    }

    #[test]
    fn test_every_vendored_package_is_listed_with_its_license() {
        let page = all().page;
        assert_eq!(page.len(), crate::vendor::packages().len());
        assert_eq!(page.len(), VENDORED.len());
        for component in &page {
            let url = component.license_url.as_ref().unwrap();
            let path = url.strip_prefix("/static/vendor/").unwrap();
            assert!(crate::vendor::get(path).is_some(), "{url}");
            assert!(component.version.starts_with(|c: char| c.is_ascii_digit()));
        }
    }
}
