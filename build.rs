//! Embeds the Windows icon resource into the binary

fn main() {
    println!("cargo:rerun-if-changed=assets/discover.ico");
    println!("cargo:rerun-if-changed=assets/discover.rc");
    if let Err(error) =
        embed_resource::compile("assets/discover.rc", embed_resource::NONE).manifest_optional()
    {
        panic!("failed to embed Windows resources: {error:?}");
    }
}
