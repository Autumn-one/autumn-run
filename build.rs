fn main() {
    println!("cargo:rerun-if-changed=assets/autumn-run.rc");
    println!("cargo:rerun-if-changed=assets/autumn-run.ico");

    embed_resource::compile_for("assets/autumn-run.rc", ["autumn-run"], embed_resource::NONE)
        .manifest_required()
        .expect("Windows icon resource");
}
