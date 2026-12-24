//! The reader builds from this repository alone.
//!
//! Another project takes it by a commit of this repository. Cargo can only do that if no dependency is a path to a
//! folder outside the repository.

use std::path::Path;

/// Every `path = "..."` of a manifest that leaves the repository. The manifest is `depth` folders below its root.
fn leaving(manifest: &str, depth: usize) -> Vec<String> {
    let mut found = Vec::new();
    let lines = manifest.lines().map(str::trim_start);
    for line in lines.filter(|line| !line.starts_with('#')) {
        let mut rest = line;
        while let Some(at) = rest.find("path") {
            rest = &rest[at + 4..];
            let Some(value) = rest.trim_start().strip_prefix('=') else {
                continue;
            };
            let Some(value) = value.trim_start().strip_prefix('"') else {
                continue;
            };
            let path = &value[..value.find('"').expect("a path ends with a quote")];
            let up = path.split('/').take_while(|part| *part == "..").count();
            if up > depth || path.starts_with('/') {
                found.push(path.to_owned());
            }
        }
    }
    found
}

#[test]
fn no_dependency_is_a_folder_outside_this_repository() {
    // This crate is two folders below the root: crates/runepact-reader.
    let reader = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = reader.parent().and_then(Path::parent).unwrap();
    assert!(root.join("Cargo.lock").is_file(), "{}", root.display());
    for (manifest, depth) in [("Cargo.toml", 0), ("crates/runepact-reader/Cargo.toml", 2)] {
        let text = std::fs::read_to_string(root.join(manifest)).unwrap();
        assert_eq!(leaving(&text, depth), [""; 0], "{manifest}");
    }

    // A path that leaves is noticed, and one that stays is not.
    let beside = r#"flac = { path = "../../../scriptorium-audio-media/crates/scriptorium-flac" }"#;
    assert_eq!(
        leaving(beside, 2),
        ["../../../scriptorium-audio-media/crates/scriptorium-flac"]
    );
    let inside = "runepact = { path = \"../runepact\" }\n# path = \"../../../beside\"\n";
    assert_eq!(leaving(inside, 2), [""; 0]);
}
