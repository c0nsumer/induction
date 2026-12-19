//! What the two HTML pages load.

use std::path::Path;

/// Every script, stylesheet, and font of both pages is in this repository, so
/// the pages work with no internet connection.
#[test]
fn pages_load_nothing_from_other_servers() {
    for (name, html, prefix) in [
        ("web", include_str!("../src/web/index.html"), "/static/"),
        ("viewer", include_str!("../src/viewer/index.html"), ""),
    ] {
        let mut vendored = 0;
        for tag in html.split('<') {
            let attribute = if tag.starts_with("script ") {
                "src=\""
            } else if tag.starts_with("link ") {
                "href=\""
            } else {
                continue;
            };
            let (_, rest) = tag.split_once(attribute).expect(tag);
            let (url, _) = rest.split_once('"').expect(tag);
            if url.starts_with("data:") {
                continue;
            }
            assert!(!url.contains("//"), "{name}: {url}");

            let path = url.strip_prefix(prefix).expect(url);
            if let Some(path) = path.strip_prefix("vendor/") {
                vendored += 1;
                check_vendored(Path::new("src/vendor").join(path).as_path());
            }
        }
        assert!(vendored >= 3, "{name}: {vendored}");
    }
}

/// The file is there, and so is each font it names.
fn check_vendored(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("{path:?}: {err}"));
    if path.extension().is_none_or(|extension| extension != "css") {
        return;
    }
    for part in text.split("url(").skip(1) {
        let (url, _) = part.split_once(')').unwrap();
        let url = url.trim_matches(['"', '\'']);
        assert!(!url.starts_with("http"), "{path:?}: {url}");
        if url.ends_with(".woff2") {
            assert!(path.with_file_name("").join(url).is_file(), "{url}");
        }
    }
}
