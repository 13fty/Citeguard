//! Optional compile-time embedding of `web/dist` into the standalone `ratm` binary.
//!
//! If `web/dist/index.html` exists at compile time, all files under `web/dist` are embedded
//! as a fallback when no runtime disk `web/dist` directory is present. If `web/dist` has not
//! been built yet, an empty table is generated so `cargo test` always succeeds cleanly.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel_posix, path));
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let web_dist = manifest_dir.join("../../web/dist");
    println!("cargo:rerun-if-changed={}", web_dist.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out_dir.join("embedded_web.rs");

    let mut files = Vec::new();
    if web_dist.join("index.html").is_file() {
        collect_files(&web_dist, &web_dist, &mut files);
    }

    let mut generated = String::from("pub static EMBEDDED_WEB_ASSETS: &[(&str, &[u8])] = &[\n");
    for (rel_posix, abs_path) in files {
        let canon = abs_path.canonicalize().unwrap_or(abs_path);
        println!("cargo:rerun-if-changed={}", canon.display());
        generated.push_str(&format!(
            "    ({rel_posix:?}, include_bytes!({:?})),\n",
            canon.to_string_lossy()
        ));
    }
    generated.push_str("];\n");
    fs::write(&dest, generated).expect("write embedded_web.rs");
}
