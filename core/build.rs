//! Builds the video into `oled video` when the `video` feature is on and
//! `assets/badapple.bin` (made by `tools/badapple.py`, not in git) exists.

use std::path::Path;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(video_data)");
    // The folder is in git, so it always exists: adding the file changes it.
    println!("cargo::rerun-if-changed=assets");
    let video = Path::new("assets/badapple.bin");
    if video.exists() {
        println!("cargo::rerun-if-changed=assets/badapple.bin");
        if std::env::var_os("CARGO_FEATURE_VIDEO").is_some() {
            println!("cargo::rustc-cfg=video_data");
        }
    }
}
