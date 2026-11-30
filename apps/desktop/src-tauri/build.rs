use tauri_build::{Attributes, WindowsAttributes};

fn main() {
    // Tauri's own app manifest reaches the app alone, but the tests need it too: without version 6
    // of the common controls they don't start. So the linker puts the same one into both.
    let windows = WindowsAttributes::new_without_app_manifest();
    tauri_build::try_build(Attributes::new().windows_attributes(windows)).expect("tauri-build");
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
