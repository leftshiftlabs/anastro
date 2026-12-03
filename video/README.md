# Overview video

A 58-second overview of Anastro, made with [fframes](https://fframes.studio): 1920x1080 at
60 fps with an original soundtrack. Nothing is a screen recording. The app is redrawn from
`web/src` in its dark theme (the shell, the Fleet page, a thread with subagents, the composer,
the approval banner, the phone), over a pixel-art kelp forest in the landing page's palette
(`sites/landing`), dithered like boat.dev's lake.

It is one continuous take. The forest runs under everything: the camera sinks through it after
the title and rises back to the light for the end card, and the scenes dissolve into each other
with a push forward (scale, blur and fade over `HANDOVER` either side of a boundary) instead of
cutting. In order: the title, one cluster for your agents (the Fleet page as workers join),
running it from git (a diff of `anastro.toml`, then `anastroctl cluster apply`), a swarm of 480
agents each on its own machine (the camera pulls back from one thread until it is one window
among hundreds, then dives into one agent as it starts machines of its own and pulls back past
the whole swarm as 3,840 machines burst out), steering them from anywhere (browser, desktop app and an approval answered on
the phone), and the end card.

| file | what |
| --- | --- |
| `src/timing.rs` | every time in the video; the soundtrack reads it too |
| `src/scenes.rs` | the film: handovers and the six scenes |
| `src/ui.rs` | the app's UI, redrawn: icons, windows, sidebar, pages, phone |
| `src/pixel.rs` | the pixel kelp forest |
| `src/lib.rs` | palette, fonts, motion helpers, shared pieces, the render CLI |
| `sound/soundtrack.rs` | the music and interface sounds |
| `build.rs` | writes `media/soundtrack.wav` before the crate compiles |

## Render

Needs macOS (the renderer uses Metal and the encoder VideoToolbox), Rust, and FFmpeg's
libraries (`brew install ffmpeg`).

```sh
./render.sh    # out/anastro-overview.mp4, about 15 s once built
```

To check a moment without rendering everything:

```sh
./target/release/overview frame 27.4s        # one frame, to frames/
./target/release/overview strip -n 30        # contact sheet, strip.png
./target/release/overview strip 32s..40s -n 8   # a closer look at the swarm's dive and burst
```

On macOS 27, `render.sh` links against the 15.2 SDK when it is installed, because proc-macro
dylibs built with the 27 SDK fail to load. Set `SDKROOT` yourself to use another one.

## Sound

`sound/soundtrack.rs` synthesizes everything from oscillators and seeded noise, so there is
nothing to license and the same source always gives the same file. It is 120 BPM in D minor,
one chord a bar, and every scene starts on a bar, written to flow rather than hit: a wide pad
runs under the whole video and glides between chords; a round kick, a rolling legato bass and
a plucked arpeggio pump gently from the cluster on; everything melodic goes through a
ping-pong delay and one shared hall reverb. The swarm filters down and holds on the dominant
while the camera pulls back, then opens into the second drop with a gliding lead. It breaks
down for the dive into one agent, builds with a tone for each machine it starts and a roll
that doubles twice, and bursts into the third drop with a shower of tones; the end card
resolves to D minor. Boundaries get a breath of rising noise instead of an impact. The
interface sounds are soft tones from the key and muted key clicks, placed from the constants in
`src/timing.rs`, so moving a time there moves its sound on the next build. A slow compressor
and a gentle soft clip glue the mix at about -13 LUFS.

fframes 1.2.0's `include_media_dir!` decodes audio to mono, so the `render` command's own
output has a mono soundtrack. `render.sh` swaps the stereo `media/soundtrack.wav` back in with
ffmpeg.

## Fonts

Hanken Grotesk and JetBrains Mono, the landing page's fonts, as static instances of the
Google Fonts variable fonts. Both are under the SIL Open Font License (`licenses/`).
