// Embeds assets/app.ico + app.manifest + VERSIONINFO (resource ID 1) and
// stages gtavimap_route.asi into OUT_DIR when GTAVIMAP_ROUTE_ASI is provided.
use std::path::PathBuf;

fn main() {
    embed_resource::compile("app.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();

    println!("cargo:rerun-if-env-changed=GTAVIMAP_ROUTE_ASI");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let dst = out_dir.join("gtavimap_route.asi");
    if let Some(src) = std::env::var_os("GTAVIMAP_ROUTE_ASI") {
        let src_path = PathBuf::from(src);
        println!("cargo:rerun-if-changed={}", src_path.display());
        let bytes = std::fs::read(&src_path)
            .unwrap_or_else(|e| panic!("failed to read GTAVIMAP_ROUTE_ASI ({}): {e}", src_path.display()));
        assert!(!bytes.is_empty(), "GTAVIMAP_ROUTE_ASI is empty");
        std::fs::write(&dst, bytes).expect("stage gtavimap_route.asi");
    } else {
        // Plain `cargo test` without prebuilding the DLL embeds an empty slice.
        std::fs::write(&dst, &[]).expect("write empty placeholder gtavimap_route.asi");
    }
}
