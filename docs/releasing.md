# Releasing

What the repository's workflows build, and where it ends up.

## Pre-releases and stable releases

A push to `main` runs checks and release builds (`ci.yml`), which delegate to `emuforge/forge`'s
shared `emulator.yml` and `emulator-release.yml` workflows. When every job passes, it publishes a
GitHub pre-release named by the commit's short hash (prefix `dsemu-<commit>`). Pushing a version
tag (such as `0.1.0` or `v0.1.0`) publishes a stable release with clean filenames (prefix
`dsemu`).

Release notes come from the annotated tag message (populated from [Releases](releases.md) by
`./harness release`), or the commit message for a pre-release, followed by the CI report.
Published files (with `<prefix>` = `dsemu-<commit>` on `main` or `dsemu` on a stable tag):

| File | What |
|---|---|
| `<prefix>-x86_64-linux-glibc.AppImage`, `.tar.gz` | standalone Linux x86-64 app (glibc 2.28+) |
| `<prefix>-x86_64-linux-lab.tar.gz` | compatibility lab for Linux x86-64 (glibc 2.28+) |
| `<prefix>-x86_64-linux-libretro.zip` | libretro and `forge-c` core (`dsemu_libretro.so` + `.info`) for Linux x86-64 glibc |
| `<prefix>-aarch64-linux-glibc.AppImage`, `.tar.gz` | standalone Linux arm64 app (glibc 2.28+) |
| `<prefix>-aarch64-linux-lab.tar.gz` | compatibility lab for Linux arm64 (glibc 2.28+) |
| `<prefix>-aarch64-linux-libretro.zip` | libretro and `forge-c` core for Linux arm64 glibc |
| `<prefix>-x86_64-linux-musl.AppImage`, `.tar.gz` | standalone Linux x86-64 app (musl / Alpine) |
| `<prefix>-x86_64-linux-musl-lab.tar.gz` | compatibility lab for Linux x86-64 (musl) |
| `<prefix>-x86_64-linux-musl-libretro.zip` | libretro and `forge-c` core for Linux x86-64 musl |
| `<prefix>-aarch64-linux-musl.AppImage`, `.tar.gz` | standalone Linux arm64 app (musl / Alpine) |
| `<prefix>-aarch64-linux-musl-lab.tar.gz` | compatibility lab for Linux arm64 (musl) |
| `<prefix>-aarch64-linux-musl-libretro.zip` | libretro and `forge-c` core for Linux arm64 musl |
| `<prefix>-arm64-macos.zip` | macOS Apple silicon app (`dsemu.app`, macOS 12+) with bundled MoltenVK |
| `<prefix>-arm64-macos-libretro.zip` | macOS arm64 libretro and `forge-c` core (`dsemu_libretro.dylib` + `.info`) |
| `<prefix>-arm64-ios.ipa` | unsigned/ad-hoc iOS arm64 app with bundled `MoltenVK.framework` for sideloading |
| `<prefix>-arm64-ios-core.zip` | iOS arm64 core framework (`dsemu_core.framework`) |
| `<prefix>-x86_64-windows.zip` | portable Windows x86-64 app (`dsemu.exe` with static MSVC CRT) |
| `<prefix>-x86_64-windows-libretro.zip` | Windows x86-64 libretro and `forge-c` core (`dsemu_libretro.dll` + `.info`) |
| `<prefix>-arm64-android.apk` | Android arm64 app |
| `<prefix>-arm64-android-libretro.zip` | Android arm64 libretro and `forge-c` core (`dsemu_libretro_android.so` + `.info`) |
| `<prefix>-wasm32.zip` | WebAssembly core (`dsemu.wasm`, `dsemu.json`, `emuforge-wasm.mjs`, `emuforge-wasm.d.ts`, `emuforge-gpu.mjs`, `emuforge-gpu.d.ts`, `emuforge-worker.mjs`, `dsemu-gpu.mjs`) |
| `SHA256SUMS` | SHA-256 checksums of the published files above |
| `ci-report.json` | per-job CI results and timings (added after publish; not in `SHA256SUMS`) |

Every published artifact carries a GitHub build provenance attestation:

```sh
gh attestation verify <file> --repo emuforge/dsemu --signer-repo emuforge/forge
```

`dsemu --version` prints the commit or release version a binary was built from.

## Local release builds

All release scripts live in a sibling `../forge/release/` checkout:

```sh
# Linux glibc (x86-64 or arm64 host; requires Docker or CONTAINER_ENGINE=podman)
../forge/release/build-linux.sh .
../forge/release/check-linux.sh dsemu target/release-linux/dist "$(git rev-parse --short=7 HEAD)-local"

# Linux musl / Alpine
LIBC=musl ../forge/release/build-linux.sh .
LIBC=musl ../forge/release/check-linux.sh dsemu target/release-linux-musl/dist "$(git rev-parse --short=7 HEAD)-local"

# macOS arm64 with Homebrew MoltenVK (on an Apple silicon Mac)
ARCHS=arm64 MOLTENVK=brew ../forge/release/build-macos.sh .

# iOS arm64 with Khronos MoltenVK.framework (on a Mac)
../forge/release/fetch-ios-moltenvk.sh /tmp/moltenvk-ios
IOS_MOLTENVK=/tmp/moltenvk-ios/MoltenVK.framework IOS_MOLTENVK_LICENSE=/tmp/moltenvk-ios/LICENSE ../forge/release/build-ios.sh .

# Windows x86-64 (on Windows with MSVC toolchain)
../forge/release/build-windows.sh .

# Android arm64 (with Android SDK/NDK and cargo-ndk)
../forge/release/build-android.sh .

# WebAssembly (with wasm32-unknown-unknown target and optional wasm-opt)
../forge/release/build-wasm.sh .
```

macOS packages are signed ad hoc and not notarized; allow once in System Settings > Privacy &
Security. iOS `.ipa` bundles are unsigned/ad-hoc for sideloading.

## Workflows

| Workflow | Runs on | Does |
|---|---|---|
| `ci.yml` | pull requests, pushes to `main`, version tags | calls `emuforge/forge`'s `emulator.yml` (format, clippy, tests, bins, docs check, cargo-deny) and `emulator-release.yml` (Linux x86-64/arm64 glibc + musl, macOS arm64 with MoltenVK, iOS arm64 with MoltenVK, Windows x86-64, Android arm64, WebAssembly, and GitHub release publishing) |
| `report.yml` | completion of `ci.yml` | calls `emuforge/forge`'s `build-report.yml`: attaches `ci-report.json`, posts a Discord build report, and dispatches refreshes of `hub`, `wasmemu` (`stable` and `nightly` cores at `wasmemu.emuforge.org`), and `emuforge.org` |

Published `forge-c` core zips are indexed for on-demand, SHA-256-verified download by the
[emuforge frontend](https://emuforge.org/frontend/) and [emuserver](https://emuforge.org/server/),
and the WebAssembly bundle is deployed to [wasmemu](https://emuforge.org/web/) (`wasmemu.emuforge.org`)
alongside `forge`'s shared `emuforge-worker.mjs` runtime and `wasmemu-ui.wasm` overlay.
