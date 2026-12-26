//! DXGI Desktop Duplication capture pipeline (zero CPU copies, pure GPU VRAM).
//! Supports automatic secondary/virtual display selection and hot resolution/refresh reinit.

use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, EnumDisplaySettingsW, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS, ENUM_CURRENT_SETTINGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, HICON, ICONINFO,
};

#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub global_index: usize,
    pub adapter_index: u32,
    pub output_index: u32,
    pub adapter_name: String,
    pub device_name: String,
    pub rect: RECT,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub is_primary: bool,
    pub is_virtual_hint: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl DisplayBounds {
    pub fn from_rect(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    pub fn width(&self) -> u32 {
        (self.right - self.left).max(1) as u32
    }

    pub fn height(&self) -> u32 {
        (self.bottom - self.top).max(1) as u32
    }
}

#[derive(Debug, Default)]
pub struct CursorState {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub version: u64,
}

pub enum CaptureEvent<'a> {
    Frame(AcquiredFrame<'a>),
    Timeout,
    /// Display mode, resolution, refresh rate, or desktop session changed — recreate duplication & encoder.
    ModeChanged,
}

pub struct AcquiredFrame<'a> {
    duplication: Option<&'a IDXGIOutputDuplication>,
    pub texture: ID3D11Texture2D,
    pub cursor: &'a CursorState,
}

impl Drop for AcquiredFrame<'_> {
    fn drop(&mut self) {
        if let Some(dup) = self.duplication {
            unsafe {
                let _ = dup.ReleaseFrame();
            }
        }
    }
}

pub struct DxgiCapture {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    pub info: OutputInfo,
    cursor: CursorState,
    pointer_raw_buf: Vec<u8>,
    dxgi_cursor_seen: bool,
    last_win32_hcursor: isize,
    win32_hotspot_x: i32,
    win32_hotspot_y: i32,
    /// Clean GPU VRAM copy of the most recent desktop frame (used to flush coalesced cursor moves)
    last_desktop_tex: Option<ID3D11Texture2D>,
    min_cursor_interval: Duration,
    last_emit: Instant,
    cursor_dirty: bool,
}

/// Enumerates all attached DXGI display outputs across all GPU adapters.
pub fn enumerate_outputs() -> Result<Vec<OutputInfo>, String> {
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;

        let mut outputs = Vec::new();
        let mut adapter_index = 0u32;

        loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_index) {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(format!("EnumAdapters1({adapter_index}) failed: {e}")),
            };

            let adapter_desc = adapter
                .GetDesc1()
                .map_err(|e| format!("Adapter GetDesc1 failed: {e}"))?;
            let adapter_name = utf16_to_string(&adapter_desc.Description);

            let mut output_index = 0u32;
            loop {
                let output = match adapter.EnumOutputs(output_index) {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(format!("EnumOutputs({output_index}) failed: {e}")),
                };

                let desc = output
                    .GetDesc()
                    .map_err(|e| format!("Output GetDesc failed: {e}"))?;
                if desc.AttachedToDesktop.as_bool() {
                    let device_name = utf16_to_string(&desc.DeviceName);
                    let rect = desc.DesktopCoordinates;
                    let width = (rect.right - rect.left).max(0) as u32;
                    let height = (rect.bottom - rect.top).max(0) as u32;
                    let is_primary = rect.left == 0 && rect.top == 0;
                    let refresh_hz = query_refresh_hz(&desc.DeviceName).unwrap_or(60);

                    let lower_adapter = adapter_name.to_ascii_lowercase();
                    let is_virtual_hint = !is_primary
                        || lower_adapter.contains("virtual")
                        || lower_adapter.contains("mtt")
                        || lower_adapter.contains("idd")
                        || lower_adapter.contains("parsec");

                    outputs.push(OutputInfo {
                        global_index: outputs.len(),
                        adapter_index,
                        output_index,
                        adapter_name: adapter_name.clone(),
                        device_name,
                        rect,
                        width,
                        height,
                        refresh_hz,
                        is_primary,
                        is_virtual_hint,
                    });
                }

                output_index += 1;
            }
            adapter_index += 1;
        }

        Ok(outputs)
    }
}

/// Selects the target display: explicit `--output <index>`, or automatically prefers
/// a secondary/virtual monitor (e.g., MttVDD) over the primary display.
pub fn select_output(explicit_index: Option<usize>) -> Result<OutputInfo, String> {
    let outputs = enumerate_outputs()?;
    if outputs.is_empty() {
        return Err("No attached displays found via DXGI.".to_string());
    }

    if let Some(idx) = explicit_index {
        return outputs
            .into_iter()
            .find(|o| o.global_index == idx)
            .ok_or_else(|| format!("Output index {idx} not found (use --list-outputs)."));
    }

    // Prefer non-primary outputs (MttVDD virtual monitor in Extend mode), favoring 16:10 or higher Hz
    if let Some(secondary) = outputs
        .iter()
        .filter(|o| !o.is_primary)
        .max_by_key(|o| (o.is_virtual_hint as u32, o.refresh_hz, o.width * o.height))
    {
        return Ok(secondary.clone());
    }

    eprintln!(
        "[DXGI] Only 1 display detected; capturing primary display. Tip: Enable MttVDD virtual display and set Win+P -> Extend."
    );
    Ok(outputs[0].clone())
}

impl DxgiCapture {
    pub fn open(explicit_output: Option<usize>) -> Result<Self, String> {
        let info = select_output(explicit_output)?;

        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;
            let adapter = factory
                .EnumAdapters1(info.adapter_index)
                .map_err(|e| format!("EnumAdapters1({}) failed: {e}", info.adapter_index))?;
            let output = adapter
                .EnumOutputs(info.output_index)
                .map_err(|e| format!("EnumOutputs({}) failed: {e}", info.output_index))?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| format!("QueryInterface IDXGIOutput1 failed: {e}"))?;

            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;

            let mut device = None;
            let mut context = None;

            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

            let device = device.ok_or("D3D11CreateDevice returned null device")?;
            let context = context.ok_or("D3D11CreateDevice returned null context")?;

            // Enable D3D11 multithread protection (required when sharing device with Media Foundation MFT)
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let duplication = output1
                .DuplicateOutput(&device)
                .map_err(|e| format!("IDXGIOutput1::DuplicateOutput failed: {e}"))?;

            let hz = info.refresh_hz.clamp(30, 240);
            let min_cursor_interval = Duration::from_secs_f64(1.0 / hz as f64);

            Ok(Self {
                device,
                context,
                duplication,
                info,
                cursor: CursorState::default(),
                pointer_raw_buf: Vec::new(),
                dxgi_cursor_seen: false,
                last_win32_hcursor: 0,
                win32_hotspot_x: 0,
                win32_hotspot_y: 0,
                last_desktop_tex: None,
                min_cursor_interval,
                last_emit: Instant::now() - min_cursor_interval,
                cursor_dirty: false,
            })
        }
    }

    pub fn bounds(&self) -> DisplayBounds {
        DisplayBounds::from_rect(self.info.rect)
    }

    /// Checks whether Windows changed the output resolution or refresh rate without losing DXGI access.
    pub fn has_display_mode_changed(&self) -> bool {
        let wide: Vec<u16> = self
            .info
            .device_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if let Some((w, h, hz)) = query_mode_w(&wide) {
            return w != self.info.width || h != self.info.height || hz != self.info.refresh_hz;
        }
        false
    }

    /// Acquires the next desktop frame directly in GPU VRAM (`ID3D11Texture2D`)
    /// along with the latest DXGI hardware cursor position & shape.
    ///
    /// Desktop pixel updates (`LastPresentTime != 0`) emit immediately with zero delay.
    /// Pure mouse-only updates (`LastPresentTime == 0`) are coalesced to the display's
    /// refresh rate so high-polling-rate mice (500-1000 Hz) never flood the encoder/decoder
    /// on static desktops like Windows Explorer.
    pub fn acquire_frame(&mut self, timeout_ms: u32) -> Result<CaptureEvent<'_>, String> {
        unsafe {
            // If we have a coalesced cursor move waiting and the refresh interval has elapsed,
            // emit immediately using the cached clean desktop VRAM texture.
            if self.cursor_dirty && self.last_emit.elapsed() >= self.min_cursor_interval {
                if let Some(ref cached) = self.last_desktop_tex {
                    self.cursor_dirty = false;
                    self.last_emit = Instant::now();
                    return Ok(CaptureEvent::Frame(AcquiredFrame {
                        duplication: None,
                        texture: cached.clone(),
                        cursor: &self.cursor,
                    }));
                }
            }

            // Cap DXGI wait timeout to the remaining frame interval if a cursor move is pending
            let wait_ms = if self.cursor_dirty {
                let rem = self
                    .min_cursor_interval
                    .saturating_sub(self.last_emit.elapsed());
                (rem.as_millis() as u32).clamp(1, timeout_ms.max(1))
            } else {
                timeout_ms
            };

            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;

            match self
                .duplication
                .AcquireNextFrame(wait_ms, &mut frame_info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if self.has_display_mode_changed() {
                        return Ok(CaptureEvent::ModeChanged);
                    }
                    if self.cursor_dirty && self.last_emit.elapsed() >= self.min_cursor_interval {
                        if let Some(ref cached) = self.last_desktop_tex {
                            self.cursor_dirty = false;
                            self.last_emit = Instant::now();
                            return Ok(CaptureEvent::Frame(AcquiredFrame {
                                duplication: None,
                                texture: cached.clone(),
                                cursor: &self.cursor,
                            }));
                        }
                    }
                    return Ok(CaptureEvent::Timeout);
                }
                Err(e)
                    if e.code() == DXGI_ERROR_ACCESS_LOST
                        || e.code() == DXGI_ERROR_INVALID_CALL =>
                {
                    return Ok(CaptureEvent::ModeChanged);
                }
                Err(e) => return Err(format!("AcquireNextFrame failed: {e}")),
            }

            let prev_visible = self.cursor.visible;
            let mut mouse_updated = false;

            // Update hardware cursor position & shape (only uploads when shape changes)
            if frame_info.LastMouseUpdateTime != 0 {
                self.dxgi_cursor_seen = true;
                mouse_updated = true;
                self.cursor.visible = frame_info.PointerPosition.Visible.as_bool();
                if self.cursor.visible {
                    self.cursor.x = frame_info.PointerPosition.Position.x;
                    self.cursor.y = frame_info.PointerPosition.Position.y;
                }
            }
            if frame_info.PointerShapeBufferSize > 0 {
                mouse_updated = true;
                let needed = frame_info.PointerShapeBufferSize as usize;
                if self.pointer_raw_buf.len() < needed {
                    self.pointer_raw_buf.resize(needed, 0);
                }
                let mut required = 0u32;
                let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                if self
                    .duplication
                    .GetFramePointerShape(
                        needed as u32,
                        self.pointer_raw_buf.as_mut_ptr() as *mut _,
                        &mut required,
                        &mut shape_info,
                    )
                    .is_ok()
                {
                    convert_pointer_shape_to_bgra(
                        &self.pointer_raw_buf[..required as usize],
                        &shape_info,
                        &mut self.cursor,
                    );
                }
            }

            if !self.dxgi_cursor_seen || self.cursor.bgra.is_empty() {
                self.update_cursor_from_win32();
            }

            let Some(resource) = resource else {
                let _ = self.duplication.ReleaseFrame();
                return Ok(CaptureEvent::Timeout);
            };

            let texture: ID3D11Texture2D = match resource.cast() {
                Ok(tex) => tex,
                Err(e) => {
                    let _ = self.duplication.ReleaseFrame();
                    return Err(format!("Failed to cast desktop resource to ID3D11Texture2D: {e}"));
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);

            if desc.Width != self.info.width || desc.Height != self.info.height {
                let _ = self.duplication.ReleaseFrame();
                return Ok(CaptureEvent::ModeChanged);
            }

            let desktop_updated = frame_info.LastPresentTime != 0 || self.last_desktop_tex.is_none();
            if desktop_updated {
                self.ensure_cached_desktop_tex(&desc);
                if let Some(ref cached) = self.last_desktop_tex {
                    self.context.CopyResource(cached, &texture);
                }
            }

            let visibility_changed = self.cursor.visible != prev_visible;

            // Coalesce rapid cursor-only updates (> refresh_hz) so 1000Hz mice never flood the encoder
            if !desktop_updated && mouse_updated && !visibility_changed {
                if self.last_emit.elapsed() < self.min_cursor_interval {
                    self.cursor_dirty = true;
                    let _ = self.duplication.ReleaseFrame();
                    return Ok(CaptureEvent::Timeout);
                }
            }

            self.cursor_dirty = false;
            self.last_emit = Instant::now();

            Ok(CaptureEvent::Frame(AcquiredFrame {
                duplication: Some(&self.duplication),
                texture,
                cursor: &self.cursor,
            }))
        }
    }

    unsafe fn ensure_cached_desktop_tex(&mut self, src_desc: &D3D11_TEXTURE2D_DESC) {
        if self.last_desktop_tex.is_some() {
            return;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: src_desc.Width,
            Height: src_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        if self.device.CreateTexture2D(&desc, None, Some(&mut tex)).is_ok() {
            self.last_desktop_tex = tex;
        }
    }
    fn update_cursor_from_win32(&mut self) {
        unsafe {
            let mut ci = CURSORINFO {
                cbSize: size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_err() || ci.flags != CURSOR_SHOWING || ci.hCursor.is_invalid()
            {
                if !self.dxgi_cursor_seen {
                    self.cursor.visible = false;
                }
                return;
            }

            let rect = self.info.rect;
            let in_output = ci.ptScreenPos.x >= rect.left
                && ci.ptScreenPos.x < rect.right
                && ci.ptScreenPos.y >= rect.top
                && ci.ptScreenPos.y < rect.bottom;

            if !in_output {
                if !self.dxgi_cursor_seen {
                    self.cursor.visible = false;
                }
                return;
            }

            let hcur_raw = ci.hCursor.0 as isize;
            if hcur_raw != self.last_win32_hcursor || self.cursor.bgra.is_empty() {
                if let Some((w, h, hx, hy, bgra)) = extract_win32_cursor_bgra(HICON(ci.hCursor.0)) {
                    self.last_win32_hcursor = hcur_raw;
                    self.win32_hotspot_x = hx;
                    self.win32_hotspot_y = hy;
                    self.cursor.width = w;
                    self.cursor.height = h;
                    self.cursor.bgra = bgra;
                    self.cursor.version = self.cursor.version.wrapping_add(1);
                }
            }

            if !self.dxgi_cursor_seen {
                self.cursor.visible = true;
                self.cursor.x = ci.ptScreenPos.x - rect.left - self.win32_hotspot_x;
                self.cursor.y = ci.ptScreenPos.y - rect.top - self.win32_hotspot_y;
            }
        }
    }
}

unsafe fn extract_win32_cursor_bgra(hicon: HICON) -> Option<(u32, u32, i32, i32, Vec<u8>)> {
    let mut ii = ICONINFO::default();
    if GetIconInfo(hicon, &mut ii).is_err() {
        return None;
    }

    let result = (|| {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }

        let extracted = if !ii.hbmColor.is_invalid() {
            let mut bm = BITMAP::default();
            if GetObjectW(
                ii.hbmColor,
                size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut _),
            ) == 0
            {
                let _ = ReleaseDC(None, dc);
                return None;
            }
            let w = bm.bmWidth.max(0) as u32;
            let h = bm.bmHeight.abs() as u32;
            if w == 0 || h == 0 {
                let _ = ReleaseDC(None, dc);
                return None;
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let rows = GetDIBits(
                dc,
                ii.hbmColor,
                0,
                h,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if rows == 0 {
                let _ = ReleaseDC(None, dc);
                return None;
            }

            // If all alpha bytes are 0 (non-alpha color cursor), derive alpha from hbmMask
            let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
            if !has_alpha && !ii.hbmMask.is_invalid() {
                let mut mask_bgra = vec![0u8; (w * h * 4) as usize];
                if GetDIBits(
                    dc,
                    ii.hbmMask,
                    0,
                    h,
                    Some(mask_bgra.as_mut_ptr() as *mut _),
                    &mut bmi,
                    DIB_RGB_COLORS,
                ) != 0
                {
                    for (px, m) in bgra.chunks_exact_mut(4).zip(mask_bgra.chunks_exact(4)) {
                        px[3] = if m[0] == 0 { 255 } else { 0 };
                    }
                }
            }
            let _ = ReleaseDC(None, dc);
            Some((w, h, ii.xHotspot as i32, ii.yHotspot as i32, bgra))
        } else if !ii.hbmMask.is_invalid() {
            // Monochrome cursor: top half = AND mask, bottom half = XOR mask
            let mut bm = BITMAP::default();
            if GetObjectW(
                ii.hbmMask,
                size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut _),
            ) == 0
            {
                let _ = ReleaseDC(None, dc);
                return None;
            }
            let w = bm.bmWidth.max(0) as u32;
            let full_h = bm.bmHeight.abs() as u32;
            let h = full_h / 2;
            if w == 0 || h == 0 {
                let _ = ReleaseDC(None, dc);
                return None;
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(full_h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut full = vec![0u8; (w * full_h * 4) as usize];
            let rows = GetDIBits(
                dc,
                ii.hbmMask,
                0,
                full_h,
                Some(full.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = ReleaseDC(None, dc);
            if rows == 0 {
                return None;
            }

            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let half_bytes = (w * h * 4) as usize;
            for i in 0..(w * h) as usize {
                let and_on = full[i * 4] != 0;
                let xor_on = full[half_bytes + i * 4] != 0;
                let px = match (and_on, xor_on) {
                    (true, false) => [0, 0, 0, 0],
                    (false, false) => [0, 0, 0, 255],
                    (false, true) => [255, 255, 255, 255],
                    (true, true) => [235, 235, 235, 255],
                };
                bgra[i * 4..i * 4 + 4].copy_from_slice(&px);
            }
            Some((w, h, ii.xHotspot as i32, ii.yHotspot as i32, bgra))
        } else {
            let _ = ReleaseDC(None, dc);
            None
        };

        extracted
    })();

    if !ii.hbmColor.is_invalid() {
        let _ = DeleteObject(ii.hbmColor);
    }
    if !ii.hbmMask.is_invalid() {
        let _ = DeleteObject(ii.hbmMask);
    }
    result
}

fn convert_pointer_shape_to_bgra(
    raw: &[u8],
    info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    cursor: &mut CursorState,
) {
    let w = info.Width as usize;
    let pitch = info.Pitch as usize;
    if w == 0 || pitch == 0 {
        return;
    }

    match info.Type {
        x if x == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 => {
            let h = info.Height as usize;
            if h == 0 || raw.len() < h * pitch {
                return;
            }
            cursor.bgra.resize(w * h * 4, 0);
            for y in 0..h {
                let src = &raw[y * pitch..y * pitch + w * 4];
                let dst = &mut cursor.bgra[y * w * 4..(y + 1) * w * 4];
                dst.copy_from_slice(src);
            }
            cursor.width = w as u32;
            cursor.height = h as u32;
            cursor.version = cursor.version.wrapping_add(1);
        }
        x if x == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 => {
            let h = (info.Height / 2) as usize;
            if h == 0 || raw.len() < h * 2 * pitch {
                return;
            }
            cursor.bgra.resize(w * h * 4, 0);
            let xor_base = h * pitch;
            for y in 0..h {
                for x_px in 0..w {
                    let mask = 0x80u8 >> (x_px & 7);
                    let byte_idx = x_px >> 3;
                    let and_bit = (raw[y * pitch + byte_idx] & mask) != 0;
                    let xor_bit = (raw[xor_base + y * pitch + byte_idx] & mask) != 0;
                    let px = match (and_bit, xor_bit) {
                        (true, false) => [0, 0, 0, 0],           // transparent
                        (false, false) => [0, 0, 0, 255],        // black
                        (false, true) => [255, 255, 255, 255],   // white
                        (true, true) => [235, 235, 235, 255],    // XOR (e.g., I-beam) -> visible light
                    };
                    let dst = (y * w + x_px) * 4;
                    cursor.bgra[dst..dst + 4].copy_from_slice(&px);
                }
            }
            cursor.width = w as u32;
            cursor.height = h as u32;
            cursor.version = cursor.version.wrapping_add(1);
        }
        x if x == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 => {
            let h = info.Height as usize;
            if h == 0 || raw.len() < h * pitch {
                return;
            }
            cursor.bgra.resize(w * h * 4, 0);
            for y in 0..h {
                for x_px in 0..w {
                    let src = y * pitch + x_px * 4;
                    let dst = (y * w + x_px) * 4;
                    let b = raw[src];
                    let g = raw[src + 1];
                    let r = raw[src + 2];
                    let mask = raw[src + 3];
                    let px = if mask == 0 {
                        [b, g, r, 255]
                    } else if b == 0 && g == 0 && r == 0 {
                        [0, 0, 0, 0]
                    } else {
                        [b, g, r, 255]
                    };
                    cursor.bgra[dst..dst + 4].copy_from_slice(&px);
                }
            }
            cursor.width = w as u32;
            cursor.height = h as u32;
            cursor.version = cursor.version.wrapping_add(1);
        }
        _ => {}
    }
}

fn utf16_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn query_refresh_hz(device_name: &[u16]) -> Option<u32> {
    query_mode_w(device_name).map(|(_, _, hz)| hz)
}

fn query_mode_w(device_name: &[u16]) -> Option<(u32, u32, u32)> {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = EnumDisplaySettingsW(
            windows::core::PCWSTR(device_name.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
        );
        if ok.as_bool() && dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0 {
            let hz = if dm.dmDisplayFrequency > 1 {
                dm.dmDisplayFrequency
            } else {
                60
            };
            Some((dm.dmPelsWidth, dm.dmPelsHeight, hz))
        } else {
            None
        }
    }
}
