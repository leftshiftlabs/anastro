//! Writes `media/soundtrack.wav` before the crate compiles, because `include_media_dir!`
//! embeds whatever is in `media/`. The soundtrack is synthesized by `sound/soundtrack.rs`
//! from the times in `src/timing.rs`.
use std::{fs, path::Path};

#[path = "src/timing.rs"]
mod timing;
#[path = "sound/soundtrack.rs"]
mod soundtrack;

fn main() {
    for file in ["build.rs", "src/timing.rs", "sound/soundtrack.rs"] {
        println!("cargo:rerun-if-changed={file}");
    }
    // Only touch the file when it changes, so an unchanged soundtrack doesn't rebuild the crate.
    let wav = soundtrack::wav();
    let path = Path::new("media").join("soundtrack.wav");
    if fs::read(&path).ok().as_deref() != Some(&wav[..]) {
        fs::write(&path, wav).expect("write media/soundtrack.wav");
    }
}
