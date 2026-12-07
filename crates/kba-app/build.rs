fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile(
            "assets/kba.rc",
            embed_resource::ParamsIncludeDirs(["assets"]),
        )
        .manifest_optional()
        .expect("failed to embed the K吧 icon resource");
    }

    println!("cargo:rerun-if-changed=assets/kba.rc");
    println!("cargo:rerun-if-changed=assets/kba.ico");
}
