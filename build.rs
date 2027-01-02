// Embed the Windows icons and version. The macOS app bundle includes assets/larplayer.icns via
// scripts/bundle-macos.sh.
fn main() {
    println!("cargo:rerun-if-changed=assets/larplayer.rc");
    for icon in ["larplayer", "larplayer-aero", "larplayer-xrb", "larplayer-mono", "larplayer-stereo98"] {
        println!("cargo:rerun-if-changed=assets/{icon}.ico");
    }
    let version = env!("CARGO_PKG_VERSION");
    let numbers = version.replace('.', ",");
    embed_resource::compile("assets/larplayer.rc", [
        format!("VERSION_TEXT=\"{version}\""),
        format!("VERSION_NUMBERS={numbers},0"),
    ])
        .manifest_optional()
        .expect("couldn't build the icon into the executable");
}
