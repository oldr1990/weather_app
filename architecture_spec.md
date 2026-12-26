# Technical Specification & Architecture: Zero-Latency USB Monitor

## 1. Hardware Target Profile
- **Windows Host:** ASUS ROG Xbox Ally X (RC73XA)
  - **GPU:** AMD Radeon 890M (RDNA 3.5, VCN 4.0 hardware H.264/HEVC encoder)
  - **OS:** Windows 11 (64-bit)
- **Android Client:** Samsung Galaxy Tab S9 (SM-X710)
  - **SoC:** Qualcomm Snapdragon 8 Gen 2 (Adreno 740 / Hexagon hardware low-latency decoder)
  - **Display:** 11.0" Dynamic AMOLED 2X, 2560 x 1600 resolution, 120 Hz refresh rate
  - **USB Interface:** USB Type-C 3.2 Gen 1 (5 Gbps)

---

## 2. End-to-End Latency Budget (Target: < 15 ms)

| Pipeline Stage | Technology | Target Latency | Notes |
| :--- | :--- | :--- | :--- |
| **1. Virtual Display** | MttVDD (Indirect Display Driver) | ~0–1 ms | Exposes native 2560x1600 @ 120Hz monitor to Windows |
| **2. Frame Capture** | DXGI Desktop Duplication | ~1–2 ms | Zero-copy GPU texture acquisition in VRAM |
| **3. GPU Encoding** | AMD AMF / MFT (Ultra Low Latency) | ~2–4 ms | 0 B-frames, CBR 120 Mbps, raw Annex-B NAL stream |
| **4. USB 3.2 Transport** | ADB LocalAbstract TCP (`TCP_NODELAY`) | ~1–2 ms | Requires USB 3.1/3.2 5Gbps+ rated data cable |
| **5. Hardware Decode** | Android `MediaCodec` (`KEY_LOW_LATENCY=1`) | ~2–4 ms | Snapdragon 8 Gen 2 immediate frame output |
| **6. Screen Render** | Android `SurfaceView` (120 Hz) | ~1–4 ms | Direct hardware overlay bypasses compositor lag |

---

## 3. Binary Wire Protocol Specification

All multi-byte integers are **Big-Endian (Network Byte Order)**.

### A. Host -> Client (Video & Audio Stream)
| Offset | Size | Type | Description |
| :--- | :--- | :--- | :--- |
| `0` | 4 bytes | `uint32` | `payload_length` (size of Type + Data) |
| `4` | 1 byte | `uint8` | `packet_type`: `0x01` = Video NAL Frame, `0x02` = Codec Config (SPS/PPS), `0x03` = Raw Audio PCM (`48 kHz`, `16-bit LE`, Stereo) |
| `5` | `N` bytes | `byte[]` | Raw Annex-B H.264/HEVC NAL unit(s) or raw 48 kHz 16-bit LE Stereo PCM samples |

### B. Client -> Host (Touch & S Pen Input)
Fixed **17-byte** packet sent immediately on every `MotionEvent`:

| Offset | Size | Type | Description |
| :--- | :--- | :--- | :--- |
| `0` | 1 byte | `uint8` | `packet_type` = `0x10` |
| `1` | 1 byte | `uint8` | `action`: `0` = DOWN, `1` = MOVE, `2` = UP, `3` = HOVER |
| `2` | 1 byte | `uint8` | `tool_type`: `1` = Finger, `2` = S Pen Stylus |
| `3` | 2 bytes | `uint16` | `pointer_id` (for multi-touch tracking) |
| `5` | 4 bytes | `float32` | `norm_x` (`0.0f` to `1.0f` across virtual display width) |
| `9` | 4 bytes | `float32` | `norm_y` (`0.0f` to `1.0f` across virtual display height) |
| `13` | 4 bytes | `float32` | `pressure` (`0.0f` to `1.0f` for S Pen / touch) |

---

## 4. Setup Checklist Before Running
1. **Virtual Monitor Driver:** Install [Virtual Display Driver (MttVDD)](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) on Windows and configure resolution `2560x1600` at `120Hz` (or `1920x1200` at `120Hz`). Set Windows display mode (`Win + P`) to **Extend**.
2. **Android Developer Options:** On Galaxy Tab S9, enable **USB Debugging** and set **Default USB configuration** to **Charging tablet only** (prevents Samsung MTP file transfer from interrupting the USB data pipe).
3. **Cable Requirement:** Use a **USB 3.1 / 3.2 (5Gbps or 10Gbps)** data cable (the stock Samsung charging cable is USB 2.0 and will bottleneck 120Hz high-bitrate video).
