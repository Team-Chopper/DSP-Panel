//! Embeds the web client (crates/dsp-web/dist) for the standalone mode: the
//! app is a single file that also runs without installing.

use std::path::{Path, PathBuf};

fn main() {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/dsp-web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    let mut files = Vec::new();
    collect(&dist, &dist, &mut files);
    assert!(
        files.iter().any(|(name, _)| name == "index.html"),
        "Web client not found in {}: build it first (cd crates/dsp-web; trunk build --release)",
        dist.display()
    );
    let mut code = String::from("pub static WEB_CLIENT: &[(&str, &[u8])] = &[\n");
    for (name, path) in files {
        code += &format!("    ({name:?}, include_bytes!({path:?})),\n");
    }
    code += "];\n";
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("web_client.rs");
    std::fs::write(out, code).unwrap();
    tauri_build::build();
}

/// (path relative to `root` with `/`, absolute path) of every file below `dir`.
fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue; // .trunk-lock
        }
        if path.is_dir() {
            collect(root, &path, files);
        } else {
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            files.push((name, path));
        }
    }
}
