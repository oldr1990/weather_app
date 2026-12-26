//! PixelAlexMonitorHost — Zero-buffering wired USB monitor host for Windows.
//!
//! Pipeline:
//!   DXGI Desktop Duplication (VRAM) -> D3D11 GPU Cursor Compositor -> VideoProcessor (BGRA->NV12)
//!   -> Hardware Media Foundation MFT (Ultra-Low-Latency, 0 B-frames, Annex-B)
//!   -> ADB USB 3.2 TCP (`TCP_NODELAY=1`) -> PixelAlexMonitor Android Client.

mod adb;
mod audio;
mod capture;
mod encoder;
mod input;
mod protocol;
mod state;
mod ui;

use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows::Win32::System::Threading::{
    GetCurrentProcess, SetPriorityClass, HIGH_PRIORITY_CLASS,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};

use crate::adb::AdbManager;
use crate::audio::spawn_audio_loopback;
use crate::capture::{enumerate_outputs, CaptureEvent, DxgiCapture};
use crate::encoder::{init_media_foundation, HardwareEncoder};
use crate::input::spawn_input_reader;
use crate::protocol::{
    build_video_header, VideoCodec, PACKET_TYPE_CODEC_CONFIG, PACKET_TYPE_VIDEO_NAL,
};
use crate::state::{ConnectionState, LogLevel, SharedState};

struct Config {
    bitrate: u32,
    codec: VideoCodec,
    port: u16,
    output_index: Option<usize>,
    fps_override: Option<u32>,
    adb_path: Option<String>,
    serial: Option<String>,
    audio_enabled: bool,
    headless: bool,
    list_outputs: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bitrate: 120_000_000, // 120 Mbps near-lossless default
            codec: VideoCodec::H264,
            port: 5555,
            output_index: None,
            fps_override: None,
            adb_path: None,
            serial: None,
            audio_enabled: true,
            headless: false,
            list_outputs: false,
        }
    }
}

fn print_help() {
    println!(
        "PixelAlexMonitorHost - Zero-buffering wired USB external monitor host (Windows)\n\
         \n\
         USAGE:\n\
           PixelAlexMonitorHost.exe [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           -h, --help                 Show this help message and exit\n\
           --bitrate <BPS>            Hardware encoder bitrate in bps (default: 120000000)\n\
           --codec <h264|hevc>        Hardware video codec (default: h264)\n\
           --port <PORT>              Local ADB forward TCP port (default: 5555)\n\
           --output <INDEX>           Capture a specific DXGI display index (default: auto virtual/secondary)\n\
           --fps <HZ>                 Override encoder frame rate hint (default: match display refresh rate)\n\
           --adb <PATH>               Explicit path to adb.exe\n\
           --serial <SERIAL>          Target a specific ADB device serial\n\
           --no-audio                 Start with low-latency USB audio loopback muted\n\
           --headless                 Run in terminal and auto-connect without opening the desktop UI\n\
           --list-outputs             List all detected DXGI displays and exit"
    );
}

fn parse_args() -> Result<Option<Config>, String> {
    let mut cfg = Config::default();
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "--list-outputs" => {
                cfg.list_outputs = true;
            }
            "--bitrate" => {
                let v = args.next().ok_or("--bitrate requires a value (e.g. 120000000)")?;
                cfg.bitrate = v
                    .parse::<u32>()
                    .map_err(|_| format!("Invalid --bitrate value: {v}"))?;
            }
            "--codec" => {
                let v = args.next().ok_or("--codec requires 'h264' or 'hevc'")?;
                cfg.codec = match v.to_ascii_lowercase().as_str() {
                    "h264" | "avc" => VideoCodec::H264,
                    "hevc" | "h265" => VideoCodec::Hevc,
                    _ => return Err(format!("Unsupported --codec '{v}' (use h264 or hevc)")),
                };
            }
            "--port" => {
                let v = args.next().ok_or("--port requires a TCP port number")?;
                cfg.port = v
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid --port value: {v}"))?;
            }
            "--output" => {
                let v = args.next().ok_or("--output requires a display index")?;
                cfg.output_index = Some(
                    v.parse::<usize>()
                        .map_err(|_| format!("Invalid --output index: {v}"))?,
                );
            }
            "--fps" => {
                let v = args.next().ok_or("--fps requires a refresh rate value")?;
                cfg.fps_override = Some(
                    v.parse::<u32>()
                        .map_err(|_| format!("Invalid --fps value: {v}"))?,
                );
            }
            "--adb" => {
                cfg.adb_path = Some(args.next().ok_or("--adb requires a file path")?);
            }
            "--serial" => {
                cfg.serial = Some(args.next().ok_or("--serial requires an ADB device serial")?);
            }
            "--no-audio" => {
                cfg.audio_enabled = false;
            }
            "--headless" => {
                cfg.headless = true;
            }
            other => {
                return Err(format!("Unknown argument: {other} (run --help for usage)"));
            }
        }
    }

    Ok(Some(cfg))
}

/// If launched by double-clicking in Explorer (console has only 1 attached process),
/// hide the extra console window so only the dark GUI window is visible.
fn hide_standalone_console_if_owned() {
    unsafe {
        let mut pids = [0u32; 4];
        let count = GetConsoleProcessList(&mut pids);
        if count <= 1 {
            let hwnd = GetConsoleWindow();
            if !hwnd.0.is_null() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

fn main() {
    let cfg = match parse_args() {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(2);
        }
    };

    // NOTE: Do NOT call CoInitializeEx(COINIT_MULTITHREADED) on the GUI main thread!
    // winit/eframe calls OleInitialize (STA) on the main thread; calling MTA first causes
    // RPC_E_CHANGED_MODE panic. MTA COM is initialized strictly on the worker thread / headless mode.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
    }

    if cfg.list_outputs {
        match enumerate_outputs() {
            Ok(outputs) => {
                for o in outputs {
                    println!(
                        "[{}] {} | {} | {}x{} @ {}Hz | pos=({},{}) | primary={}",
                        o.global_index,
                        o.device_name,
                        o.adapter_name,
                        o.width,
                        o.height,
                        o.refresh_hz,
                        o.rect.left,
                        o.rect.top,
                        o.is_primary
                    );
                }
            }
            Err(e) => {
                eprintln!("Failed to enumerate displays: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if !cfg.headless {
        hide_standalone_console_if_owned();
    }

    // GUI mode opens in READY state until the user clicks "Connect".
    // Headless CLI mode auto-connects immediately.
    let auto_connect = cfg.headless;
    let state = Arc::new(SharedState::new(
        auto_connect,
        cfg.audio_enabled,
        cfg.bitrate,
        cfg.output_index,
        cfg.codec,
        cfg.headless,
    ));

    if let Ok(outputs) = enumerate_outputs() {
        state.update_telemetry(|t| t.outputs = outputs);
    }

    let port = cfg.port;

    if cfg.headless {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        run_host_worker(cfg, state);
    } else {
        let worker_state = Arc::clone(&state);
        let worker_handle = thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            run_host_worker(cfg, worker_state);
        });

        if let Err(e) = ui::run_gui(Arc::clone(&state), port) {
            eprintln!("Fatal: {e}");
        }
        state.shutdown_requested.store(true, Ordering::Relaxed);
        let _ = worker_handle.join();
    }
}

fn run_host_worker(cfg: Config, state: Arc<SharedState>) {
    if let Err(e) = init_media_foundation() {
        state.log(LogLevel::Error, "HOST", &e);
        state.update_telemetry(|t| t.connection = ConnectionState::Error(e.clone()));
        return;
    }

    let adb = match AdbManager::new(cfg.adb_path.as_deref(), cfg.port, cfg.serial.clone()) {
        Ok(a) => a,
        Err(e) => {
            state.log(LogLevel::Error, "ADB", &e);
            state.update_telemetry(|t| t.connection = ConnectionState::Error(e.clone()));
            return;
        }
    };

    state.log(
        LogLevel::Info,
        "HOST",
        &format!(
            "Ready (adb={}, codec={:?}, bitrate={:.0} Mbps, port={}, audio={})",
            adb.adb_path().display(),
            state.selected_codec(),
            state.bitrate_bps() as f64 / 1_000_000.0,
            cfg.port,
            if state.is_audio_enabled() { "ON" } else { "OFF" }
        ),
    );
    if !state.is_connect_requested() {
        state.log(
            LogLevel::Info,
            "HOST",
            "Select your display/audio settings and click Connect to begin.",
        );
    }

    let mut last_logged_wait: Option<ConnectionState> = None;

    // Outer loop: stays idle until Connect is clicked; while connected, maintains ADB tunnel & streams.
    while !state.shutdown_requested.load(Ordering::Relaxed) {
        if !state.is_connect_requested() {
            last_logged_wait = None;
            thread::sleep(Duration::from_millis(100));
            continue;
        }

        let serial = match adb.find_connected_device() {
            Ok(Some(s)) => s,
            Ok(None) => {
                let st = ConnectionState::WaitingForUsb;
                if last_logged_wait.as_ref() != Some(&st) {
                    state.log(LogLevel::Info, "ADB", "Waiting for Android tablet over USB...");
                    last_logged_wait = Some(st.clone());
                }
                state.update_telemetry(|t| {
                    t.connection = st;
                    t.fps = 0.0;
                    t.mbps = 0.0;
                    t.audio_active = false;
                });
                thread::sleep(Duration::from_millis(400));
                continue;
            }
            Err(e) => {
                state.log(LogLevel::Warn, "ADB", &e);
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        if !state.is_connect_requested() {
            continue;
        }

        if let Err(e) = adb.setup_forward(&serial) {
            state.log(LogLevel::Warn, "ADB", &e);
            thread::sleep(Duration::from_millis(400));
            continue;
        }

        let stream = match adb.connect_stream() {
            Ok(s) => s,
            Err(_) => {
                let st = ConnectionState::WaitingForApp {
                    serial: serial.clone(),
                };
                if last_logged_wait.as_ref() != Some(&st) {
                    state.log(
                        LogLevel::Info,
                        "USB",
                        &format!("USB device {serial} ready — open PixelAlexMonitor on tablet"),
                    );
                    last_logged_wait = Some(st.clone());
                }
                state.update_telemetry(|t| {
                    t.connection = st;
                    t.fps = 0.0;
                    t.mbps = 0.0;
                    t.audio_active = false;
                });
                thread::sleep(Duration::from_millis(250));
                continue;
            }
        };

        last_logged_wait = None;
        state.update_telemetry(|t| {
            t.connection = ConnectionState::Streaming {
                serial: serial.clone(),
            };
        });
        state.log(
            LogLevel::Info,
            "USB",
            &format!("Connected to {serial} on 127.0.0.1:{}", cfg.port),
        );

        if let Err(e) = run_streaming_session(&cfg, stream, &state) {
            state.log(LogLevel::Error, "SESSION", &e);
        } else if state.is_connect_requested() && !state.shutdown_requested.load(Ordering::Relaxed) {
            state.log(
                LogLevel::Info,
                "USB",
                "Android client disconnected — waiting for reconnect...",
            );
        }

        state.update_telemetry(|t| {
            t.fps = 0.0;
            t.mbps = 0.0;
            t.audio_active = false;
            if !state.is_connect_requested() {
                t.connection = ConnectionState::Disconnected;
            }
        });
        thread::sleep(Duration::from_millis(150));
    }
}

fn run_streaming_session(
    cfg: &Config,
    stream: TcpStream,
    state: &Arc<SharedState>,
) -> Result<(), String> {
    let mut capture = DxgiCapture::open(state.selected_output())?;
    let fps = cfg.fps_override.unwrap_or(capture.info.refresh_hz).max(30);
    let codec = state.selected_codec();
    let bitrate = state.bitrate_bps();
    let mut encoder = HardwareEncoder::new(
        &capture.device,
        &capture.context,
        codec,
        capture.info.width,
        capture.info.height,
        fps,
        bitrate,
    )?;

    if let Ok(outputs) = enumerate_outputs() {
        state.update_telemetry(|t| t.outputs = outputs);
    }
    publish_capture_telemetry(state, &capture, &encoder);

    let shared_bounds = Arc::new(RwLock::new(capture.bounds()));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let reader_stream = stream
        .try_clone()
        .map_err(|e| format!("Failed to clone TCP stream for input thread: {e}"))?;
    let writer = Arc::new(Mutex::new(stream));
    let input_handle =
        spawn_input_reader(reader_stream, Arc::clone(&shared_bounds), Arc::clone(&stop_flag));
    let audio_handle = spawn_audio_loopback(
        Arc::clone(&writer),
        Arc::clone(&stop_flag),
        Arc::clone(state),
    );

    state.log(
        LogLevel::Info,
        "DXGI",
        &format!(
            "Capturing [{}] {} ({}x{} @ {}Hz)",
            capture.info.global_index,
            capture.info.device_name,
            capture.info.width,
            capture.info.height,
            capture.info.refresh_hz
        ),
    );
    state.log(
        LogLevel::Info,
        "ENC",
        &format!(
            "{} ({:?} {}x{} @ {}Hz, {:.0} Mbps, 0 B-frames)",
            encoder.name(),
            codec,
            capture.info.width,
            capture.info.height,
            fps,
            bitrate as f64 / 1_000_000.0
        ),
    );

    if let Some(cfg_bytes) = encoder.cached_config() {
        if send_packet(&writer, PACKET_TYPE_CODEC_CONFIG, cfg_bytes).is_err() {
            teardown_session(&writer, &stop_flag, input_handle, audio_handle);
            return Ok(());
        }
    }

    let mut last_stats = Instant::now();
    let mut frames_sent: u64 = 0;
    let mut bytes_sent: u64 = 0;

    let session_result: Result<(), String> = loop {
        if stop_flag.load(Ordering::Relaxed)
            || state.shutdown_requested.load(Ordering::Relaxed)
            || !state.is_connect_requested()
        {
            break Ok(());
        }

        let mut mode_changed = state.reinit_requested.swap(false, Ordering::Relaxed);
        let cap_w = capture.info.width;
        let cap_h = capture.info.height;

        if !mode_changed {
            match capture.acquire_frame(16) {
                Ok(CaptureEvent::Timeout) => {
                    continue;
                }
                Ok(CaptureEvent::ModeChanged) => {
                    mode_changed = true;
                }
                Ok(CaptureEvent::Frame(frame)) => {
                    let encoded = match encoder.encode_frame(&frame.texture, frame.cursor) {
                        Ok(units) => units,
                        Err(e) => break Err(format!("Hardware encode error: {e}")),
                    };
                    drop(frame);

                    for unit in encoded {
                        if let Some(ref cfg_nals) = unit.new_codec_config {
                            if send_packet(&writer, PACKET_TYPE_CODEC_CONFIG, cfg_nals).is_err() {
                                teardown_session(&writer, &stop_flag, input_handle, audio_handle);
                                return Ok(());
                            }
                        }
                        if !unit.video_nals.is_empty() {
                            if send_packet(&writer, PACKET_TYPE_VIDEO_NAL, &unit.video_nals)
                                .is_err()
                            {
                                teardown_session(&writer, &stop_flag, input_handle, audio_handle);
                                return Ok(());
                            }
                            frames_sent += 1;
                            bytes_sent += unit.video_nals.len() as u64;
                        }
                    }

                    if last_stats.elapsed() >= Duration::from_secs(1) {
                        let secs = last_stats.elapsed().as_secs_f64();
                        let fps_actual = frames_sent as f64 / secs;
                        let mbps = (bytes_sent as f64 * 8.0) / (secs * 1_000_000.0);
                        state.update_telemetry(|t| {
                            t.fps = fps_actual;
                            t.mbps = mbps;
                        });
                        if state.headless {
                            state.log(
                                LogLevel::Info,
                                "STREAM",
                                &format!("{cap_w}x{cap_h} | {fps_actual:.1} fps | {mbps:.1} Mbps"),
                            );
                        }
                        frames_sent = 0;
                        bytes_sent = 0;
                        last_stats = Instant::now();
                    }
                }
                Err(e) => break Err(e),
            }
        }

        if mode_changed {
            state.log(
                LogLevel::Info,
                "DXGI",
                "Reinitializing capture & hardware encoder...",
            );
            drop(encoder);
            drop(capture);

            let desired_output = state.selected_output();
            let desired_codec = state.selected_codec();
            let desired_bitrate = state.bitrate_bps();

            let mut reinit_ok = None;
            for _ in 0..40 {
                if state.shutdown_requested.load(Ordering::Relaxed) || !state.is_connect_requested()
                {
                    break;
                }
                if let Ok(new_cap) = DxgiCapture::open(desired_output) {
                    let new_fps = cfg.fps_override.unwrap_or(new_cap.info.refresh_hz).max(30);
                    match HardwareEncoder::new(
                        &new_cap.device,
                        &new_cap.context,
                        desired_codec,
                        new_cap.info.width,
                        new_cap.info.height,
                        new_fps,
                        desired_bitrate,
                    ) {
                        Ok(mut new_enc) => {
                            new_enc.mark_config_unsent();
                            reinit_ok = Some((new_cap, new_enc));
                            break;
                        }
                        Err(_) => {}
                    }
                }
                thread::sleep(Duration::from_millis(50));
            }

            let Some((new_cap, new_enc)) = reinit_ok else {
                if !state.is_connect_requested() {
                    break Ok(());
                }
                break Err(
                    "Failed to reinitialize DXGI capture/encoder after mode change".to_string(),
                );
            };

            capture = new_cap;
            encoder = new_enc;
            *shared_bounds.write().unwrap() = capture.bounds();
            if let Ok(outputs) = enumerate_outputs() {
                state.update_telemetry(|t| t.outputs = outputs);
            }
            publish_capture_telemetry(state, &capture, &encoder);

            state.log(
                LogLevel::Info,
                "DXGI",
                &format!(
                    "Active -> [{}] {} ({}x{} @ {}Hz, {:?}, {:.0} Mbps)",
                    capture.info.global_index,
                    capture.info.device_name,
                    capture.info.width,
                    capture.info.height,
                    capture.info.refresh_hz,
                    desired_codec,
                    desired_bitrate as f64 / 1_000_000.0
                ),
            );

            if let Some(cfg_bytes) = encoder.cached_config() {
                if send_packet(&writer, PACKET_TYPE_CODEC_CONFIG, cfg_bytes).is_err() {
                    break Ok(());
                }
            }
        }
    };

    teardown_session(&writer, &stop_flag, input_handle, audio_handle);
    session_result
}

fn publish_capture_telemetry(
    state: &Arc<SharedState>,
    capture: &DxgiCapture,
    encoder: &HardwareEncoder,
) {
    let display_label = format!("[{}] {}", capture.info.global_index, capture.info.device_name);
    let resolution = format!(
        "{}×{} @ {}Hz",
        capture.info.width, capture.info.height, capture.info.refresh_hz
    );
    let enc_name = encoder.name().to_string();
    state.update_telemetry(|t| {
        t.display_label = display_label;
        t.resolution = resolution;
        t.encoder_name = enc_name;
    });
}

fn teardown_session(
    writer: &Arc<Mutex<TcpStream>>,
    stop_flag: &Arc<AtomicBool>,
    input_handle: thread::JoinHandle<()>,
    audio_handle: thread::JoinHandle<()>,
) {
    stop_flag.store(true, Ordering::Relaxed);
    if let Ok(guard) = writer.lock() {
        let _ = guard.shutdown(std::net::Shutdown::Both);
    }
    let _ = input_handle.join();
    let _ = audio_handle.join();
}

/// Sends `[4-byte BE payload_len][1-byte packet_type][payload]` immediately with zero buffering.
#[inline]
fn send_packet(writer: &Arc<Mutex<TcpStream>>, packet_type: u8, data: &[u8]) -> std::io::Result<()> {
    let header = build_video_header(packet_type, data.len());
    let mut packet = Vec::with_capacity(5 + data.len());
    packet.extend_from_slice(&header);
    packet.extend_from_slice(data);
    let mut guard = writer
        .lock()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::Other, "TCP writer mutex poisoned"))?;
    guard.write_all(&packet)?;
    guard.flush()
}
