# Third-party notices

The UI's look, tokens and several components (`src/components/ui/*`, the chat
timeline, composer and right panel: its tabs, diff, file browser, terminal and
pull request tabs;
the Ghostty browser adapter in `src/terminal/ghostty/` and its build scripts;
the command palette, thread find, model and traits pickers, context window
meter, thread notifications, plan cards and task lists)
are adapted from T3 Code (https://github.com/pingdotgg/t3code), under the MIT
License:

MIT License

Copyright (c) 2026 T3 Tools Inc.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

`src/lib/vendor/qrcodegen.ts`, which draws the QR code that connects a phone,
is Project Nayuki's QR Code generator library
(https://www.nayuki.io/page/qr-code-generator-library), unchanged but for an
export at its end, under the MIT License:

Copyright (c) Project Nayuki.

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

- The above copyright notice and this permission notice shall be included in
  all copies or substantial portions of the Software.
- The Software is provided "as is", without warranty of any kind, express or
  implied, including but not limited to the warranties of merchantability,
  fitness for a particular purpose and noninfringement. In no event shall the
  authors or copyright holders be liable for any claim, damages or other
  liability, whether in an action of contract, tort or otherwise, arising from,
  out of or in connection with the Software or the use or other dealings in the
  Software.

`src/terminal/ghostty/vendor/ghostty-vt.wasm` is Ghostty, pinned by the
accompanying `VERSION`, under the MIT license in `vendor/LICENSE`.
The bundled Symbols Nerd Font Mono is under the MIT license in
`src/terminal/ghostty/fonts/LICENSE`. These license files are also included in
the built UI alongside the WASM and font assets.

`public/devtools/<version>/` is Chrome's DevTools frontend
(https://chromium.googlesource.com/devtools/devtools-frontend), as the headless
shell of that Chrome version serves it, written there by
`scripts/vendor-devtools-frontend.mjs` with a host script of our own
(`anastro-host.js`, from `scripts/devtools-host.js`). It is under a BSD-style license, and the code it
bundles (Lighthouse, CodeMirror, Puppeteer, Lit, acorn and others) under the
licenses in `public/devtools/licenses/`, which are also included in the built
UI.
