# Using dsemu

How to start Nintendo DS games, use the touchscreen, controls, and pause menu, configure layouts
and Vulkan / WebGPU / JIT settings, manage saves and savestates, and run dsemu standalone or
across the emuforge ecosystem (emuforge frontend, emuserver, wasmemu, libretro, and `forge-c`).

## Standalone app and the emuforge ecosystem

- **Standalone app (`dsemu`):** runs `.nds` ROMs directly with `forge-app`'s shared mini-frontend
  in-game pause menu, localized into 16 languages matching the OS locale automatically, with
  DPI-aware landscape and portrait layouts, savestate slot cards with thumbnails, and full mouse,
  keyboard, gamepad, and touch navigation.
- **[emuforge frontend](https://emuforge.org/frontend/):** multi-system app for Linux, macOS,
  Windows, Android, and iOS that downloads SHA-256-verified `forge-c` cores on demand and shares
  cartridge saves and savestates with standalone builds.
- **[emuserver](https://emuforge.org/server/):** self-hosted personal game library server with
  browser play, Linux DMA-BUF zero-copy server streaming (3-slot async ring), cross-device save
  and savestate sync, and pairing with the `emuforge` app.
- **[wasmemu](https://emuforge.org/web/):** embeddable WebAssembly player (`<emuforge-player>`,
  `wasmemu-pack`) serving dsemu's `stable` and `nightly` cores at `wasmemu.emuforge.org` with
  WebGPU/WebGL2 `DS3D` hardware rendering, `forge`'s shared `emuforge-worker.mjs` runtime, and the
  `wasmemu-ui.wasm` overlay.

## Starting a game

dsemu opens Nintendo DS ROM images in `.nds` format (directly or inside a `.zip` archive). No
Nintendo BIOS or firmware files are required: dsemu boots directly using built-in FreeBIOS and
generated SPI firmware.

- **Graphical picker:** launch `dsemu` with no arguments (from a desktop menu, Finder/Dock on
  macOS, or the app icon on Android/iOS) to open the system file picker.
- **Command line:**

```sh
dsemu path/to/game.nds [options]
```

Common command-line options (shared across `forge-app` emulators):

| Option | Effect |
|---|---|
| `--data-dir DIR` | Override the data folder (saves, savestates, screenshots, settings, controls) |
| `--fullscreen` | Start in fullscreen and save the setting |
| `--volume N` | Set output volume (`0` to `100`) |
| `--state N\|FILE` | Boot directly from savestate slot `0`..`9` or a `.state` file |
| `--log LEVEL` | Log verbosity (`off`, `error`, `warn`, `info`, `debug`, `trace`) |
| `--frames N` | Exit after `N` frames (useful for automated runs) |
| `--screenshot-at N` | Capture a screenshot at frame `N` |
| `--screenshot-dir DIR` | Override screenshot output directory |
| `--install-desktop` | Install the Linux desktop entry and icon |
| `--install-libretro DIR` | Copy `libdsemu_libretro` and `.info` into a libretro cores folder |
| `--version`, `--help` | Print build version/commit or command-line help |

## Controls and touchscreen

### Emulator hotkeys

| Key / Input | Action |
|---|---|
| `F1`, `Escape`, or gamepad Guide button | Open or close the menu (pauses the game) |
| `F2` / `F4` | Save / load state in the current slot |
| `F6` / `F7` | Previous / next savestate slot (`0` to `9`) |
| `Tab` (held) | Fast forward |
| `F11`, `Alt+Enter`, or double-click | Toggle fullscreen |
| `F12` | Save a screenshot |

### Default Nintendo DS bindings

Every button can be rebound from the menu's **Controls** page and saved to `controls.txt` (delete
`controls.txt` to restore defaults).

| Gamepad (by position) | Keyboard | Nintendo DS input |
|---|---|---|
| D-pad or left stick | Arrow keys or `W A S D` | D-pad |
| East / South / North / West | `X` / `Z` / `V` / `C` | A / B / X / Y |
| Left / Right shoulder (`L1` / `R1`) | `1` / `2` | L / R |
| Start / Select | `Enter` / `Backspace` | Start / Select |
| Left trigger (`L2`) | `Q` | Blow Mic (injects deterministic white noise on TSC channel `0x60`) |
| Right trigger (`R2`) | `E` | Swap Screens (quick toggle) |
| Unbound by default | Unbound by default | Lid close (bindable in Controls) |

- **Touchscreen:** Click and drag with the mouse (or touch on mobile) over the bottom screen.
  Pointer coordinates automatically track every screen layout (including both the large and small
  panes in Hybrid layouts), screen gap, swap state, and rotation (`0`, `90`, `180`, `270` degrees).

## Settings

The menu contains shared `forge-app` settings (Fullscreen, Aspect, Integer scaling, VSync, Show
FPS, Volume) plus the Nintendo DS settings below (defined in `apps/dsemu/src/lib.rs` and saved
in `settings.txt`):

| Setting | Values (default first unless noted) | Scope / Applies |
|---|---|---|
| Screen layout | `Vertical`, `Horizontal`, `Hybrid (Top)`, `Hybrid (Bottom)`, `Top only`, `Bottom only` | Global, immediately |
| Screen rotation | `0°`, `90° CW`, `180°`, `270° CW` | Per-game, immediately |
| Swap screens | `Off` / `On` | Per-game, immediately |
| Screen gap | `None` (0 px), `Small (8 px)`, `Medium (24 px)`, `Large (48 px)` | Global, immediately |
| Render scale | `1x (256x192)`, `2x (512x384)` (default), `3x`, `4x`, `6x`, `8x (2048x1536)` | Global, immediately (applies when Vulkan or browser WebGPU/WebGL2 GPU is active) |
| Anti-aliasing | `Off`, `FXAA` | Global, immediately (Vulkan or WebGPU/WebGL2 GPU) |
| Texture filtering | `Nearest`, `Bilinear`, `Anisotropic 4x`, `Anisotropic 16x` | Global, immediately (Vulkan or WebGPU/WebGL2 GPU) |
| System language | `English`, `Japanese`, `French`, `German`, `Italian`, `Spanish` | Global, on reset |
| Favorite color | 16 DS firmware profile colors (`Gray` through `Magenta`) | Global, on reset |
| GPU | `Automatic` (best hardware Vulkan GPU, CPU software fallback), `Software (CPU)`, or specific Vulkan device | Global, on reset (native only) |
| CPU | `Automatic` (Cranelift JIT on native, interpreter on Wasm), `JIT (Fast)`, `Interpreter (Exact)` | Global, on reset |

In standalone mode, the Seiko S-35180A RTC is seeded from host local wall-clock time on game load
and reset.

## Saves, savestates, and data directory

Default data directory: `~/.local/share/dsemu` on Linux,
`~/Library/Application Support/dsemu` on macOS, `%APPDATA%\dsemu` on Windows, and app-private
storage on Android/iOS. Use `--data-dir` to override.

- **Cartridge saves:** EEPROM (512 B, 8 KiB, 64 KiB, 128 KiB), Flash (256 KiB, 512 KiB, 1 MiB),
  and FRAM (including infrared passthrough carts) are identified by the 4-byte ROM game code and
  saved automatically whenever modified.
- **Savestates:** Ten slots per game (`slot0`..`slot9`) with thumbnails. States are serialized
  deterministically across 15 versioned `forge-state` sections and work seamlessly across Vulkan,
  software, JIT, and interpreter backends ([Savestates](savestates.md)).

## Libretro, `forge-c`, and WebAssembly

- **Libretro (`dsemu-libretro`):** Install into RetroArch or another libretro front end with:
  ```sh
  dsemu --install-libretro ~/.config/retroarch/cores
  ```
- **`forge-c` ABI:** The same dynamic library (`dsemu_libretro`) exports the `emuforge_*` v0.7 C
  API with embedded Nintendo DS controller SVG/layout assets and ROM header identification
  (title, serial, region, revision). The [emuforge frontend](https://emuforge.org/frontend/) and
  [emuserver](https://emuforge.org/server/) load this core directly and share cartridge saves and
  savestates with standalone builds.
- **WebAssembly (`dsemu-wasm`):** Published as `<prefix>-wasm32.zip` (`dsemu.wasm`, `dsemu.json`,
  `emuforge-wasm.mjs`, `emuforge-wasm.d.ts`, `emuforge-gpu.mjs`, `emuforge-gpu.d.ts`,
  `emuforge-worker.mjs`, `dsemu-gpu.mjs`) with zero host imports, running the safe-Rust
  interpreter with `DS3D` WebGPU / WebGL2 hardware 3D upscaling (1x..8x, texture filtering, FXAA,
  dual-screen layouts) and CPU software fallback. Served on `stable` and `nightly` channels at
  `wasmemu.emuforge.org` for [wasmemu](https://emuforge.org/web/) (`<emuforge-player>` and
  `wasmemu-pack`) alongside the `wasmemu-ui.wasm` overlay.

## Platform notes

- **Linux (x86-64 and arm64, glibc 2.28+ and musl):** AppImage and `.tar.gz` bundles; Vulkan
  renderer with zero-copy Unix FD sharing to OpenGL when supported, falling back cleanly to CPU
  software rendering if no Vulkan GPU is available.
- **macOS (Apple silicon, macOS 12+):** Unzip `dsemu.app`. Bundles MoltenVK in
  `Contents/Frameworks` so hardware Vulkan-on-Metal 3D rendering works without extra installs.
  Signed ad hoc and not notarized; allow once in System Settings > Privacy & Security.
- **iOS (arm64):** Sideload the unsigned/ad-hoc `.ipa` (bundles `MoltenVK.framework`) or embed
  `dsemu_core.framework`.
- **Windows (x86-64):** Portable `.zip` with static MSVC CRT. Requires a Vulkan 1.1+ driver for
  hardware 3D scaling (falls back automatically to CPU software rendering otherwise).
- **Android (arm64):** Install the signed `.apk`; games are opened via the system document picker.
