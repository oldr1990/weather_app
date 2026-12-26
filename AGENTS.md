# AGENTS.md — Autonomous Build & Verification Rules for Antigravity

This file defines mandatory engineering constraints, build verification loops, and architecture rules for AI coding agents working inside this workspace.

---

## 1. Project Overview & Target Hardware
- **Goal:** Build a zero-buffering, near-lossless wired USB-only external monitor system.
- **Windows Host (`host-windows/`):** ASUS ROG Xbox Ally X (RC73XA), Windows 11 x64, AMD Radeon 890M GPU (VCN 4.0 hardware encoder).
- **Android Client (`client-android/`):** Samsung Galaxy Tab S9 (SM-X710), Android 12+ (minSdk 31, targetSdk 35), Snapdragon 8 Gen 2, 2560x1600 @ 120Hz, USB 3.2 Gen 1.

---

## 2. Hard Engineering Constraints (DO NOT VIOLATE)
1. **Zero Buffering Policy:**
   - Never add jitter buffers, frame queues, or smoothing delays on either host or client. Optional audio streaming must use raw uncompressed PCM over WASAPI Loopback -> Android `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`) with zero codec lookahead or jitter buffering.
   - Always set `TCP_NODELAY = 1` on TCP sockets.
   - On Android `MediaCodec`, always configure `MediaFormat.KEY_LOW_LATENCY` (`"low-latency"`) = `1` and `MediaFormat.KEY_PRIORITY` = `0`.
   - Always render to `SurfaceView` (never `TextureView` or Jetpack Compose `AndroidView` wrappers that add composition latency).
2. **Hardware Acceleration Only:**
   - Never fall back to CPU software encoding (`libx264`) or CPU pixel format conversions (`libswscale`) on Windows. Keep frames in GPU VRAM via DXGI Desktop Duplication + AMD AMF / Media Foundation Hardware MFT.
   - Encoder must output raw Annex-B NAL units (`00 00 00 01`) with `0` B-frames and SPS/PPS prepended to every IDR frame.
3. **Minimalist UX:**
   - Android app must have zero buttons, menus, or settings screens. Open directly into fullscreen immersive black canvas (`FLAG_KEEP_SCREEN_ON`) and begin rendering immediately when USB data arrives.
   - Windows host must be a single lightweight executable (`ZeroLagHost.exe`) that automatically manages `adb forward tcp:5555 localabstract:usbmirror`.
4. **Protocol Fidelity:**
   - Strictly follow the binary framing protocol defined in `architecture_spec.md` (Big-Endian network byte order, 17-byte touch/S Pen packets).

---

## 3. Workspace Structure
Maintain this exact directory layout:
```text
/
├── AGENTS.md                 # This file
├── antigravity_prompt.md     # Master feature specification
├── architecture_spec.md      # Wire protocol & latency budget
├── build_all.bat             # One-click Windows build script
├── host-windows/             # C++20 (CMake) or Rust (Cargo) Windows host source
└── client-android/           # Kotlin (Gradle Kotlin DSL) Android client source
```

---

## 4. Mandatory Verification & Self-Correction Loop
Before marking any task complete, the agent MUST execute the following verification steps using the terminal:

1. **Environment Check:**
   - Check available toolchains (`cmake`, `cl`/`clang++`/`cargo`, `javac`, `gradle`/`gradlew`, `adb`).
   - If a local SDK path (such as `ANDROID_HOME` or Windows SDK) is missing from PATH, locate it on disk and configure local build properties (`local.properties` for Android) automatically.
2. **Build Windows Host:**
   - Compile `host-windows/` in **Release** mode with zero errors.
   - Verify that `ZeroLagHost.exe` is produced and outputs `--help` cleanly when invoked.
3. **Build Android Client:**
   - Run `./gradlew assembleDebug` (or `gradlew.bat assembleDebug`) inside `client-android/`.
   - Fix all Kotlin compiler, Gradle dependency, or AndroidManifest lint/build errors until `app-debug.apk` is generated cleanly.
4. **Create Unified Build Script:**
   - Generate `build_all.bat` in the root directory that builds both `ZeroLagHost.exe` and `app-debug.apk` and copies both artifacts into a `dist/` folder.
5. **Connected Device Deployment (If USB Device Detected):**
   - Run `adb devices`. If a device (such as `SM-X710`) is attached and authorized, install the APK via `adb install -r dist/app-debug.apk`.
