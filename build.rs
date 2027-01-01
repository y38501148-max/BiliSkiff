fn main() {
    for file in [
        "packaging/windows.rc",
        "packaging/BiliSkiff.ico",
        "packaging/windows.manifest",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile_for(
            "packaging/windows.rc",
            ["biliskiff-gui", "biliskiff"],
            embed_resource::NONE,
        )
        .manifest_required()
        .expect("Windows resources");
    }
}
