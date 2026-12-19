//! The JavaScript libraries and fonts the web UI and the exported viewer use,
//! so that neither loads them from another server.
//!
//! They live in `src/vendor/`, unchanged, as `scripts/vendor.py` puts them
//! there. Each package's folder is named for its version, so a path always
//! means the same contents.

use std::borrow::Cow;
use std::collections::BTreeSet;

use rust_embed::Embed;

#[derive(Embed)]
#[folder = "src/vendor/"]
struct VendorAsset;

/// A file, by its path under `src/vendor/`.
pub(crate) fn get(path: &str) -> Option<Cow<'static, [u8]>> {
    VendorAsset::get(path).map(|file| file.data)
}

/// The path of every file in the folders of `packages`.
pub(crate) fn files_of(packages: &[&str]) -> Vec<String> {
    VendorAsset::iter()
        .filter(|path| {
            path.split_once('/')
                .is_some_and(|(package, _)| packages.contains(&package))
        })
        .map(Cow::into_owned)
        .collect()
}

/// The folder of every package (eg: `pmtiles-4.4.0`).
pub(crate) fn packages() -> BTreeSet<String> {
    VendorAsset::iter()
        .filter_map(|path| Some(path.split_once('/')?.0.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_every_package_has_its_license() {
        let packages = packages();
        assert_eq!(packages.len(), 4, "{packages:?}");

        for package in &packages {
            let files = files_of(&[package]);
            assert!(
                files.iter().any(|path| path.contains("/LICENSE")),
                "{package}: {files:?}"
            );
        }
    }
}
