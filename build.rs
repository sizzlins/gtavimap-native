// Embeds assets/app.ico + app.manifest + VERSIONINFO (resource ID 1).
fn main() {
    embed_resource::compile("app.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
