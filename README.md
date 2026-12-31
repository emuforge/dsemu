<p align="center">
  <img src="assets/logo/dsemu-text.svg" alt="dsemu" width="420">
</p>

A Nintendo DS emulator core in Rust, part of [emuforge](https://emuforge.org).

`docs/status.md` says what works.

## Ways to play

- **Standalone app (`dsemu`):** desktop and mobile builds with `forge-app`'s shared mini-frontend
  in-game pause menu (16 languages matching OS locale automatically, DPI-aware landscape and
  portrait layouts, savestate slot cards with thumbnails, and mouse, keyboard, gamepad, and touch
  navigation).
- **[emuforge frontend](https://emuforge.org/frontend/):** multi-system app for Linux, macOS,
  Windows, Android, and iOS that downloads SHA-256-verified `forge-c` cores on demand and shares
  cartridge saves and savestates with standalone builds.
- **[emuserver](https://emuforge.org/server/):** self-hosted personal game library server with
  browser play, Linux DMA-BUF zero-copy server streaming, cross-device save and savestate sync,
  and pairing with the `emuforge` app.
- **[wasmemu](https://emuforge.org/web/):** embeddable WebAssembly player (`<emuforge-player>`,
  `wasmemu-pack`) serving dsemu's `stable` and `nightly` cores at `wasmemu.emuforge.org` with
  WebGPU/WebGL2 `DS3D` hardware rendering, `forge`'s shared `emuforge-worker.mjs` runtime, and the
  `wasmemu-ui.wasm` overlay.

- **Documentation:** <https://emuforge.org/emulators/dsemu/docs/>
- **What games do on it:** <https://emuforge.org/emulators/dsemu/compatibility/>
- **To help,** with an agent or without, start from the
  [harness](https://github.com/emuforge/harness).

dsemu builds on the work of others, which `ATTRIBUTION.md` credits. You need your
own games. None are here, and please do not ask for any.

GPL-3.0-or-later (`COPYING`).
