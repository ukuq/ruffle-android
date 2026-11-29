use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=RUFFLE_SELFHOSTED_DIST_DIR");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let dist_dir = env::var_os("RUFFLE_SELFHOSTED_DIST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("../ruffle/web/packages/selfhosted/dist"));

    println!("cargo:rerun-if-changed={}", dist_dir.display());

    if !dist_dir.is_dir() {
        panic!(
            "Ruffle selfhosted dist was not found at {}. Build ../ruffle/web first with \
             `npm ci`, `npm run build --workspace=ruffle-core`, and \
             `npm run build --workspace=ruffle-selfhosted`.",
            dist_dir.display()
        );
    }

    let mut asset_files = collect_runtime_assets(&dist_dir);
    asset_files.sort();

    if !asset_files.iter().any(|name| name == "ruffle.js") {
        panic!(
            "Required Ruffle selfhosted asset is missing: {}",
            dist_dir.join("ruffle.js").display()
        );
    }
    if !asset_files.iter().any(|name| name.ends_with(".wasm")) {
        panic!(
            "Expected at least one Ruffle wasm asset in {}, found none",
            dist_dir.display()
        );
    }

    let mut generated = String::from("const RUFFLE_SELFHOSTED_ASSETS: &[(&str, &[u8])] = &[\n");
    for file_name in &asset_files {
        let full_path = dist_dir.join(file_name);
        println!("cargo:rerun-if-changed={}", full_path.display());
        let route = format!("/seer2/{file_name}");
        let normalized = normalize_path(&full_path);
        generated.push_str(&format!(
            "    ({route:?}, include_bytes!({normalized:?})),\n"
        ));
    }
    generated.push_str("];\n");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let out_file = out_dir.join("ruffle_selfhosted_assets.rs");
    fs::write(&out_file, generated)
        .unwrap_or_else(|err| panic!("Failed to write {}: {err}", out_file.display()));
}

fn collect_runtime_assets(dist_dir: &Path) -> Vec<String> {
    fs::read_dir(dist_dir)
        .unwrap_or_else(|err| panic!("Failed to read {}: {err}", dist_dir.display()))
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let file_type = entry.file_type().ok()?;
            if !file_type.is_file() {
                return None;
            }
            let name = entry.file_name().into_string().ok()?;
            let is_runtime_asset =
                name.ends_with(".js") || name.ends_with(".js.map") || name.ends_with(".wasm");
            is_runtime_asset.then_some(name)
        })
        .collect()
}

fn normalize_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
