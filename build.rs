fn main() {
    #[cfg(target_os = "windows")]
    {
        // Delay-load WebView2Loader.dll so LarpManager.exe starts cleanly as a single standalone
        // binary and loads the embedded WebView2Loader.dll from %LOCALAPPDATA%\LarpManager\.
        println!("cargo:rustc-link-arg=-Wl,--delayload=WebView2Loader.dll");
        println!("cargo:rustc-link-lib=delayimp");
    }
    tauri_build::build()
}
