#!/bin/sh
# Builds the overview and renders out/anastro-overview.mp4 (40 s, 1920x1080 at 60 fps).
set -eu
cd "$(dirname "$0")"

# Linked against the macOS 27 SDK, the proc-macro dylibs fframes' include_media_dir! needs fail
# to load ("mis-aligned LINKEDIT string pool"). Use an older SDK when there is one.
old_sdk=/Library/Developer/CommandLineTools/SDKs/MacOSX15.2.sdk
if [ -z "${SDKROOT:-}" ] && [ -d "$old_sdk" ]; then
  export SDKROOT="$old_sdk"
fi
# bindgen (for fframes' FFmpeg bindings) needs a clang that targets this Mac.
export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS:---target=$(uname -m)-apple-macosx}"

cargo build --release
mkdir -p out
"${CARGO_TARGET_DIR:-target}/release/overview" render -o out/render.mp4
# fframes' include_media_dir! decodes audio to mono, so put the stereo soundtrack back in.
ffmpeg -y -loglevel error -i out/render.mp4 -i media/soundtrack.wav -map 0:v -map 1:a \
  -c:v copy -c:a aac -b:a 256k -shortest out/anastro-overview.mp4
rm out/render.mp4
echo "Wrote out/anastro-overview.mp4"
