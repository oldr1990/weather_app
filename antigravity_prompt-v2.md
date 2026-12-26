# Antigravity Master Prompt: Zero-Latency USB Monitor System

Copy and paste the prompt below directly into **Google Antigravity** inside an empty project directory (e.g., `ZeroLagUSBDisplay`).

---

## Prompt for Antigravity Agent

Build a minimalist, zero-buffering wired USB monitor system consisting of a **Windows Host** (`host-windows`) and an **Android Client** (`client-android`), specifically optimized for **ASUS ROG Xbox Ally X (AMD Radeon 890M GPU)** and **Samsung Galaxy Tab S9 (SM-X710, 2560x1600 @ 120Hz, Snapdragon 8 Gen 2, USB 3.2)**.

### Core Design Goals
1. **Minimum Input Lag:** Zero frame buffering anywhere in the pipeline. Every frame must be captured, encoded, sent over USB, decoded, and rendered immediately.
2. **Near-Lossless Image Quality:** High-bitrate hardware video encoding (100-150 Mbps H.264 or HEVC, Intra-Refresh / no B-frames) over USB 3.2 so visual quality is indistinguishable from a native wired monitor.
3. **Seamless On-the-Fly Resolution Switching:** Changing display resolution or refresh rate in Windows Settings or inside fullscreen games (e.g., switching between `2560x1600`, `1920x1200`, `1600x1000`, `1280x800` at `60Hz` or `120Hz`) must dynamically reconfigure the capture and encoder pipeline in milliseconds without disconnecting USB or restarting either app.
4. **USB-Only & Zero Bloat:** No Wi-Fi discovery, no settings menus, no compression quality sliders, no audio streaming. Plug in USB cable -> screen appears automatically.

---

### Part 1: Windows Host (`host-windows` in C++20 or Rust)

Create a lightweight command-line/tray executable (`ZeroLagHost.exe`) with the following pipeline:

1. **Automatic ADB USB Tunneling:**
   - Monitor for connected Android devices via `adb` (bundle or invoke `adb.exe` from PATH/local folder).
   - Automatically execute `adb forward tcp:5555 localabstract:usbmirror` upon device connection and keep the tunnel alive.
   - Connect to `127.0.0.1:5555` using a raw TCP socket with `TCP_NODELAY = 1` (Nagle's algorithm disabled) and minimal `SO_SNDBUF` to prevent OS-level packet queueing.

2. **GPU Frame Capture & Dynamic Reinitialization (DXGI Desktop Duplication):**
   - Detect the secondary/virtual monitor (e.g., Virtual Display Driver / MttVDD).
   - Capture frames directly in GPU VRAM using the Windows **DXGI Desktop Duplication API (`IDXGIOutputDuplication`)** with zero CPU memory copies (`AcquireNextFrame` with minimal timeout).
   - **Hot Resolution / Mode Change Handling:** Whenever `AcquireNextFrame` returns `DXGI_ERROR_ACCESS_LOST` or output dimensions/refresh rate change (e.g., user changes resolution in Windows or launches a game at a different resolution), immediately release and recreate `IDXGIOutputDuplication` and reinitialize the hardware encoder to match the new `Width x Height @ RefreshRate`, sending a `0x02` Config/Metadata packet with the new SPS/PPS headers to the Android client.

3. **Hardware Video Encoding (AMD AMF / Windows Media Foundation):**
   - Encode captured DXGI textures directly on the **AMD Radeon 890M** hardware encoder (via **AMD AMF SDK** or hardware-accelerated **Windows Media Foundation `H.264/HEVC` MFT**).
   - Strict low-latency encoder configuration:
     - Usage / Preset: `Ultra Low Latency`
     - B-Frames: `0` (Strict IPPP structure)
     - Rate Control: `CBR` or `CQP` at `120 Mbps` (configurable via CLI flag `--bitrate`, default `120000000`)
     - Output format: Raw **Annex-B NAL units** (`0x00 0x00 0x00 0x01` start codes) with SPS/PPS prepended before every IDR keyframe. No MP4/MKV container overhead.

4. **Framing Protocol (Video & Input):**
   - **Host -> Android Packet:** `[4-byte big-endian payload length][1-byte packet type (0x01 = Video NAL, 0x02 = Config/Metadata)][raw NAL bytes]`
   - **Android -> Host Packet:** `[1-byte packet type (0x10 = Touch/Stylus)][1-byte action (DOWN/MOVE/UP)][1-byte toolType (FINGER/STYLUS)][uint16 pointerId][float32 normX (0.0..1.0)][float32 normY (0.0..1.0)][float32 pressure (0.0..1.0)]`
   - Translate incoming touch/stylus packets immediately into Windows input events mapped dynamically to the current virtual monitor bounds using Windows `SendInput` (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` or Windows Touch Injection API `InitializeTouchInjection` / `InjectTouchInput`).

---

### Part 2: Android Client (`client-android` in Kotlin)

Create a minimal Android application (`ZeroLagDisplay.apk`, minSdk 31 / Android 12+, targetSdk 35) for Samsung Galaxy Tab S9:

1. **Zero-UI Fullscreen Surface & Auto-Scaling:**
   - Single `MainActivity` with no buttons, toolbars, or settings screens.
   - Immediately enters fullscreen `SYSTEM_UI_FLAG_IMMERSIVE_STICKY` / `WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE` hiding status and navigation bars.
   - Sets `WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON` and requests maximum display refresh rate (`120Hz`) via `Surface.setFrameRate(120f, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)`.
   - Uses a hardware-backed **`SurfaceView`** (not `TextureView`, to avoid an extra frame of SurfaceFlinger composition latency) configured with `VIDEO_SCALING_MODE_SCALE_TO_FIT` so any incoming 16:10 resolution (`1280x800`, `1920x1200`, `2560x1600`) fills the 11-inch display cleanly without black bars or distortion, while letterboxing non-16:10 resolutions accurately.

2. **USB Socket Listener:**
   - Runs a high-priority background I/O thread listening on `LocalServerSocket("usbmirror")`.
   - Automatically accepts incoming connections from the Windows host over `adb forward`, resets the decoder cleanly on disconnect, and waits for the next connection without crashing.

3. **Zero-Buffering Hardware Decoder (`MediaCodec`) with Dynamic Reconfiguration:**
   - Initializes hardware `MediaCodec` (`video/avc` or `video/hevc`) bound directly to `surfaceView.holder.surface`.
   - Explicitly sets `MediaFormat.KEY_LOW_LATENCY` to `1` (`"low-latency"` = 1) and `MediaFormat.KEY_PRIORITY` to `0` (realtime priority).
   - **Dynamic Resolution Handling:** When a `0x02` Config/Metadata packet (new SPS/PPS) arrives mid-stream due to a Windows resolution change, flush/reconfigure `MediaCodec` seamlessly without dropping the USB socket connection.
   - Feeds incoming NAL frames directly into `dequeueInputBuffer` and immediately renders output buffers via `releaseOutputBuffer(index, true)` as soon as `dequeueOutputBuffer` returns, dropping stale frames if a newer frame is already queued.

4. **Touch & S Pen Forwarding:**
   - Attaches an `OnTouchListener` to the `SurfaceView`.
   - Captures multi-touch fingers (`MotionEvent.TOOL_TYPE_FINGER`) and Samsung S Pen (`MotionEvent.TOOL_TYPE_STYLUS`, including pressure `event.pressure`), normalizes coordinates `(0.0f..1.0f)` relative to the active video viewport, and writes binary input packets immediately to the socket output stream (`flush()`).

---

### Deliverables Required from Antigravity
1. Complete, compilable source code for both `host-windows` and `client-android`.
2. Build scripts (`CMakeLists.txt` or `Cargo.toml` for Windows; Gradle Kotlin DSL for Android) and a single `build_all.bat` script for Windows.
3. A `README.md` with exact build instructions and command-line flags.
