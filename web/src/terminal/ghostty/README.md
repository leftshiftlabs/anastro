# Ghostty browser adapter

Adapted from T3 Code under the MIT license in `LICENSE`. `core.ts` wraps the
official `libghostty-vt` C ABI, `renderer.ts` draws Canvas 2D frames, and
`surface.ts` handles browser input, selection, scrolling, and sizing.
Anastro's WebSocket and session lifecycle remain in `components/terminal.tsx`.

`vendor/VERSION` pins Ghostty. The checked-in WASM and Nerd Font work offline
and are bundled by Vite; normal builds need no Zig installation. To rebuild
both WASM files, run `pnpm --filter @anastro/web build:ghostty-wasm`. The script
fetches the pinned Ghostty source and Zig 0.15.2, or accepts `GHOSTTY_SOURCE_DIR`
and `GHOSTTY_ZIG` overrides. Keep the pin and artifacts together when updating.

`runtimeAbi.test.ts` checks the embedded revision and terminal reply callback.
`core.test.ts` exercises the actual WASM, including split UTF-8 output and VT
queries. The callback trampoline's `t3_write_pty` import retains the upstream
ABI name. Licenses for Ghostty and the bundled font live beside their assets
and ship under `dist/licenses/`.
