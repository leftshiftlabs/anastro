use fframes::StaticMediaProvider;
use overview_video::{Media, Overview, run};

fn main() -> std::process::ExitCode {
    let media = Media::prepare().expect("media");
    run(&Overview::new(&media), &media, "out/anastro-overview.mp4")
}
