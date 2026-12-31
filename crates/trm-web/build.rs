use std::{
    env, fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

fn main() {
    if let Err(e) = generate() {
        panic!("trm-web build.rs failed: {e}");
    }
}

fn generate() -> io::Result<()> {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_owned()));
    let dist_dir = manifest_dir.join("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let mut files = Vec::new();
    if dist_dir.is_dir() {
        collect_files(&dist_dir, &dist_dir, &mut files)?;
        files.sort_by(|a, b| a.0.cmp(&b.0));
    } else {
        println!(
            "cargo:warning=web/dist not found; embedding fallback HTML (run `npm run build` in web/)"
        );
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_else(|_| ".".to_owned()));
    let dest = out_dir.join("embedded_assets.rs");
    let mut out = fs::File::create(&dest)?;

    writeln!(out, "pub struct EmbeddedAsset {{")?;
    writeln!(out, "    pub route: &'static str,")?;
    writeln!(out, "    pub content_type: &'static str,")?;
    writeln!(out, "    pub immutable: bool,")?;
    writeln!(out, "    pub bytes: &'static [u8],")?;
    writeln!(out, "}}")?;
    writeln!(out, "pub const ASSETS: &[EmbeddedAsset] = &[")?;
    for (route, abs_path) in &files {
        println!("cargo:rerun-if-changed={}", abs_path.display());
        let content_type = mime_for(route);
        let immutable = route.starts_with("/assets/");
        writeln!(
            out,
            "    EmbeddedAsset {{ route: {route:?}, content_type: {content_type:?}, immutable: {immutable}, bytes: include_bytes!({path:?}) }},",
            path = abs_path.to_string_lossy()
        )?;
    }
    writeln!(out, "];")?;
    out.flush()
}

/// Walks `dir` without following symlinks so build artifacts can never escape `web/dist`.
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        if ty.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ty.is_dir() {
            collect_files(root, &path, out)?;
        } else if ty.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let route = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
            out.push((route, path));
        }
    }
    Ok(())
}

fn mime_for(route: &str) -> &'static str {
    if route.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if route.ends_with(".js") || route.ends_with(".mjs") {
        "text/javascript; charset=utf-8"
    } else if route.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if route.ends_with(".webmanifest") || route.ends_with(".json") {
        "application/manifest+json; charset=utf-8"
    } else if route.ends_with(".svg") {
        "image/svg+xml"
    } else if route.ends_with(".png") {
        "image/png"
    } else if route.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}
