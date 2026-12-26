//! Automatic ADB device discovery, `adb forward tcp:<port> localabstract:usbmirror`,
//! and zero-buffering TCP socket setup (`TCP_NODELAY = 1`, minimal `SO_SNDBUF`).

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::AsRawSocket;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_SNDBUF};

const SOCKET_ABSTRACT_NAME: &str = "usbmirror";
/// Minimal kernel send buffer (256 KB): large enough for a single high-bitrate IDR frame
/// without stalling, small enough to prevent multi-frame kernel queueing.
const MINIMAL_SEND_BUF_BYTES: i32 = 256 * 1024;

pub struct AdbManager {
    adb_path: PathBuf,
    port: u16,
    serial: Option<String>,
}

impl AdbManager {
    pub fn new(explicit_adb: Option<&str>, port: u16, serial: Option<String>) -> Result<Self, String> {
        let adb_path = locate_adb(explicit_adb)?;
        Ok(Self {
            adb_path,
            port,
            serial,
        })
    }

    pub fn adb_path(&self) -> &Path {
        &self.adb_path
    }

    /// Returns the first ready (`device` state) Android serial attached over USB.
    pub fn find_connected_device(&self) -> Result<Option<String>, String> {
        let output = Command::new(&self.adb_path)
            .arg("devices")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Failed to invoke adb ({:?}): {e}", self.adb_path))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("adb devices failed: {}", stderr.trim()));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines().skip(1) {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(dev_serial) = parts.next() else {
                continue;
            };
            let Some(state) = parts.next() else {
                continue;
            };

            if let Some(ref target) = self.serial {
                if dev_serial != target {
                    continue;
                }
            }

            match state {
                "device" => return Ok(Some(dev_serial.to_string())),
                "unauthorized" => {
                    eprintln!(
                        "[ADB] Device {dev_serial} is unauthorized — accept the USB debugging prompt on the tablet."
                    );
                }
                _ => {}
            }
        }

        Ok(None)
    }

    /// Sets up `adb forward tcp:<port> localabstract:usbmirror` for the given device.
    pub fn setup_forward(&self, device_serial: &str) -> Result<(), String> {
        let output = Command::new(&self.adb_path)
            .args([
                "-s",
                device_serial,
                "forward",
                &format!("tcp:{}", self.port),
                &format!("localabstract:{SOCKET_ABSTRACT_NAME}"),
            ])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("Failed to execute adb forward: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("adb forward failed: {}", stderr.trim()));
        }
        Ok(())
    }

    /// Connects to `127.0.0.1:<port>` with `TCP_NODELAY = 1` and minimal `SO_SNDBUF`.
    pub fn connect_stream(&self) -> io::Result<TcpStream> {
        let addr: SocketAddr = format!("127.0.0.1:{}", self.port).parse().unwrap();
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500))?;
        configure_zero_buffer_socket(&stream)?;
        Ok(stream)
    }
}

fn configure_zero_buffer_socket(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;

    let raw = stream.as_raw_socket() as usize;
    let buf_bytes = MINIMAL_SEND_BUF_BYTES.to_ne_bytes();
    unsafe {
        let rc = setsockopt(SOCKET(raw), SOL_SOCKET, SO_SNDBUF, Some(&buf_bytes));
        if rc != 0 {
            eprintln!("[TCP] Warning: setsockopt(SO_SNDBUF) returned {rc}");
        }
    }
    Ok(())
}

fn locate_adb(explicit: Option<&str>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Ok(pb);
        }
        return Err(format!("Specified --adb path not found: {p}"));
    }

    // 1. Next to ZeroLagHost.exe
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("adb.exe");
            if local.is_file() {
                return Ok(local);
            }
        }
    }

    // 2. PATH lookup
    if let Ok(status) = Command::new("adb")
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        if status.success() {
            return Ok(PathBuf::from("adb"));
        }
    }

    // 3. Common Android SDK locations on Windows
    let mut candidates = Vec::new();
    if let Ok(ah) = std::env::var("ANDROID_HOME") {
        candidates.push(PathBuf::from(ah).join("platform-tools").join("adb.exe"));
    }
    if let Ok(asr) = std::env::var("ANDROID_SDK_ROOT") {
        candidates.push(PathBuf::from(asr).join("platform-tools").join("adb.exe"));
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local_app)
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join("adb.exe"),
        );
    }

    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    Err(
        "Could not locate adb.exe. Add Android platform-tools to PATH, place adb.exe next to ZeroLagHost.exe, or pass --adb <path>."
            .to_string(),
    )
}
