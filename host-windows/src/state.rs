//! Thread-safe shared state between the zero-latency streaming engine and the dark UI.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

use crate::capture::OutputInfo;
use crate::protocol::VideoCodec;

const MAX_LOG_ENTRIES: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub time: String,
    pub tag: String,
    pub message: String,
    pub level: LogLevel,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionState {
    Disconnected,
    WaitingForUsb,
    WaitingForApp { serial: String },
    Streaming { serial: String },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub connection: ConnectionState,
    pub display_label: String,
    pub resolution: String,
    pub fps: f64,
    pub mbps: f64,
    pub encoder_name: String,
    pub audio_active: bool,
    pub outputs: Vec<OutputInfo>,
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            connection: ConnectionState::Disconnected,
            display_label: "Auto (Virtual/Secondary)".to_string(),
            resolution: "—".to_string(),
            fps: 0.0,
            mbps: 0.0,
            encoder_name: "Hardware MFT".to_string(),
            audio_active: false,
            outputs: Vec::new(),
        }
    }
}

pub struct SharedState {
    pub connect_requested: AtomicBool,
    pub audio_enabled: AtomicBool,
    pub bitrate_bps: AtomicU32,
    pub shutdown_requested: AtomicBool,
    pub reinit_requested: AtomicBool,
    pub headless: bool,

    selected_output: Mutex<Option<usize>>,
    selected_codec: Mutex<VideoCodec>,
    telemetry: Mutex<TelemetrySnapshot>,
    logs: Mutex<VecDeque<LogEntry>>,
    egui_ctx: Mutex<Option<egui::Context>>,
}

impl SharedState {
    pub fn new(
        auto_connect: bool,
        audio_enabled: bool,
        bitrate_bps: u32,
        output_index: Option<usize>,
        codec: VideoCodec,
        headless: bool,
    ) -> Self {
        Self {
            connect_requested: AtomicBool::new(auto_connect),
            audio_enabled: AtomicBool::new(audio_enabled),
            bitrate_bps: AtomicU32::new(bitrate_bps),
            shutdown_requested: AtomicBool::new(false),
            reinit_requested: AtomicBool::new(false),
            headless,
            selected_output: Mutex::new(output_index),
            selected_codec: Mutex::new(codec),
            telemetry: Mutex::new(TelemetrySnapshot::default()),
            logs: Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
            egui_ctx: Mutex::new(None),
        }
    }

    pub fn set_egui_ctx(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.egui_ctx.lock() {
            *guard = Some(ctx);
        }
    }

    fn wake_ui(&self) {
        if let Ok(guard) = self.egui_ctx.lock() {
            if let Some(ref ctx) = *guard {
                ctx.request_repaint();
            }
        }
    }

    pub fn is_connect_requested(&self) -> bool {
        self.connect_requested.load(Ordering::Relaxed)
    }

    pub fn set_connect_requested(&self, connect: bool) {
        let prev = self.connect_requested.swap(connect, Ordering::Relaxed);
        if prev != connect {
            if connect {
                self.log(LogLevel::Info, "HOST", "Connect requested — searching for tablet...");
            } else {
                self.log(LogLevel::Info, "HOST", "Disconnected by user.");
                self.update_telemetry(|t| {
                    t.connection = ConnectionState::Disconnected;
                    t.fps = 0.0;
                    t.mbps = 0.0;
                    t.audio_active = false;
                });
            }
        }
    }

    pub fn is_audio_enabled(&self) -> bool {
        self.audio_enabled.load(Ordering::Relaxed)
    }

    pub fn set_audio_enabled(&self, enabled: bool) {
        let prev = self.audio_enabled.swap(enabled, Ordering::Relaxed);
        if prev != enabled {
            self.log(
                LogLevel::Info,
                "AUDIO",
                if enabled {
                    "USB audio loopback enabled"
                } else {
                    "USB audio loopback muted"
                },
            );
        }
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps.load(Ordering::Relaxed)
    }

    pub fn set_bitrate_bps(&self, bps: u32) {
        let prev = self.bitrate_bps.swap(bps, Ordering::Relaxed);
        if prev != bps {
            if self.is_connect_requested() {
                self.reinit_requested.store(true, Ordering::Relaxed);
            }
            self.log(
                LogLevel::Info,
                "ENC",
                &format!("Target bitrate set to {:.0} Mbps", bps as f64 / 1_000_000.0),
            );
        }
    }

    pub fn selected_output(&self) -> Option<usize> {
        *self.selected_output.lock().unwrap()
    }

    pub fn set_selected_output(&self, output: Option<usize>) {
        let mut guard = self.selected_output.lock().unwrap();
        if *guard != output {
            *guard = output;
            if self.is_connect_requested() {
                self.reinit_requested.store(true, Ordering::Relaxed);
            }
            self.log(
                LogLevel::Info,
                "DXGI",
                &match output {
                    Some(i) => format!("Capture display set to [{i}]"),
                    None => "Capture display set to Auto (Virtual/Secondary)".to_string(),
                },
            );
        }
    }

    pub fn selected_codec(&self) -> VideoCodec {
        *self.selected_codec.lock().unwrap()
    }

    pub fn set_selected_codec(&self, codec: VideoCodec) {
        let mut guard = self.selected_codec.lock().unwrap();
        if *guard != codec {
            *guard = codec;
            if self.is_connect_requested() {
                self.reinit_requested.store(true, Ordering::Relaxed);
            }
            self.log(
                LogLevel::Info,
                "ENC",
                &format!("Hardware codec set to {:?}", codec),
            );
        }
    }

    pub fn update_telemetry(&self, f: impl FnOnce(&mut TelemetrySnapshot)) {
        if let Ok(mut guard) = self.telemetry.lock() {
            f(&mut guard);
        }
        self.wake_ui();
    }

    pub fn telemetry_snapshot(&self) -> TelemetrySnapshot {
        self.telemetry.lock().unwrap().clone()
    }

    pub fn log(&self, level: LogLevel, tag: &str, msg: &str) {
        if self.headless {
            match level {
                LogLevel::Info => println!("[{tag}] {msg}"),
                LogLevel::Warn | LogLevel::Error => eprintln!("[{tag}] {msg}"),
            }
        }
        let entry = LogEntry {
            time: format_hms(),
            tag: tag.to_string(),
            message: msg.to_string(),
            level,
        };
        if let Ok(mut logs) = self.logs.lock() {
            if logs.len() >= MAX_LOG_ENTRIES {
                logs.pop_front();
            }
            logs.push_back(entry);
        }
        self.wake_ui();
    }

    pub fn logs_snapshot(&self) -> Vec<LogEntry> {
        self.logs.lock().unwrap().iter().cloned().collect()
    }

    pub fn clear_logs(&self) {
        if let Ok(mut logs) = self.logs.lock() {
            logs.clear();
        }
        self.wake_ui();
    }
}

fn format_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
