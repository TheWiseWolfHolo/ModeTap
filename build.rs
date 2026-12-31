fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=assets/icons/default-app.ico");
    println!("cargo:rerun-if-changed=assets/icons/default-app-paused.ico");

    embed_resource::compile("assets/app.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("failed to compile Windows resource file assets/app.rc");
}
