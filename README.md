# PixelAlexMonitor

A minimalist, zero-buffering wired USB 3.2 external monitor system for **Windows** (`PixelAlexMonitorHost.exe`) and **Android 12+** (`PixelAlexMonitor.apk`).

Built and tuned for **ASUS ROG Xbox Ally X (AMD Radeon 890M, VCN 4.0)**, **NVIDIA RTX desktop GPUs (NVENC)**, and **Samsung Galaxy Tab S9 (SM-X710, 2560×1600 @ 120 Hz, Snapdragon 8 Gen 2, USB 3.2)** — works on any Windows 10/11 PC with a hardware GPU encoder and any Android 12+ device.

---

## Features

- **Zero-Buffering Low-Latency Pipeline (< 15 ms target):** `TCP_NODELAY = 1`, minimal `SO_SNDBUF`, `MediaFormat.KEY_LOW_LATENCY = 1`, `KEY_PRIORITY = 0`, hardware-backed `SurfaceView` direct overlay, and stale-frame dropping.
- **100% GPU Hardware Encoding:** Zero-copy DXGI Desktop Duplication in VRAM → D3D11 GPU shader hardware cursor compositor → `ID3D11VideoProcessor` (`BGRA → NV12`) → Windows Media Foundation Hardware MFT (**AMD VCN**, **NVIDIA NVENC**, or **Intel QSV**). Raw Annex-B H.264/HEVC with `0` B-frames and up to `150 Mbps` over USB 3.2.
- **Seamless On-the-Fly Resolution & Refresh Switching:** Change display resolution or refresh rate in Windows Settings or inside fullscreen games (`2560×1600`, `1920×1200`, `1600×1000`, `1280×800` at `60/90/120 Hz`) — capture, encoder, and Android `MediaCodec` reconfigure in milliseconds without disconnecting USB.
- **Ultra-Low-Latency USB Audio (Optional):** Live toggleable **WASAPI Loopback** streaming uncompressed `48 kHz` 16-bit stereo PCM (`~1.5 Mbps`, zero codec lookahead) directly to Android `AudioTrack` (`PERFORMANCE_MODE_LOW_LATENCY`).
- **Multi-Touch & Samsung S Pen Forwarding:** Multi-touch fingers and S Pen stylus (including hover & pressure) forwarded immediately over the same USB socket to Windows Touch / Pen Injection (`SendInput` fallback).
- **Dark Desktop Host UI + Zero-UI Tablet Canvas:** Obsidian dark host window with **Connect / Disconnect**, display/codec/bitrate controls, live audio toggle, real-time FPS/Mbps telemetry, and color-coded Activity Log; Android client opens straight into a pure black 120 Hz fullscreen display.

---

## Repository Structure

```text
/
├── host-windows/          # Rust (Cargo) Windows host -> PixelAlexMonitorHost.exe
│   ├── assets/            # App icons (app.ico, app.rc, icon_64.png)
│   └── src/               # DXGI capture, D3D11 cursor/MF encoder, WASAPI audio, ADB, input, dark UI
├── client-android/        # Kotlin (Gradle Kotlin DSL) Android client -> PixelAlexMonitor.apk
├── dist/                  # Built executables/APKs (created by build_all.bat)
├── build_all.bat          # One-click Windows + Android build script
├── architecture_spec.md   # Wire protocol specification & latency budget
└── AGENTS.md              # Engineering constraints
```

---

## Requirements

- **Windows PC:** Windows 10/11 (64-bit) with a GPU supporting D3D11 + Media Foundation Hardware H.264/HEVC encoding (AMD Radeon, NVIDIA GeForce RTX/GTX, or Intel Arc/UHD).
- **Android Device:** Android 12 or newer (`minSdk 31`, tested on Samsung Galaxy Tab S9 `SM-X710`).
- **USB Cable:** A **USB 3.1 / 3.2 (5 Gbps or 10 Gbps)** data cable plugged into a USB 3.x / USB4 port.
  > **Important:** Stock tablet charging cables (including Samsung's included cable) are typically **USB 2.0 (480 Mbps)** and will bottleneck high-bitrate 120 Hz video.

---

## Setup From Scratch (Step by Step)

### Step 1 — Install & Configure Virtual Display Driver (MttVDD) on Windows

To make Windows recognize your tablet as an independent **Monitor 2** (with its own resolution, 120 Hz refresh rate, scaling, and Extend / Second screen only modes), install **Virtual Display Driver (MttVDD)**:

1. Download the latest release from [VirtualDrivers / Virtual-Display-Driver Releases](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases).
   - **Recommended:** Use the **Installer / Setup** package (it automatically installs the driver and creates the virtual display device).
   - **If you downloaded the `Driver.Only` zip instead:**
     1. Press **`Win + X`** → **Device Manager**.
     2. Click your **PC name** at the top of the list → menu **Action → Add legacy hardware** → **Next**.
     3. Select **Install the hardware that I manually select from a list (Advanced)** → **Next**.
     4. Choose **Display adapters** → **Next** → **Have Disk…** → browse to `MttVDD.inf` → **OK** → **Next** → **Finish**.

2. Create or edit **`C:\VirtualDisplayDriver\vdd_settings.xml`** so Windows exposes your tablet's native 16:10 resolutions at 120 Hz:
   - Set `<gpu><friendlyname>`:
     - On single-GPU devices (e.g., **ROG Xbox Ally X**): use `default`.
     - On dual-GPU desktops (e.g., **Ryzen iGPU + NVIDIA RTX**): enter your dGPU's exact name (e.g., `NVIDIA GeForce RTX 5070 Ti`) so games and capture stay on the dedicated GPU.
   - Add your resolutions under `<resolutions>`:
     ```xml
     <gpu>
         <friendlyname>default</friendlyname>
     </gpu>

     <global>
         <g_refresh_rate>60</g_refresh_rate>
         <g_refresh_rate>90</g_refresh_rate>
         <g_refresh_rate>120</g_refresh_rate>
     </global>

     <resolutions>
         <resolution>
             <width>2560</width>
             <height>1600</height>
             <refresh_rate>120</refresh_rate>
         </resolution>
         <resolution>
             <width>1920</width>
             <height>1200</height>
             <refresh_rate>120</refresh_rate>
         </resolution>
         <resolution>
             <width>1600</width>
             <height>1000</height>
             <refresh_rate>120</refresh_rate>
         </resolution>
         <resolution>
             <width>1280</width>
             <height>800</height>
             <refresh_rate>120</refresh_rate>
         </resolution>
     </resolutions>
     ```
   - *(After editing `vdd_settings.xml`, disable and re-enable **Virtual Display Driver** in Device Manager — or toggle it in Virtual Driver Control — so the new resolutions load.)*

3. Press **`Win + P`** → select **Extend** (or **Second screen only** on handhelds to save battery/heat).
4. Open **Windows Settings → System → Display**, select Monitor 2, set resolution to **`2560 × 1600`** (or `1920 × 1200`) and refresh rate to **`120 Hz`** (*Advanced display*), and drag Monitor 2 to match its physical position on your desk.

---

### Step 2 — Prepare Your Android Tablet (One-Time)

1. Go to **Settings → About tablet → Software information** and tap **Build number** 7 times to unlock **Developer options**.
2. Open **Settings → Developer options**:
   - Enable **USB debugging**.
   - Set **Default USB configuration** to **Charging tablet only** *(prevents Samsung MTP file transfer from interrupting the USB data pipe)*.
3. Connect the tablet to your PC using a **USB 3.1 / 3.2 data cable**.
4. Tap **Allow** on the *"Allow USB debugging?"* prompt on the tablet (check **Always allow from this computer**).

---

### Step 3 — Build From Source

#### Build Prerequisites
- **Rust:** Install via [rustup.rs](https://rustup.rs/) (`stable-x86_64-pc-windows-gnu` or `stable-x86_64-pc-windows-msvc`).
- **Java:** JDK 17+ (`JAVA_HOME` configured).
- **Android SDK:** Platform API 35, Build-Tools 35, and Platform-Tools (`adb.exe`) — installed via Android Studio or `sdkmanager`.

#### One-Click Build (Recommended)
Run from the repository root:

```bat
build_all.bat
```

This compiles both projects and outputs ready-to-use binaries into `dist\`:
- `dist\PixelAlexMonitorHost.exe`
- `dist\PixelAlexMonitor.apk`

#### Manual Builds

**Windows Host (`host-windows/`):**
```powershell
cd host-windows
cargo build --release
# Output: host-windows\target\release\PixelAlexMonitorHost.exe
```

**Android Client (`client-android/`):**
```powershell
cd client-android
.\gradlew.bat assembleDebug
# Output: client-android\app\build\outputs\apk\debug\app-debug.apk
```

---

### Step 4 — Install the Android App (One-Time)

With your tablet connected over USB and USB Debugging allowed:

```powershell
# Confirm device appears as "device" (not "unauthorized")
adb devices

# Install PixelAlexMonitor onto the tablet
adb install -r dist\PixelAlexMonitor.apk
```

*(If `adb` is not on your `PATH`, use `%LOCALAPPDATA%\Android\Sdk\platform-tools\adb.exe` or download [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools).)*

---

### Step 5 — Launch & Connect

1. Open **PixelAlexMonitor** on your tablet (it enters a black 120 Hz fullscreen canvas and waits for USB).
2. Launch **`dist\PixelAlexMonitorHost.exe`** on Windows.
3. Configure your settings in the dark UI:
   - **Display:** Leave on **`Auto (Virtual/Secondary)`** (automatically picks Monitor 2) or select a specific monitor and click **Refresh**.
   - **Codec:** **`HEVC`** (recommended on AMD Radeon 890M & modern RTX GPUs) or **`H.264`**.
   - **Bitrate:** `80 Mbps`, `120 Mbps` (default), or `150 Mbps`.
   - **USB Audio Loopback:** Toggle ON/OFF anytime (works live mid-stream without interrupting video).
4. Click **Connect**.

---

## Deploying to Another PC (e.g., ROG Xbox Ally X)

You do **not** need Rust, Visual Studio, Java, or Android SDK on a second Windows PC. Just copy these **4 files** into one folder on the target PC:

- `dist\PixelAlexMonitorHost.exe`
- `adb.exe`, `AdbWinApi.dll`, `AdbWinUsbApi.dll` (from Android `platform-tools`)

Install MttVDD on that PC (Step 1), plug in the tablet with a USB 3.2 cable, open **PixelAlexMonitor**, and run `PixelAlexMonitorHost.exe`.

---

## Audio Routing Note

**USB Audio Loopback** mirrors Windows' current **default playback device** via WASAPI Loopback (it does not create a new virtual speaker in Windows).
- If you want sound **only** on the tablet (not also from your PC speakers), either turn down your physical speakers or switch Windows' default sound output to an unused silent output (such as a muted monitor HDMI audio output or a virtual audio cable like VB-Cable) while keeping Windows unmuted.

---

## Command-Line Flags (`PixelAlexMonitorHost.exe`)

| Flag | Default | Description |
| :--- | :--- | :--- |
| `-h`, `--help` | — | Print usage help and exit |
| `--bitrate <BPS>` | `120000000` | Target hardware encoder bitrate in bits/sec |
| `--codec <h264\|hevc>` | `h264` | Hardware video codec (`h264` or `hevc`) |
| `--port <PORT>` | `5555` | Local TCP port used for `adb forward` |
| `--output <INDEX>` | Auto (virtual/secondary) | Capture a specific DXGI display index |
| `--fps <HZ>` | Match display Hz | Override encoder frame rate hint |
| `--adb <PATH>` | Auto-detected | Explicit path to `adb.exe` |
| `--serial <SERIAL>` | First USB device | Target a specific ADB device serial |
| `--no-audio` | Audio enabled | Start with USB audio loopback muted |
| `--headless` | Desktop UI enabled | Run in terminal and auto-connect without opening the UI window |
| `--list-outputs` | — | List all detected DXGI displays with indices, resolutions, and refresh rates |

### CLI Examples

```powershell
# List all detected displays and indices
dist\PixelAlexMonitorHost.exe --list-outputs

# Headless auto-connect on display [1] using HEVC at 120 Mbps without audio
dist\PixelAlexMonitorHost.exe --headless --output 1 --codec hevc --bitrate 120000000 --no-audio
```

---

## Wire Protocol Summary

All multi-byte integers are **Big-Endian (Network Byte Order)** over `adb forward tcp:5555 localabstract:usbmirror` (full details in [architecture_spec.md](architecture_spec.md)):

- **Host → Client:** `[uint32 payload_length][uint8 packet_type][payload]`
  - `0x01`: Raw Annex-B H.264/HEVC NAL frame (SPS/PPS prepended before every IDR)
  - `0x02`: Codec Config (Annex-B SPS/PPS or VPS/SPS/PPS — triggers live `MediaCodec` reconfiguration)
  - `0x03`: Raw uncompressed PCM audio (`48 kHz`, `16-bit LE`, stereo)
- **Client → Host (fixed 17 bytes):**
  - `[0x10][uint8 action (0=DOWN,1=MOVE,2=UP,3=HOVER)][uint8 tool (1=Finger,2=Stylus)][uint16 pointerId][float32 normX][float32 normY][float32 pressure]`

---

## Troubleshooting

- **Tablet shows `unauthorized` in `adb devices`:** Unlock the tablet and accept the *"Allow USB debugging?"* dialog, then reconnect.
- **Virtual Driver Control says driver is not installed:** If you downloaded `Driver.Only.zip`, register the `Root\MttVDD` device once via Device Manager (*Action → Add legacy hardware → Display adapters → Have Disk → `MttVDD.inf`*) or use the full MttVDD installer.
- **Only Monitor `[0]` appears in Display dropdown:** Press `Win + P` and switch from *PC screen only* to **Extend** (or **Second screen only**), then click **Refresh**.
- **Stuttering or frame drops at 120 Hz:** Verify you are using a **USB 3.1 / 3.2 (5 Gbps+)** cable on a USB 3.x port (not a USB 2.0 charging cable), and set Android's *Default USB configuration* to **Charging tablet only**.
- **Better quality / lower latency on AMD or NVIDIA:** Switch the codec pill in **PixelAlexMonitorHost** to **HEVC**.
