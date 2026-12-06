//! `pumpkin-plugin-wit/mod-server` is a copy of pumpkin-mod's `wit/server`
//! (`pumpkin_mod::wit::SERVER`) with a header line; this keeps it in step.

use std::fs;
use std::path::{Path, PathBuf};

/// The first line of every copied file.
const HEADER: &str = "// GENERATED from pumpkin-mod wit/server; do not edit. Regenerate: PUMPKIN_BLESS_WIT=1 cargo test -p pumpkin-wasm-host-v0_2 mod_server_wit";

fn copy_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../pumpkin-plugin-wit/mod-server")
}

/// The text without carriage returns, so checkouts with CRLF still match.
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn wit_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            wit_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "wit") {
            out.push(path);
        }
    }
}

#[test]
fn mod_server_wit_matches_pumpkin_mod() {
    let bless = std::env::var_os("PUMPKIN_BLESS_WIT").is_some_and(|value| value == "1");
    let root = copy_root();
    let mut stale = Vec::new();
    let mut expected_files = Vec::new();
    for (path, text) in pumpkin_mod::wit::SERVER {
        let relative = path
            .strip_prefix("server/")
            .expect("pumpkin_mod::wit::SERVER paths start with server/");
        let file = root.join(relative);
        expected_files.push(file.clone());
        let body = fs::read_to_string(&file).ok().map(|copy| {
            let copy = normalize(&copy);
            copy.strip_prefix(HEADER)
                .and_then(|rest| rest.strip_prefix('\n'))
                .map(str::to_owned)
        });
        if body.flatten().as_deref() == Some(normalize(text).as_str()) {
            continue;
        }
        if bless {
            fs::create_dir_all(file.parent().expect("a file has a folder")).expect("create folder");
            fs::write(&file, format!("{HEADER}\n{}", normalize(text))).expect("write copy");
        } else {
            stale.push(relative.to_owned());
        }
    }
    let mut on_disk = Vec::new();
    wit_files(&root, &mut on_disk);
    for file in on_disk {
        if expected_files
            .iter()
            .any(|expected| same_file(expected, &file))
        {
            continue;
        }
        if bless {
            fs::remove_file(&file).expect("remove a file pumpkin-mod dropped");
        } else {
            stale.push(file.display().to_string());
        }
    }
    assert!(
        stale.is_empty(),
        "pumpkin-plugin-wit/mod-server differs from pumpkin-mod in {stale:?}; \
         regenerate: PUMPKIN_BLESS_WIT=1 cargo test -p pumpkin-wasm-host-v0_2 mod_server_wit"
    );
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}
