//! Ultra-low-latency Windows WASAPI Loopback audio capture.
//! Captures system output directly as raw 48 kHz 16-bit Little-Endian Stereo PCM
//! (zero codec lookahead, ~1.5 Mbps over USB 3.2) and sends `0x03` packets immediately.

use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject,
    THREAD_PRIORITY_TIME_CRITICAL,
};

use crate::protocol::{build_video_header, PACKET_TYPE_AUDIO_PCM};
use crate::state::{LogLevel, SharedState};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
const BITS_PER_SAMPLE: u16 = 16;
const BYTES_PER_FRAME: usize = (CHANNELS as usize) * (BITS_PER_SAMPLE as usize / 8);
/// 10 ms buffer duration in 100-nanosecond units (WASAPI shared-mode low-latency floor).
const BUFFER_DURATION_100NS: i64 = 100_000;

pub fn spawn_audio_loopback(
    writer: Arc<Mutex<TcpStream>>,
    stop_flag: Arc<AtomicBool>,
    state: Arc<SharedState>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }

        while !stop_flag.load(Ordering::Relaxed) {
            if !state.is_audio_enabled() {
                state.update_telemetry(|t| t.audio_active = false);
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            match run_loopback_once(&writer, &stop_flag, &state) {
                Ok(LoopbackExit::Stopped) => break,
                Ok(LoopbackExit::Muted) => {
                    state.update_telemetry(|t| t.audio_active = false);
                }
                Ok(LoopbackExit::DeviceChanged) => {
                    state.update_telemetry(|t| t.audio_active = false);
                    state.log(
                        LogLevel::Info,
                        "AUDIO",
                        "Default Windows audio device changed; reattaching loopback...",
                    );
                    thread::sleep(Duration::from_millis(200));
                }
                Err(e) => {
                    state.update_telemetry(|t| t.audio_active = false);
                    state.log(LogLevel::Warn, "AUDIO", &format!("Loopback unavailable: {e}"));
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
        state.update_telemetry(|t| t.audio_active = false);
    })
}

enum LoopbackExit {
    Stopped,
    Muted,
    DeviceChanged,
}

fn run_loopback_once(
    writer: &Arc<Mutex<TcpStream>>,
    stop_flag: &Arc<AtomicBool>,
    state: &Arc<SharedState>,
) -> Result<LoopbackExit, String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator) failed: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("IMMDevice::Activate(IAudioClient) failed: {e}"))?;

        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * BYTES_PER_FRAME as u32,
            nBlockAlign: BYTES_PER_FRAME as u16,
            wBitsPerSample: BITS_PER_SAMPLE,
            cbSize: 0,
        };

        let base_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

        // Prefer event-driven wakeup (zero polling latency); fall back to 4ms poll if rejected
        let mut event_handle: Option<HANDLE> = None;
        let init_event = audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            base_flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            BUFFER_DURATION_100NS,
            0,
            &wfx,
            None,
        );

        let audio_client = if init_event.is_ok() {
            let ev = CreateEventW(None, false, false, None)
                .map_err(|e| format!("CreateEventW failed: {e}"))?;
            audio_client
                .SetEventHandle(ev)
                .map_err(|e| format!("IAudioClient::SetEventHandle failed: {e}"))?;
            event_handle = Some(ev);
            audio_client
        } else {
            // Re-activate fresh IAudioClient if the first Initialize failed
            let fallback_client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| format!("Fallback Activate(IAudioClient) failed: {e}"))?;
            fallback_client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    base_flags,
                    BUFFER_DURATION_100NS,
                    0,
                    &wfx,
                    None,
                )
                .map_err(|e| format!("IAudioClient::Initialize(loopback) failed: {e}"))?;
            fallback_client
        };

        let capture_client: IAudioCaptureClient = audio_client
            .GetService()
            .map_err(|e| format!("IAudioClient::GetService(IAudioCaptureClient) failed: {e}"))?;

        audio_client
            .Start()
            .map_err(|e| format!("IAudioClient::Start failed: {e}"))?;

        state.update_telemetry(|t| t.audio_active = true);
        state.log(
            LogLevel::Info,
            "AUDIO",
            &format!(
                "WASAPI loopback active (48 kHz, 16-bit stereo PCM, {})",
                if event_handle.is_some() {
                    "event-driven"
                } else {
                    "low-latency poll"
                }
            ),
        );

        let mut packet_buf = Vec::with_capacity(4096);
        let mut exit_reason = LoopbackExit::Stopped;

        while !stop_flag.load(Ordering::Relaxed) {
            if !state.is_audio_enabled() {
                exit_reason = LoopbackExit::Muted;
                break;
            }
            if let Some(ev) = event_handle {
                let _ = WaitForSingleObject(ev, 15);
            } else {
                thread::sleep(Duration::from_millis(4));
            }

            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            if !state.is_audio_enabled() {
                exit_reason = LoopbackExit::Muted;
                break;
            }

            loop {
                let next_frames = match capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => {
                        exit_reason = LoopbackExit::DeviceChanged;
                        break;
                    }
                    Err(_) => break,
                };
                if next_frames == 0 {
                    break;
                }

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;

                match capture_client.GetBuffer(
                    &mut data_ptr,
                    &mut num_frames,
                    &mut flags,
                    None,
                    None,
                ) {
                    Ok(()) => {}
                    Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => {
                        exit_reason = LoopbackExit::DeviceChanged;
                        break;
                    }
                    Err(_) => break,
                }

                let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                let byte_len = (num_frames as usize) * BYTES_PER_FRAME;
                let mut write_failed = false;

                if !is_silent && byte_len > 0 && !data_ptr.is_null() {
                    let pcm = std::slice::from_raw_parts(data_ptr, byte_len);
                    let header = build_video_header(PACKET_TYPE_AUDIO_PCM, byte_len);
                    packet_buf.clear();
                    packet_buf.extend_from_slice(&header);
                    packet_buf.extend_from_slice(pcm);

                    if let Ok(mut guard) = writer.lock() {
                        if guard.write_all(&packet_buf).is_err() || guard.flush().is_err() {
                            write_failed = true;
                        }
                    }
                }

                let _ = capture_client.ReleaseBuffer(num_frames);

                if write_failed {
                    stop_flag.store(true, Ordering::Relaxed);
                    break;
                }
            }

            if matches!(exit_reason, LoopbackExit::DeviceChanged) {
                break;
            }
        }

        let _ = audio_client.Stop();
        if let Some(ev) = event_handle {
            let _ = CloseHandle(ev);
        }
        Ok(exit_reason)
    }
}
