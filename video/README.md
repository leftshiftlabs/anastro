# Overview video

A 40-second overview of Anastro, made with [fframes](https://fframes.studio): 1920x1080 at
60 fps with an original soundtrack. Nothing is a screen recording. The scenes are drawn in the
landing page's kelp-forest look (`sites/landing`).

In order: the title drop, one cluster for your agents, running it from git, a swarm of 512
agents each in its own microVM (the camera pulls back from one thread as it fans out), steering
them from anywhere, and the end card.

| file | what |
| --- | --- |
| `src/timing.rs` | every time in the video; the soundtrack reads it too |
| `src/scenes.rs` | the six scenes |
| `src/lib.rs` | palette, fonts, motion helpers, shared pieces, the render CLI |
| `sound/soundtrack.rs` | the music and interface sounds |
| `build.rs` | writes `media/soundtrack.wav` before the crate compiles |

## Render

Needs macOS (the renderer uses Metal and the encoder VideoToolbox), Rust, and FFmpeg's
libraries (`brew install ffmpeg`).

```sh
./render.sh    # out/anastro-overview.mp4, about 10 s once built
```

To check a moment without rendering everything:

```sh
./target/release/overview frame "#3@3s"      # the swarm scene at 3 s, to frames/
./target/release/overview strip -n 30        # contact sheet, strip.png
./target/release/overview timeline           # scenes and the audio track
```

On macOS 27, `render.sh` links against the 15.2 SDK when it is installed, because proc-macro
dylibs built with the 27 SDK fail to load. Set `SDKROOT` yourself to use another one.

## Sound

`sound/soundtrack.rs` synthesizes everything from oscillators and seeded noise, so there is
nothing to license and the same source always gives the same file. It is 120 BPM in D minor,
one chord a bar, and every scene starts on a bar. A bar of build drops into a braam and an
impact; a four-on-the-floor kick drives a distorted bass that ducks under it; the swarm breaks
down while the camera pulls back and drops again with a lead; the end card is the last braam.
The interface sounds (nodes slamming in, typing, each node applying, the swarm spreading, ...)
are placed from the constants in `src/timing.rs`, so moving a time there moves its sound on
the next build. Levels are `MUSIC`, `DRUMS` and `SFX` at the top of the file; the mix sits
near -11 LUFS.

fframes 1.2.0's `include_media_dir!` decodes audio to mono, so the `render` command's own
output has a mono soundtrack. `render.sh` swaps the stereo `media/soundtrack.wav` back in with
ffmpeg.

## Fonts

Hanken Grotesk and JetBrains Mono, the landing page's fonts, as static instances of the
Google Fonts variable fonts. Both are under the SIL Open Font License (`licenses/`).
