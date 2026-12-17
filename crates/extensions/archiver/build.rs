//! Keeps the bundled macOS extension library's install name relocatable.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // A loaded dylib must not retain its Cargo build-directory path as its install name:
        // release verification rejects unbundled dependency paths, and the app bundle moves it
        // to Contents/Resources/Extensions.
        println!(
            "cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libarkex_plugin_archiver.dylib"
        );
    }
}
