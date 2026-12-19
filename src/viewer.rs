//! The static viewer written by `induction export --viewer`: a web page which
//! shows a PMTiles archive over a basemap, with no induction server running.
//!
//! The page's files are written beside the archive, so that the directory can
//! be copied to any web server which answers HTTP range requests. They live in
//! `src/viewer/`, and the basemap loader is the one the web UI uses. The
//! libraries and the font go in a `vendor` folder.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "src/viewer/"]
struct ViewerAsset;

/// The page itself. It names the archive, so it's written last.
const INDEX: &str = "index.html";

/// What shows a basemap, shared with the web UI.
const BASEMAP: &str = "basemap.js";

/// The viewer's own files, in the order they're written.
pub const FILES: [&str; 4] = ["viewer.css", BASEMAP, "viewer.js", INDEX];

/// The folder of libraries and fonts, beside the viewer's own files.
pub const VENDOR_DIR: &str = "vendor";

/// The packages of `src/vendor/` which the page loads.
const PACKAGES: [&str; 3] = ["maplibre-gl-4.3.2", "pmtiles-4.4.0", "noto-sans-5.3.1"];

/// Induction's license, in the vendor folder.
const COPYING: &str = "induction/COPYING.txt";

/// The path of every file in the vendor folder.
fn vendor_files() -> Vec<String> {
    let mut files = crate::vendor::files_of(&PACKAGES);
    files.push(COPYING.to_owned());
    files
}

/// A file of the vendor folder.
fn vendor_file(path: &str) -> Result<Cow<'static, [u8]>> {
    if path == COPYING {
        return Ok(crate::components::COPYING.as_bytes().into());
    }
    crate::vendor::get(path).ok_or_else(|| anyhow!("missing file: {path}"))
}

/// What was written, in the order it's named to the user.
pub const FILES_BY_NAME: [&str; 5] = [INDEX, "viewer.css", "viewer.js", BASEMAP, "vendor/"];

/// Every one of the viewer's own files says this near its top. A file that is already
/// there is only replaced if it says so too.
pub const MARKER: &str = "Written by `induction export --viewer`";

/// How much of a file is read to look for `MARKER`.
const MARKER_WINDOW: u64 = 2048;

/// Stands for the archive's file name in `index.html`.
const ARCHIVE_PLACEHOLDER: &str = "$ARCHIVE$";

/// The license notice, for the files which don't carry it in the repo.
const NOTICE_JS: &str = "\
// Written by `induction export --viewer`. This file is part of a viewer for
// an induction heatmap. Induction is free software under the
// GNU General Public License, version 3 or later.
// Source: https://github.com/c0nsumer/induction
//
";

/// A viewer that's been checked and is ready to write.
#[derive(Debug)]
pub struct Viewer {
    dir: PathBuf,
    archive_name: String,
    /// The archive an `index.html` from an earlier export shows, if that's
    /// another one.
    replaces_archive: Option<String>,
}

impl Viewer {
    /// Check that a viewer for the archive at `archive` can be written beside
    /// it. Nothing is written.
    ///
    /// It's an error if one of the viewer's files is already there and isn't
    /// from an earlier export, since writing the viewer would replace it.
    pub fn plan(archive: &Path) -> Result<Self> {
        let archive_name = archive
            .file_name()
            .ok_or_else(|| anyhow!("output path has no file name: {}", archive.display()))?
            .to_str()
            .ok_or_else(|| {
                anyhow!(
                    "the viewer can't name an archive whose file name isn't UTF-8: {}",
                    archive.display()
                )
            })?
            .to_owned();

        // Some filesystems don't tell `Index.html` from `index.html`.
        if FILES
            .iter()
            .chain([&VENDOR_DIR])
            .any(|name| name.eq_ignore_ascii_case(&archive_name))
        {
            bail!(
                "the viewer writes a file named {archive_name}, so the archive needs another name"
            );
        }

        let dir = match archive.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
            _ => PathBuf::from("."),
        };

        for name in FILES {
            if !replaceable(&dir.join(name))? {
                bail!(
                    "{} is already there, and isn't from an earlier `export --viewer`. \
                     It was left alone and nothing was exported. \
                     Move it, or export to a directory of its own.",
                    dir.join(name).display()
                );
            }
        }

        for path in vendor_files() {
            check_vendor_file(&dir, &path)?;
        }

        let replaces_archive = fs::read_to_string(dir.join(INDEX))
            .ok()
            .and_then(|html| archive_named_in(&html))
            .filter(|name| *name != archive_name);

        Ok(Self {
            dir,
            archive_name,
            replaces_archive,
        })
    }

    /// The directory the viewer goes in, which is the archive's.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The archive which an `index.html` already in the directory shows, if
    /// it isn't the one being exported. Writing the viewer changes that.
    pub fn replaces_archive(&self) -> Option<&str> {
        self.replaces_archive.as_deref()
    }

    /// Write the viewer's files. Each is written under another name and
    /// renamed into place, so a file is never left half written.
    pub fn write(&self) -> Result<()> {
        for path in vendor_files() {
            let contents = vendor_file(&path)?;
            // Checked again, for the same reason as below
            if check_vendor_file(&self.dir, &path)? {
                continue;
            }
            let target = self.dir.join(VENDOR_DIR).join(&path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create {parent:?}"))?;
            }
            write_whole(&target, &contents)?;
        }

        for name in FILES {
            let contents = file_contents(name, &self.archive_name)?;
            let path = self.dir.join(name);

            // Checked again: the export in between can take a long while,
            // and a file which was put there meanwhile isn't ours to replace.
            if !replaceable(&path)? {
                bail!(
                    "{} appeared during the export, and isn't from an earlier \
                     `export --viewer`. It was left alone, and the viewer is incomplete.",
                    path.display()
                );
            }

            write_whole(&path, &contents)?;
        }

        Ok(())
    }
}

/// Write a file under another name and rename it into place.
fn write_whole(path: &Path, contents: &[u8]) -> Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(format!(".{}.partial", std::process::id()));
    let partial = PathBuf::from(partial);

    // Never through a link which is waiting under the partial name: that
    // would write over whatever it points at.
    let _ = fs::remove_file(&partial);
    let result = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .and_then(|mut file| file.write_all(contents))
        .and_then(|()| fs::rename(&partial, path))
        .with_context(|| format!("failed to write {path:?}"));

    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Whether the library or font file at `path` in the vendor folder is already
/// there. It has no marker to go by, but its contents never change, so a
/// different file of that name isn't ours: that's an error, and so is a link
/// or a file where a folder belongs.
fn check_vendor_file(dir: &Path, path: &str) -> Result<bool> {
    let mut at = dir.join(VENDOR_DIR);
    let mut parts = path.split('/').peekable();
    loop {
        let Ok(meta) = at.symlink_metadata() else {
            return Ok(false);
        };
        let is_ours = match parts.peek() {
            Some(_) => meta.is_dir(),
            None => {
                let there = meta.is_file()
                    && fs::read(&at).with_context(|| format!("failed to read {at:?}"))?
                        == *vendor_file(path)?;
                if there {
                    return Ok(true);
                }
                false
            }
        };
        if !is_ours {
            bail!(
                "{} is already there, and isn't from an `export --viewer`. \
                 It was left alone. Move it, or export to a directory of its own.",
                at.display()
            );
        }
        // `peek` found one
        at.push(parts.next().unwrap_or_default());
    }
}

/// What the viewer's file `name` holds, for an archive named `archive_name`.
/// Only `index.html` depends on the archive.
pub fn file_contents(name: &str, archive_name: &str) -> Result<Vec<u8>> {
    if name == BASEMAP {
        let asset = crate::web::static_asset(&format!("static/{name}"))
            .ok_or_else(|| anyhow!("missing file: {name}"))?;
        return Ok([NOTICE_JS.as_bytes(), &asset].concat());
    }

    let asset = ViewerAsset::get(name).ok_or_else(|| anyhow!("missing file: {name}"))?;
    if name != INDEX {
        return Ok(asset.data.into_owned());
    }

    let html = std::str::from_utf8(&asset.data).context("index.html isn't UTF-8")?;
    Ok(html
        .replace(ARCHIVE_PLACEHOLDER, &escape_html(archive_name))
        .into_bytes())
}

/// Whether a viewer file can be written at `path`: nothing is there, or
/// what's there is a file from an earlier export. A symbolic link isn't.
fn replaceable(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(_) => Ok(true),
        Ok(meta) => Ok(meta.is_file() && has_marker(path)?),
    }
}

fn has_marker(path: &Path) -> Result<bool> {
    let mut start = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MARKER_WINDOW).read_to_end(&mut start))
        .with_context(|| format!("failed to read {path:?}"))?;

    Ok(String::from_utf8_lossy(&start).contains(MARKER))
}

/// The archive that a viewer's `index.html` names.
fn archive_named_in(html: &str) -> Option<String> {
    let (_, rest) = html.split_once("<meta name=\"induction-archive\" content=\"")?;
    let (name, _) = rest.split_once('"')?;
    Some(unescape_html(name))
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Undo `escape_html`.
fn unescape_html(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_every_file_carries_the_notice() {
        for name in FILES {
            let contents = file_contents(name, "heatmap.pmtiles").unwrap();
            let start = String::from_utf8_lossy(&contents[..contents.len().min(1024)]).into_owned();

            assert!(start.contains(MARKER), "{name} lacks the marker");
            assert!(
                start.contains("GNU General Public License, version 3 or later"),
                "{name} doesn't name the license"
            );
            assert!(
                start.contains("https://github.com/c0nsumer/induction"),
                "{name} doesn't link to the source"
            );
        }
    }

    #[test]
    fn test_shared_files_are_the_web_ui_files() {
        let shipped = file_contents(BASEMAP, "heatmap.pmtiles").unwrap();
        let source = crate::web::static_asset(&format!("static/{BASEMAP}")).unwrap();

        assert_eq!(&shipped[..NOTICE_JS.len()], NOTICE_JS.as_bytes());
        assert_eq!(&shipped[NOTICE_JS.len()..], &source[..]);
    }

    /// A vendor folder which holds something of someone else's is left as it
    /// is, and one from an earlier export is used.
    #[test]
    fn test_vendor_folder_of_someone_else() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("heatmap.pmtiles");
        let vendor = dir.path().join(VENDOR_DIR);
        let library = vendor.join("maplibre-gl-4.3.2/maplibre-gl.js");

        // A file where the folder goes
        fs::write(&vendor, "mine").unwrap();
        assert!(Viewer::plan(&archive).is_err());
        fs::remove_file(&vendor).unwrap();

        // Another file under a name of ours
        fs::create_dir_all(library.parent().unwrap()).unwrap();
        fs::write(&library, "mine").unwrap();
        let err = Viewer::plan(&archive).unwrap_err();
        assert!(err.to_string().contains("is already there"), "{err}");
        assert_eq!(fs::read_to_string(&library).unwrap(), "mine");
        fs::remove_file(&library).unwrap();

        // Other files of theirs are no trouble, and stay
        fs::write(vendor.join("other.js"), "mine").unwrap();
        for _ in 0..2 {
            Viewer::plan(&archive).unwrap().write().unwrap();
        }
        assert!(fs::metadata(&library).unwrap().len() > 100_000);
        assert_eq!(fs::read_to_string(vendor.join("other.js")).unwrap(), "mine");

        #[cfg(unix)]
        {
            let elsewhere = tempfile::tempdir().unwrap();
            fs::remove_dir_all(&vendor).unwrap();
            std::os::unix::fs::symlink(elsewhere.path(), &vendor).unwrap();
            assert!(Viewer::plan(&archive).is_err());
            assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn test_index_names_the_archive_as_text() {
        for name in [
            "heatmap.pmtiles",
            "a b.pmtiles",
            "\"><script>alert(1)</script>.pmtiles",
            "it's & <b>.pmtiles",
            "$ARCHIVE$.pmtiles",
            "&amp;lt;.pmtiles",
        ] {
            let html = String::from_utf8(file_contents(INDEX, name).unwrap()).unwrap();

            assert_eq!(archive_named_in(&html).as_deref(), Some(name));
            assert!(!html.contains("<script>alert"), "{name} wasn't escaped");
            // The name is in the page once, and nowhere as markup.
            assert_eq!(html.matches(&escape_html(name)).count(), 1);
        }
    }

    #[test]
    fn test_only_index_depends_on_the_archive() {
        for name in FILES {
            let same = file_contents(name, "one.pmtiles").unwrap()
                == file_contents(name, "two.pmtiles").unwrap();
            assert_eq!(same, name != INDEX, "{name}");
        }
    }

    #[test]
    fn test_plan_refuses_an_archive_named_as_a_viewer_file() {
        let dir = tempfile::tempdir().unwrap();

        for name in ["index.html", "Index.HTML", "viewer.js", "vendor"] {
            let err = Viewer::plan(&dir.path().join(name)).unwrap_err();
            assert!(err.to_string().contains("needs another name"), "{err}");
        }
    }

    #[test]
    fn test_plan_checks_every_file() {
        for name in FILES {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("heatmap.pmtiles");

            fs::write(dir.path().join(name), "someone else's").unwrap();
            let err = Viewer::plan(&archive).unwrap_err();
            assert!(err.to_string().contains("is already there"), "{err}");

            // A directory of that name isn't ours either.
            fs::remove_file(dir.path().join(name)).unwrap();
            fs::create_dir(dir.path().join(name)).unwrap();
            assert!(Viewer::plan(&archive).is_err());

            fs::remove_dir(dir.path().join(name)).unwrap();
            let viewer = Viewer::plan(&archive).unwrap();
            viewer.write().unwrap();

            // What an earlier export wrote can be replaced.
            let viewer = Viewer::plan(&archive).unwrap();
            assert_eq!(viewer.replaces_archive(), None);
            viewer.write().unwrap();

            let other = Viewer::plan(&dir.path().join("other.pmtiles")).unwrap();
            assert_eq!(other.replaces_archive(), Some("heatmap.pmtiles"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_write_does_not_follow_links_or_replace_newcomers() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("heatmap.pmtiles");
        let viewer = Viewer::plan(&archive).unwrap();

        // A link under the name a file is first written by.
        let target = dir.path().join("precious.txt");
        fs::write(&target, "precious").unwrap();
        let partial = dir
            .path()
            .join(format!("viewer.css.{}.partial", std::process::id()));
        std::os::unix::fs::symlink(&target, &partial).unwrap();

        viewer.write().unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "precious");
        assert!(!partial.exists());

        // A file which turned up between the check and the write.
        let dir = tempfile::tempdir().unwrap();
        let viewer = Viewer::plan(&dir.path().join("heatmap.pmtiles")).unwrap();
        fs::write(dir.path().join(INDEX), "someone else's").unwrap();

        let err = viewer.write().unwrap_err();
        assert!(
            err.to_string().contains("appeared during the export"),
            "{err}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join(INDEX)).unwrap(),
            "someone else's"
        );
    }

    #[test]
    fn test_write_leaves_only_the_viewer() {
        let dir = tempfile::tempdir().unwrap();
        Viewer::plan(&dir.path().join("heatmap.pmtiles"))
            .unwrap()
            .write()
            .unwrap();

        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();

        let mut expected = FILES.map(String::from).to_vec();
        expected.push(VENDOR_DIR.into());
        expected.sort();
        assert_eq!(names, expected);
    }
}
