//! Index the management client's public assets when Cargo builds the native service.
use sha2::{Digest, Sha256};
use std::io::Read;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

fn collect(root: &Path, dir: &Path, assets: &mut Vec<(String, &'static str)>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(root, &path, assets)?;
        } else if kind.is_file() {
            let mime = match path.extension().and_then(|v| v.to_str()) {
                Some("html") => "text/html; charset=utf-8",
                Some("js") => "text/javascript",
                Some("css") => "text/css",
                Some("svg") => "image/svg+xml",
                Some("webp") => "image/webp",
                _ => continue,
            };
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .expect("UTF-8 asset path");
            assets.push((name.replace('\\', "/"), mime));
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let root = Path::new("content/manager");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut assets = Vec::new();
    collect(root, root, &mut assets)?;
    assets.sort_unstable();
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo OUT_DIR"));
    let mut table = String::from("match path {\n");
    for (name, mime) in assets {
        let bytes = fs::read(root.join(&name))?;
        let file = format!("/content/manager/{name}");
        asset(&mut table, &format!("/admin/{name}"), mime, "CARGO_MANIFEST_DIR", &file, &bytes);
    }
    // Recruitment images arrive as one art pack. Extract once at build time so
    // opening the first card cannot block the operator or game schedulers.
    let pack = fs::File::open(root.join("gacha-cards.zip"))?;
    let mut archive = zip::ZipArchive::new(pack)?;
    let art = output.join("recruit-art");
    fs::create_dir_all(&art)?;
    for i in 0..archive.len() {
        let mut item = archive.by_index(i)?;
        let Some(id) = item.name().strip_suffix(".webp").and_then(|id| id.parse::<u32>().ok()) else {continue};
        let name = format!("{id}.webp");
        let mut bytes = Vec::new();
        item.read_to_end(&mut bytes)?;
        fs::write(art.join(&name), &bytes)?;
        asset(&mut table, &format!("/admin/recruit-art/{name}"), "image/webp", "OUT_DIR", &format!("/recruit-art/{name}"), &bytes);
    }
    table.push_str("_ => None,\n}\n");
    fs::write(output.join("manager_assets.rs"), table)
}

fn asset(table: &mut String, url: &str, mime: &str, directory: &str, file: &str, bytes: &[u8]) {
    let tag = format!("\"{:x}\"", Sha256::digest(bytes));
    table.push_str(&format!("{url:?} => Some(({mime:?}, include_bytes!(concat!(env!({directory:?}), {file:?})).as_slice(), {tag:?})),\n"));
}
