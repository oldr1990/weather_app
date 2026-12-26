//! Hardware-only GPU video encoder using D3D11 VideoProcessor (BGRA -> NV12 in VRAM)
//! + Windows Media Foundation Hardware MFT (AMD Radeon 890M VCN 4.0 / NVENC / QSV).
//!
//! Strict constraints:
//! - Hardware MFTs ONLY (`MFT_ENUM_FLAG_HARDWARE`); never falls back to CPU software encoding.
//! - Zero CPU pixel copies (captured DXGI BGRA texture -> GPU VideoProcessor -> NV12 VRAM texture -> MFT).
//! - Ultra Low Latency mode, 0 B-frames, CBR 120 Mbps default, raw Annex-B NAL output with SPS/PPS on every IDR.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::time::Instant;

use windows::core::{s, Interface, GUID, PROPVARIANT, VARIANT};
use windows::Win32::Foundation::{E_NOTIMPL, RECT};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VIEWPORT, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_LowDelayVBR,
    eAVEncH264VProfile_High, eAVEncH265VProfile_Main_420_8, ICodecAPI, IMFActivate,
    IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType, IMFSample,
    IMFTransform, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFStartup, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFMediaType_Video,
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncH264CABACEnable,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoMaxQP, CODECAPI_AVEncVideoMinQP,
    CODECAPI_AVLowLatencyMode, METransformHaveOutput, METransformNeedInput, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFSTARTUP_LITE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NONE,
    MF_EVENT_FLAG_NO_WAIT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;

use crate::capture::CursorState;
use crate::protocol::{
    inspect_annex_b, needs_4byte_start_code_normalization, normalize_annex_b_4byte, VideoCodec,
};

const NV12_POOL_SIZE: usize = 6;

const CURSOR_HLSL: &str = r#"
struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id & 1) ? 1.0 : 0.0, (id & 2) ? 1.0 : 0.0);
    o.uv = uv;
    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    return o;
}

Texture2D<float4> gCursor : register(t0);
SamplerState gSamp : register(s0);

float4 PSMain(VSOut i) : SV_Target {
    return gCursor.Sample(gSamp, i.uv);
}
"#;

struct CursorCompositor {
    composite_tex: ID3D11Texture2D,
    composite_rtv: ID3D11RenderTargetView,
    composite_vp_view: ID3D11VideoProcessorInputView,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    blend: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    cursor_tex: Option<ID3D11Texture2D>,
    cursor_srv: Option<ID3D11ShaderResourceView>,
    cursor_w: u32,
    cursor_h: u32,
    cursor_version: u64,
}

#[derive(Debug, Clone)]
pub struct EncodedUnit {
    /// If present, send as a `0x02` Config packet before the video frame.
    pub new_codec_config: Option<Vec<u8>>,
    /// Raw Annex-B NAL unit(s) to send as `0x01` Video packet (SPS/PPS guaranteed before IDR).
    pub video_nals: Vec<u8>,
}

pub struct HardwareEncoder {
    codec: VideoCodec,
    encoder_name: String,
    width: u32,
    height: u32,
    fps: u32,
    start_time: Instant,
    last_sample_time_100ns: i64,

    // GPU BGRA -> NV12 converter + D3D11 2D hardware cursor compositor (zero CPU frame copies)
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    video_enum: ID3D11VideoProcessorEnumerator,
    video_processor: ID3D11VideoProcessor,
    nv12_pool: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    nv12_slot: usize,
    cursor_comp: Option<CursorCompositor>,

    // Media Foundation Hardware MFT
    _dxgi_manager: IMFDXGIDeviceManager,
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    event_gen: Option<IMFMediaEventGenerator>,
    is_async: bool,
    mft_provides_samples: bool,
    output_buf_size: u32,
    pending_need_input: usize,

    // Cached SPS/PPS (or VPS/SPS/PPS) Annex-B bytes
    cached_config: Vec<u8>,
    config_sent: bool,
}

pub fn init_media_foundation() -> Result<(), String> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| format!("MFStartup failed: {e}")) }
}

impl HardwareEncoder {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let fps = fps.clamp(30, 240);
        // Hardware encoders require even dimensions for NV12 4:2:0
        let enc_width = width & !1;
        let enc_height = height & !1;
        if enc_width == 0 || enc_height == 0 {
            return Err(format!("Invalid capture resolution: {width}x{height}"));
        }

        unsafe {
            // 1. Setup GPU-only D3D11 VideoProcessor for BGRA -> NV12 in VRAM
            let video_device: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| format!("GPU does not expose ID3D11VideoDevice: {e}"))?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .map_err(|e| format!("Context does not expose ID3D11VideoContext: {e}"))?;

            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputWidth: enc_width,
                InputHeight: enc_height,
                OutputWidth: enc_width,
                OutputHeight: enc_height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                ..Default::default()
            };
            let video_enum = video_device
                .CreateVideoProcessorEnumerator(&content_desc)
                .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
            let video_processor = video_device
                .CreateVideoProcessor(&video_enum, 0)
                .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;
            let cursor_comp = match CursorCompositor::new(
                device,
                &video_device,
                &video_enum,
                enc_width,
                enc_height,
            ) {
                Ok(c) => Some(c),
                Err(e) => {
                    eprintln!("[ENC] Warning: GPU cursor compositor init failed: {e}");
                    None
                }
            };

            let mut nv12_pool = Vec::with_capacity(NV12_POOL_SIZE);
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: enc_width,
                Height: enc_height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };

            let pov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };

            for _ in 0..NV12_POOL_SIZE {
                let mut tex = None;
                device
                    .CreateTexture2D(&tex_desc, None, Some(&mut tex))
                    .map_err(|e| format!("CreateTexture2D(NV12) failed: {e}"))?;
                let tex = tex.ok_or("CreateTexture2D(NV12) returned null")?;
                let mut pov = None;
                video_device
                    .CreateVideoProcessorOutputView(&tex, &video_enum, &pov_desc, Some(&mut pov))
                    .map_err(|e| format!("CreateVideoProcessorOutputView failed: {e}"))?;
                let pov = pov.ok_or("CreateVideoProcessorOutputView returned null")?;
                nv12_pool.push((tex, pov));
            }

            // 2. Create MF DXGI Device Manager bound to the same D3D11 GPU device
            let mut reset_token = 0u32;
            let mut dxgi_manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)
                .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
            let dxgi_manager = dxgi_manager.ok_or("MFCreateDXGIDeviceManager returned null")?;
            dxgi_manager
                .ResetDevice(device, reset_token)
                .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

            // 3. Enumerate HARDWARE-ONLY Media Foundation Video Encoder MFTs
            let out_subtype = match codec {
                VideoCodec::H264 => MFVideoFormat_H264,
                VideoCodec::Hevc => MFVideoFormat_HEVC,
            };
            let output_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: out_subtype,
            };

            let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&output_info),
                &mut activates_ptr,
                &mut count,
            )
            .map_err(|e| format!("MFTEnumEx(HARDWARE) failed: {e}"))?;

            if count == 0 || activates_ptr.is_null() {
                return Err(format!(
                    "No hardware {:?} Media Foundation encoder found on this GPU (CPU software fallback is strictly forbidden).",
                    codec
                ));
            }

            let activates_slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            let mut selected_mft: Option<IMFTransform> = None;
            let mut selected_name = String::new();
            let mut last_err = String::new();

            for activate_opt in activates_slice {
                let Some(activate) = activate_opt else {
                    continue;
                };
                let name = get_activate_friendly_name(activate);
                match activate.ActivateObject::<IMFTransform>() {
                    Ok(mft) => {
                        match configure_mft(
                            &mft,
                            &dxgi_manager,
                            codec,
                            out_subtype,
                            enc_width,
                            enc_height,
                            fps,
                            bitrate_bps,
                        ) {
                            Ok(()) => {
                                selected_mft = Some(mft);
                                selected_name = name;
                                break;
                            }
                            Err(e) => {
                                last_err = format!("{name}: {e}");
                                let _ = activate.ShutdownObject();
                            }
                        }
                    }
                    Err(e) => {
                        last_err = format!("{name} ActivateObject failed: {e}");
                    }
                }
            }

            // Release activate array memory allocated by MFTEnumEx
            for activate_opt in activates_slice {
                if let Some(a) = activate_opt {
                    std::ptr::drop_in_place(a as *const IMFActivate as *mut IMFActivate);
                }
            }
            CoTaskMemFree(Some(activates_ptr as *const c_void));

            let mft = selected_mft.ok_or_else(|| {
                format!(
                    "Failed to initialize any hardware {:?} encoder MFT. Last error: {last_err}",
                    codec
                )
            })?;

            eprintln!(
                "[ENC] Hardware MFT active: {selected_name} ({:?} {}x{} @ {}Hz, {:.1} Mbps, 0 B-frames, Ultra-Low-Latency)",
                codec,
                enc_width,
                enc_height,
                fps,
                bitrate_bps as f64 / 1_000_000.0
            );

            let is_async = mft
                .GetAttributes()
                .ok()
                .and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).ok())
                .unwrap_or(0)
                != 0;
            let event_gen = if is_async {
                Some(
                    mft.cast::<IMFMediaEventGenerator>()
                        .map_err(|e| format!("Async MFT missing IMFMediaEventGenerator: {e}"))?,
                )
            } else {
                None
            };

            let codec_api = mft.cast::<ICodecAPI>().ok();

            let out_stream_info = mft
                .GetOutputStreamInfo(0)
                .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
            let mft_provides_samples =
                (out_stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let output_buf_size = out_stream_info.cbSize.max(2 * 1024 * 1024);

            // Try to extract pre-populated SPS/PPS from output media type if the MFT exposes it
            let mut cached_config = Vec::new();
            if let Ok(cur_out) = mft.GetOutputCurrentType(0) {
                if let Ok(len) = cur_out.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    if len > 0 {
                        let mut blob = vec![0u8; len as usize];
                        if cur_out
                            .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)
                            .is_ok()
                        {
                            cached_config = if needs_4byte_start_code_normalization(&blob) {
                                normalize_annex_b_4byte(&blob)
                            } else {
                                blob
                            };
                        }
                    }
                }
            }

            // Start streaming
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| format!("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed: {e}"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| format!("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed: {e}"))?;

            let enc = Self {
                codec,
                encoder_name: selected_name,
                width: enc_width,
                height: enc_height,
                fps,
                start_time: Instant::now(),
                last_sample_time_100ns: -1,
                device: device.clone(),
                context: context.clone(),
                video_device,
                video_context,
                video_enum,
                video_processor,
                nv12_pool,
                nv12_slot: 0,
                cursor_comp,
                _dxgi_manager: dxgi_manager,
                mft,
                codec_api,
                event_gen,
                is_async,
                mft_provides_samples,
                output_buf_size,
                pending_need_input: 0,
                cached_config,
                config_sent: false,
            };
            enc.force_keyframe();
            Ok(enc)
        }
    }

    pub fn name(&self) -> &str {
        &self.encoder_name
    }

    pub fn cached_config(&self) -> Option<&[u8]> {
        if self.cached_config.is_empty() {
            None
        } else {
            Some(&self.cached_config)
        }
    }

    pub fn mark_config_unsent(&mut self) {
        self.config_sent = false;
    }

    pub fn force_keyframe(&self) {
        if let Some(ref api) = self.codec_api {
            unsafe {
                let v = VARIANT::from(1u32);
                let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &v);
            }
        }
    }

    /// GPU-converts the captured DXGI BGRA texture (+ optional D3D11 GPU cursor composite)
    /// into NV12 in VRAM and encodes it immediately.
    /// Returns zero or more encoded Annex-B access units (normally 1 per call in zero-latency mode).
    pub fn encode_frame(
        &mut self,
        bgra_texture: &ID3D11Texture2D,
        cursor: &CursorState,
    ) -> Result<Vec<EncodedUnit>, String> {
        unsafe {
            // 1. If cursor is visible, alpha-blend cursor onto VRAM BGRA copy via D3D11 quad
            let slot = self.nv12_slot;
            self.nv12_slot = (self.nv12_slot + 1) % self.nv12_pool.len();

            let input_view: ID3D11VideoProcessorInputView = if let Some(ref mut comp) =
                self.cursor_comp
            {
                if cursor.visible
                    && cursor.width > 0
                    && cursor.height > 0
                    && !cursor.bgra.is_empty()
                {
                    comp.composite(&self.device, &self.context, bgra_texture, cursor)?;
                } else {
                    self.context.CopyResource(&comp.composite_tex, bgra_texture);
                }
                comp.composite_vp_view.clone()
            } else {
                create_vp_input_view(&self.video_device, &self.video_enum, bgra_texture)?
            };

            let rect = RECT {
                left: 0,
                top: 0,
                right: self.width as i32,
                bottom: self.height as i32,
            };
            self.video_context
                .VideoProcessorSetStreamSourceRect(&self.video_processor, 0, true, Some(&rect));
            self.video_context
                .VideoProcessorSetStreamDestRect(&self.video_processor, 0, true, Some(&rect));
            self.video_context
                .VideoProcessorSetOutputTargetRect(&self.video_processor, true, Some(&rect));

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(input_view)),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            }];

            let blt_res = self.video_context.VideoProcessorBlt(
                &self.video_processor,
                &self.nv12_pool[slot].1,
                0,
                &streams,
            );
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt_res.map_err(|e| format!("VideoProcessorBlt (BGRA->NV12) failed: {e}"))?;

            // Flush D3D11 immediate context so GPU cursor draw + BGRA->NV12 blit is submitted
            // before the hardware video encode engine reads nv12_pool[slot]
            self.context.Flush();

            // 2. Wrap GPU NV12 texture in an IMFSample (zero CPU copy)
            let media_buf: IMFMediaBuffer = MFCreateDXGISurfaceBuffer(
                &ID3D11Texture2D::IID,
                &self.nv12_pool[slot].0,
                0,
                false,
            )
            .map_err(|e| format!("MFCreateDXGISurfaceBuffer failed: {e}"))?;

            let sample: IMFSample =
                MFCreateSample().map_err(|e| format!("MFCreateSample failed: {e}"))?;
            sample
                .AddBuffer(&media_buf)
                .map_err(|e| format!("IMFSample::AddBuffer failed: {e}"))?;

            let frame_duration_100ns = 10_000_000i64 / self.fps as i64;
            let now_100ns = (self.start_time.elapsed().as_nanos() / 100) as i64;
            let sample_time = now_100ns.max(self.last_sample_time_100ns + 1);
            self.last_sample_time_100ns = sample_time;
            let _ = sample.SetSampleTime(sample_time);
            let _ = sample.SetSampleDuration(frame_duration_100ns);

            let mut units = Vec::with_capacity(2);

            if self.is_async {
                // Wait until MFT signals METransformNeedInput, draining any ready outputs immediately
                while self.pending_need_input == 0 {
                    let event_type = self.next_async_event(false)?;
                    if event_type == METransformNeedInput.0 as u32 {
                        self.pending_need_input += 1;
                    } else if event_type == METransformHaveOutput.0 as u32 {
                        if let Some(u) = self.pull_output_sample()? {
                            units.push(u);
                        }
                    }
                }

                self.pending_need_input -= 1;
                self.mft
                    .ProcessInput(0, &sample, 0)
                    .map_err(|e| format!("Async MFT ProcessInput failed: {e}"))?;

                // Immediately pump output events so we emit the encoded frame with minimal latency
                // Wait for either METransformHaveOutput or another METransformNeedInput
                let mut got_output = !units.is_empty();
                for _ in 0..8 {
                    let no_wait = got_output;
                    match self.next_async_event(no_wait) {
                        Ok(et) if et == METransformHaveOutput.0 as u32 => {
                            if let Some(u) = self.pull_output_sample()? {
                                units.push(u);
                                got_output = true;
                            }
                        }
                        Ok(et) if et == METransformNeedInput.0 as u32 => {
                            self.pending_need_input += 1;
                            if !got_output {
                                // Encoder wants a 2nd frame before first output (normal 1-frame pipeline startup)
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(_) if no_wait => break,
                        Err(e) => return Err(e),
                    }
                }
            } else {
                // Synchronous Hardware MFT path
                self.mft
                    .ProcessInput(0, &sample, 0)
                    .map_err(|e| format!("Sync MFT ProcessInput failed: {e}"))?;
                while let Some(u) = self.pull_output_sample()? {
                    units.push(u);
                }
            }

            Ok(units)
        }
    }

    unsafe fn next_async_event(&self, no_wait: bool) -> Result<u32, String> {
        let gen = self
            .event_gen
            .as_ref()
            .ok_or("Missing IMFMediaEventGenerator")?;
        let flags = if no_wait {
            MF_EVENT_FLAG_NO_WAIT
        } else {
            MF_EVENT_FLAG_NONE
        };
        let event = gen
            .GetEvent(flags)
            .map_err(|e| format!("IMFMediaEventGenerator::GetEvent failed: {e}"))?;
        event
            .GetType()
            .map_err(|e| format!("IMFMediaEvent::GetType failed: {e}"))
    }

    unsafe fn pull_output_sample(&mut self) -> Result<Option<EncodedUnit>, String> {
        let provided_sample = if self.mft_provides_samples {
            None
        } else {
            let s = MFCreateSample().map_err(|e| format!("MFCreateSample(out) failed: {e}"))?;
            let b = MFCreateMemoryBuffer(self.output_buf_size)
                .map_err(|e| format!("MFCreateMemoryBuffer failed: {e}"))?;
            s.AddBuffer(&b)
                .map_err(|e| format!("AddBuffer(out) failed: {e}"))?;
            Some(s)
        };

        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(provided_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        let res = self.mft.ProcessOutput(0, &mut out_buf, &mut status);
        let [out_slot] = out_buf;
        let sample_opt = ManuallyDrop::into_inner(out_slot.pSample);
        let _events_opt = ManuallyDrop::into_inner(out_slot.pEvents);

        match res {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // Re-apply output type on format change notification
                if let Ok(new_type) = self.mft.GetOutputAvailableType(0, 0) {
                    let _ = self.mft.SetOutputType(0, &new_type, 0);
                }
                return Ok(None);
            }
            Err(e) => return Err(format!("MFT ProcessOutput failed: {e}")),
        }

        let Some(sample) = sample_opt else {
            return Ok(None);
        };

        let contiguous: IMFMediaBuffer = sample
            .ConvertToContiguousBuffer()
            .map_err(|e| format!("ConvertToContiguousBuffer failed: {e}"))?;

        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        let mut current_len = 0u32;
        contiguous
            .Lock(&mut data_ptr, None, Some(&mut current_len))
            .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;

        let raw = if current_len > 0 && !data_ptr.is_null() {
            std::slice::from_raw_parts(data_ptr, current_len as usize).to_vec()
        } else {
            Vec::new()
        };
        let _ = contiguous.Unlock();

        if raw.is_empty() {
            return Ok(None);
        }

        let normalized = if needs_4byte_start_code_normalization(&raw) {
            normalize_annex_b_4byte(&raw)
        } else {
            raw
        };

        let inspection = inspect_annex_b(&normalized, self.codec);
        let mut new_codec_config = None;

        if inspection.has_config && !inspection.config_nals.is_empty() {
            if self.cached_config != inspection.config_nals || !self.config_sent {
                self.cached_config = inspection.config_nals;
                new_codec_config = Some(self.cached_config.clone());
                self.config_sent = true;
            }
        } else if !self.config_sent && !self.cached_config.is_empty() {
            new_codec_config = Some(self.cached_config.clone());
            self.config_sent = true;
        }

        // Guarantee SPS/PPS (and VPS for HEVC) is prepended before every IDR frame
        let video_nals = if inspection.has_idr && !inspection.has_config && !self.cached_config.is_empty() {
            let mut combined = Vec::with_capacity(self.cached_config.len() + normalized.len());
            combined.extend_from_slice(&self.cached_config);
            combined.extend_from_slice(&normalized);
            combined
        } else {
            normalized
        };

        Ok(Some(EncodedUnit {
            new_codec_config,
            video_nals,
        }))
    }
}

impl Drop for HardwareEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn configure_mft(
    mft: &IMFTransform,
    dxgi_manager: &IMFDXGIDeviceManager,
    codec: VideoCodec,
    out_subtype: GUID,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<(), String> {
    // Unlock async hardware MFT if required (AMD AMF / NVENC / QSV MFTs are async)
    if let Ok(attrs) = mft.GetAttributes() {
        if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(|e| format!("Failed to unlock async MFT: {e}"))?;
        }
    }

    // Bind D3D11 DXGI Device Manager so encoding stays 100% in GPU VRAM
    let mgr_unk: windows::core::IUnknown = dxgi_manager
        .cast()
        .map_err(|e| format!("Cast IMFDXGIDeviceManager to IUnknown failed: {e}"))?;
    match mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_unk.as_raw() as usize) {
        Ok(()) => {}
        Err(e) if e.code() == E_NOTIMPL => {
            return Err("Hardware MFT does not support D3D11 DXGI Device Manager".to_string());
        }
        Err(e) => return Err(format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}")),
    }

    // Configure Ultra-Low-Latency / 0 B-frames / CBR via ICodecAPI before type negotiation
    apply_low_latency_codec_api(mft, codec, fps, bitrate_bps);

    // Output media type (raw Annex-B H.264 / HEVC)
    let out_type: IMFMediaType =
        MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(out) failed: {e}"))?;
    out_type
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| format!("SetGUID major out failed: {e}"))?;
    out_type
        .SetGUID(&MF_MT_SUBTYPE, &out_subtype)
        .map_err(|e| format!("SetGUID subtype out failed: {e}"))?;
    out_type
        .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
        .map_err(|e| format!("SetUINT32 bitrate failed: {e}"))?;
    out_type
        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
        .map_err(|e| format!("SetUINT64 frame size out failed: {e}"))?;
    out_type
        .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
        .map_err(|e| format!("SetUINT64 frame rate out failed: {e}"))?;
    out_type
        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        .map_err(|e| format!("SetUINT32 interlace out failed: {e}"))?;

    let profile = match codec {
        VideoCodec::H264 => eAVEncH264VProfile_High.0 as u32,
        VideoCodec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
    };
    let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile);

    mft.SetOutputType(0, &out_type, 0)
        .map_err(|e| format!("SetOutputType failed: {e}"))?;

    // Input media type (NV12 in GPU VRAM)
    let in_type: IMFMediaType =
        MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(in) failed: {e}"))?;
    in_type
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| format!("SetGUID major in failed: {e}"))?;
    in_type
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| format!("SetGUID subtype NV12 failed: {e}"))?;
    in_type
        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
        .map_err(|e| format!("SetUINT64 frame size in failed: {e}"))?;
    in_type
        .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
        .map_err(|e| format!("SetUINT64 frame rate in failed: {e}"))?;
    in_type
        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        .map_err(|e| format!("SetUINT32 interlace in failed: {e}"))?;

    mft.SetInputType(0, &in_type, 0)
        .map_err(|e| format!("SetInputType(NV12) failed: {e}"))?;

    // Re-apply ICodecAPI settings after media types (some AMD/NVIDIA drivers reset defaults on SetInputType)
    apply_low_latency_codec_api(mft, codec, fps, bitrate_bps);

    Ok(())
}

unsafe fn apply_low_latency_codec_api(
    mft: &IMFTransform,
    codec: VideoCodec,
    fps: u32,
    bitrate_bps: u32,
) {
    let Ok(api) = mft.cast::<ICodecAPI>() else {
        return;
    };

    // Ultra Low Latency mode = TRUE
    let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));

    // Strict IPPP structure: 0 B-frames
    let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));

    // CBR rate control (fallback to LowDelayVBR if driver prefers it)
    let cbr = VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32);
    if api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &cbr).is_err() {
        let ldvbr = VARIANT::from(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
        let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &ldvbr);
    }

    let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate_bps));
    let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(bitrate_bps));

    // Minimal VBV buffer (~2 frames worth of bits) — tight low latency without starving P-frame residuals
    let vbv_bits = ((bitrate_bps / fps.max(1)) * 2).max(500_000);
    let _ = api.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(vbv_bits));

    // Keep QP tight so moving cursor shadows never leave ghost/residual blocks on flat backgrounds
    let _ = api.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(95u32));
    let _ = api.SetValue(&CODECAPI_AVEncVideoMinQP, &VARIANT::from(10u32));
    let _ = api.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(22u32));

    // 1-second IDR refresh (cleanly resets any subtle YUV420 residual without visible flash)
    let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps));

    if codec == VideoCodec::H264 {
        let _ = api.SetValue(&CODECAPI_AVEncH264CABACEnable, &VARIANT::from(true));
    }
}

unsafe fn get_activate_friendly_name(activate: &IMFActivate) -> String {
    let mut len = 0u32;
    if activate
        .GetStringLength(&windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute)
        .map(|l| {
            len = l;
            l > 0
        })
        .unwrap_or(false)
    {
        let mut buf = vec![0u16; (len + 1) as usize];
        if activate
            .GetString(
                &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                &mut buf,
                None,
            )
            .is_ok()
        {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return String::from_utf16_lossy(&buf[..end]);
        }
    }
    let _ = PROPVARIANT::default();
    "Hardware MFT".to_string()
}

#[inline]
fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

unsafe fn create_vp_input_view(
    video_device: &ID3D11VideoDevice,
    video_enum: &ID3D11VideoProcessorEnumerator,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11VideoProcessorInputView, String> {
    let piv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPIV {
                MipSlice: 0,
                ArraySlice: 0,
            },
        },
    };
    let mut view = None;
    video_device
        .CreateVideoProcessorInputView(texture, video_enum, &piv_desc, Some(&mut view))
        .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;
    view.ok_or_else(|| "CreateVideoProcessorInputView returned null".to_string())
}

impl CursorCompositor {
    unsafe fn new(
        device: &ID3D11Device,
        video_device: &ID3D11VideoDevice,
        video_enum: &ID3D11VideoProcessorEnumerator,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut composite_tex = None;
        device
            .CreateTexture2D(&tex_desc, None, Some(&mut composite_tex))
            .map_err(|e| format!("CreateTexture2D(composite) failed: {e}"))?;
        let composite_tex = composite_tex.ok_or("CreateTexture2D(composite) returned null")?;

        let mut composite_rtv = None;
        device
            .CreateRenderTargetView(&composite_tex, None, Some(&mut composite_rtv))
            .map_err(|e| format!("CreateRenderTargetView(composite) failed: {e}"))?;
        let composite_rtv = composite_rtv.ok_or("CreateRenderTargetView returned null")?;

        let composite_vp_view = create_vp_input_view(video_device, video_enum, &composite_tex)?;

        let vs_blob = compile_hlsl(CURSOR_HLSL, s!("VSMain"), s!("vs_5_0"))?;
        let ps_blob = compile_hlsl(CURSOR_HLSL, s!("PSMain"), s!("ps_5_0"))?;

        let vs_bytes =
            std::slice::from_raw_parts(vs_blob.GetBufferPointer() as *const u8, vs_blob.GetBufferSize());
        let ps_bytes =
            std::slice::from_raw_parts(ps_blob.GetBufferPointer() as *const u8, ps_blob.GetBufferSize());

        let mut vs = None;
        device
            .CreateVertexShader(vs_bytes, None, Some(&mut vs))
            .map_err(|e| format!("CreateVertexShader failed: {e}"))?;
        let vs = vs.ok_or("CreateVertexShader returned null")?;

        let mut ps = None;
        device
            .CreatePixelShader(ps_bytes, None, Some(&mut ps))
            .map_err(|e| format!("CreatePixelShader failed: {e}"))?;
        let ps = ps.ok_or("CreatePixelShader returned null")?;

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_SRC_ALPHA,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_ZERO,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend = None;
        device
            .CreateBlendState(&blend_desc, Some(&mut blend))
            .map_err(|e| format!("CreateBlendState failed: {e}"))?;
        let blend = blend.ok_or("CreateBlendState returned null")?;

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: false.into(),
            ..Default::default()
        };
        let mut rasterizer = None;
        device
            .CreateRasterizerState(&rast_desc, Some(&mut rasterizer))
            .map_err(|e| format!("CreateRasterizerState failed: {e}"))?;
        let rasterizer = rasterizer.ok_or("CreateRasterizerState returned null")?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ..Default::default()
        };
        let mut sampler = None;
        device
            .CreateSamplerState(&samp_desc, Some(&mut sampler))
            .map_err(|e| format!("CreateSamplerState failed: {e}"))?;
        let sampler = sampler.ok_or("CreateSamplerState returned null")?;

        Ok(Self {
            composite_tex,
            composite_rtv,
            composite_vp_view,
            vs,
            ps,
            blend,
            rasterizer,
            sampler,
            cursor_tex: None,
            cursor_srv: None,
            cursor_w: 0,
            cursor_h: 0,
            cursor_version: 0,
        })
    }

    unsafe fn composite(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        desktop_tex: &ID3D11Texture2D,
        cursor: &CursorState,
    ) -> Result<(), String> {
        // Upload new cursor texture only when shape changes
        if self.cursor_version != cursor.version
            || self.cursor_w != cursor.width
            || self.cursor_h != cursor.height
            || self.cursor_srv.is_none()
        {
            if self.cursor_w != cursor.width
                || self.cursor_h != cursor.height
                || self.cursor_tex.is_none()
            {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: cursor.width,
                    Height: cursor.height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut tex = None;
                device
                    .CreateTexture2D(&desc, None, Some(&mut tex))
                    .map_err(|e| format!("CreateTexture2D(cursor) failed: {e}"))?;
                let tex = tex.ok_or("CreateTexture2D(cursor) returned null")?;

                let mut srv = None;
                device
                    .CreateShaderResourceView(&tex, None, Some(&mut srv))
                    .map_err(|e| format!("CreateShaderResourceView(cursor) failed: {e}"))?;

                self.cursor_tex = Some(tex);
                self.cursor_srv = srv;
                self.cursor_w = cursor.width;
                self.cursor_h = cursor.height;
            }

            if let Some(ref tex) = self.cursor_tex {
                context.UpdateSubresource(
                    tex,
                    0,
                    None,
                    cursor.bgra.as_ptr() as *const c_void,
                    cursor.width * 4,
                    0,
                );
                self.cursor_version = cursor.version;
            }
        }

        // Fast VRAM-to-VRAM copy of captured desktop texture
        context.CopyResource(&self.composite_tex, desktop_tex);

        // Alpha-blend cursor quad directly at (cursor.x, cursor.y) via D3D11 viewport
        let rtvs = [Some(self.composite_rtv.clone())];
        let srvs = [self.cursor_srv.clone()];
        let samplers = [Some(self.sampler.clone())];
        let vp = D3D11_VIEWPORT {
            TopLeftX: cursor.x as f32,
            TopLeftY: cursor.y as f32,
            Width: cursor.width as f32,
            Height: cursor.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        context.OMSetRenderTargets(Some(&rtvs), None);
        context.OMSetBlendState(&self.blend, Some(&[0.0; 4]), u32::MAX);
        context.RSSetState(&self.rasterizer);
        context.RSSetViewports(Some(&[vp]));
        context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        context.IASetInputLayout(None);
        context.VSSetShader(&self.vs, None);
        context.PSSetShader(&self.ps, None);
        context.PSSetShaderResources(0, Some(&srvs));
        context.PSSetSamplers(0, Some(&samplers));
        context.Draw(4, 0);

        // Unbind RTV/SRV before VideoProcessorBlt reads composite_tex
        let empty_rtvs: [Option<ID3D11RenderTargetView>; 1] = [None];
        let empty_srvs: [Option<ID3D11ShaderResourceView>; 1] = [None];
        context.OMSetRenderTargets(Some(&empty_rtvs), None);
        context.PSSetShaderResources(0, Some(&empty_srvs));

        Ok(())
    }
}

unsafe fn compile_hlsl(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> Result<ID3DBlob, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let res = D3DCompile(
        source.as_ptr() as *const c_void,
        source.len(),
        None,
        None,
        None,
        entry,
        target,
        0,
        0,
        &mut code,
        Some(&mut errors),
    );
    if let Err(e) = res {
        let msg = errors
            .map(|b| {
                let slice = std::slice::from_raw_parts(
                    b.GetBufferPointer() as *const u8,
                    b.GetBufferSize(),
                );
                String::from_utf8_lossy(slice).into_owned()
            })
            .unwrap_or_default();
        return Err(format!("D3DCompile failed ({e}): {}", msg.trim()));
    }
    code.ok_or_else(|| "D3DCompile returned null blob".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_hlsl_shaders_compile() {
        unsafe {
            let vs = compile_hlsl(CURSOR_HLSL, s!("VSMain"), s!("vs_5_0"))
                .expect("VSMain HLSL compile failed");
            let ps = compile_hlsl(CURSOR_HLSL, s!("PSMain"), s!("ps_5_0"))
                .expect("PSMain HLSL compile failed");
            assert!(vs.GetBufferSize() > 0);
            assert!(ps.GetBufferSize() > 0);
        }
    }
}
