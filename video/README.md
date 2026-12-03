# Overview video

A one-minute overview of Anastro, made with [fframes](https://fframes.studio): 1920x1080 at
60 fps with an original soundtrack. Nothing is a screen recording. The scenes redraw the
landing page's kelp-forest look (`sites/landing`) and a thread like the one on it.

In order: the mark and the line, a thread that is steered mid-run and then rolled back,
microVMs, git-ops, the security layers, credentials, scaling out, where to work from, and the
end card.

| file | what |
| --- | --- |
| `src/timing.rs` | every time in the video; the soundtrack reads it too |
| `src/scenes.rs` | the nine scenes |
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
./target/release/overview frame "#1@11.5s"   # scene 1 at 11.5 s, to frames/
./target/release/overview strip -n 30        # contact sheet, strip.png
./target/release/overview timeline           # scenes and the audio track
```

On macOS 27, `render.sh` links against the 15.2 SDK when it is installed, because proc-macro
dylibs built with the 27 SDK fail to load. Set `SDKROOT` yourself to use another one.

## Sound

`sound/soundtrack.rs` synthesizes everything from oscillators and seeded noise, so there is
nothing to license and the same source always gives the same file. It is 96 BPM in D major,
one chord a bar, and every scene starts on a bar. The interface sounds (typing, rows
landing, the rollback, each node applying, ...) are placed from the constants in
`src/timing.rs`, so moving a time there moves its sound on the next build. Levels are `MUSIC`
and `SFX` at the top of the file; the mix sits near -14 LUFS.

## Fonts

Hanken Grotesk and JetBrains Mono, the landing page's fonts, as static instances of the
Google Fonts variable fonts. Both are under the SIL Open Font License (`licenses/`).
