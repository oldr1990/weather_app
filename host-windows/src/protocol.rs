//! Binary wire protocol framing (Big-Endian) and Annex-B NAL unit inspection.
//! Strictly follows `architecture_spec.md`.

pub const PACKET_TYPE_VIDEO_NAL: u8 = 0x01;
pub const PACKET_TYPE_CODEC_CONFIG: u8 = 0x02;
pub const PACKET_TYPE_AUDIO_PCM: u8 = 0x03;
pub const PACKET_TYPE_TOUCH_INPUT: u8 = 0x10;

pub const TOUCH_PACKET_SIZE: usize = 17;

pub const ACTION_DOWN: u8 = 0;
pub const ACTION_MOVE: u8 = 1;
pub const ACTION_UP: u8 = 2;
pub const ACTION_HOVER: u8 = 3;

pub const TOOL_FINGER: u8 = 1;
pub const TOOL_STYLUS: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy)]
pub struct TouchPacket {
    pub action: u8,
    pub tool_type: u8,
    pub pointer_id: u16,
    pub norm_x: f32,
    pub norm_y: f32,
    pub pressure: f32,
}

impl TouchPacket {
    pub fn decode(buf: &[u8; TOUCH_PACKET_SIZE]) -> Option<Self> {
        if buf[0] != PACKET_TYPE_TOUCH_INPUT {
            return None;
        }
        Some(Self {
            action: buf[1],
            tool_type: buf[2],
            pointer_id: u16::from_be_bytes([buf[3], buf[4]]),
            norm_x: f32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]),
            norm_y: f32::from_be_bytes([buf[9], buf[10], buf[11], buf[12]]),
            pressure: f32::from_be_bytes([buf[13], buf[14], buf[15], buf[16]]),
        })
    }
}

/// Builds a framed Host -> Client packet header `[uint32 BE payload_len][uint8 packet_type]`.
#[inline]
pub fn build_video_header(packet_type: u8, data_len: usize) -> [u8; 5] {
    let payload_len = (data_len + 1) as u32;
    let len_bytes = payload_len.to_be_bytes();
    [len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3], packet_type]
}

/// Summary of Annex-B NAL unit types found in an encoded access unit.
#[derive(Debug, Default)]
pub struct NalInspection {
    pub has_config: bool,
    pub has_idr: bool,
    pub config_nals: Vec<u8>,
}

/// Scans an Annex-B byte stream (`00 00 01` or `00 00 00 01` start codes),
/// identifies IDR slices, and extracts parameter-set NAL units (SPS/PPS for H.264,
/// VPS/SPS/PPS for HEVC) normalized with 4-byte `00 00 00 01` start codes.
pub fn inspect_annex_b(data: &[u8], codec: VideoCodec) -> NalInspection {
    let mut result = NalInspection::default();
    let starts = find_start_codes(data);

    for i in 0..starts.len() {
        let (sc_pos, sc_len) = starts[i];
        let nal_start = sc_pos + sc_len;
        let nal_end = if i + 1 < starts.len() {
            starts[i + 1].0
        } else {
            data.len()
        };
        if nal_start >= nal_end {
            continue;
        }

        let header = data[nal_start];
        let (is_config, is_idr) = match codec {
            VideoCodec::H264 => {
                let nal_type = header & 0x1F;
                (nal_type == 7 || nal_type == 8, nal_type == 5)
            }
            VideoCodec::Hevc => {
                let nal_type = (header >> 1) & 0x3F;
                (
                    nal_type == 32 || nal_type == 33 || nal_type == 34,
                    nal_type == 19 || nal_type == 20,
                )
            }
        };

        if is_config {
            result.has_config = true;
            result.config_nals.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            result.config_nals.extend_from_slice(&data[nal_start..nal_end]);
        }
        if is_idr {
            result.has_idr = true;
        }
    }

    result
}

/// Normalizes 3-byte `00 00 01` start codes to 4-byte `00 00 00 01` if needed.
/// If already 4-byte aligned, returns a borrow-equivalent slice via `Cow`-free fast path check.
pub fn needs_4byte_start_code_normalization(data: &[u8]) -> bool {
    let starts = find_start_codes(data);
    starts.iter().any(|&(_, len)| len == 3)
}

pub fn normalize_annex_b_4byte(data: &[u8]) -> Vec<u8> {
    let starts = find_start_codes(data);
    if starts.is_empty() {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + starts.len());
    for i in 0..starts.len() {
        let (sc_pos, sc_len) = starts[i];
        let nal_start = sc_pos + sc_len;
        let nal_end = if i + 1 < starts.len() {
            starts[i + 1].0
        } else {
            data.len()
        };
        if nal_start < nal_end {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(&data[nal_start..nal_end]);
        }
    }
    out
}

fn find_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut positions = Vec::new();
    let len = data.len();
    let mut i = 0;
    while i + 3 <= len {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if i + 4 <= len && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                positions.push((i, 4));
                i += 4;
                continue;
            } else if data[i + 2] == 0x01 {
                positions.push((i, 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_header_big_endian_format() {
        let hdr = build_video_header(PACKET_TYPE_VIDEO_NAL, 1024);
        assert_eq!(hdr, [0x00, 0x00, 0x04, 0x01, 0x01]);
    }

    #[test]
    fn touch_packet_17_byte_big_endian_decode() {
        let mut raw = [0u8; TOUCH_PACKET_SIZE];
        raw[0] = PACKET_TYPE_TOUCH_INPUT;
        raw[1] = ACTION_MOVE;
        raw[2] = TOOL_STYLUS;
        raw[3..5].copy_from_slice(&42u16.to_be_bytes());
        raw[5..9].copy_from_slice(&0.25f32.to_be_bytes());
        raw[9..13].copy_from_slice(&0.75f32.to_be_bytes());
        raw[13..17].copy_from_slice(&0.5f32.to_be_bytes());

        let pkt = TouchPacket::decode(&raw).expect("valid touch packet");
        assert_eq!(pkt.action, ACTION_MOVE);
        assert_eq!(pkt.tool_type, TOOL_STYLUS);
        assert_eq!(pkt.pointer_id, 42);
        assert!((pkt.norm_x - 0.25).abs() < 1e-6);
        assert!((pkt.norm_y - 0.75).abs() < 1e-6);
        assert!((pkt.pressure - 0.5).abs() < 1e-6);
    }

    #[test]
    fn annex_b_h264_and_hevc_inspection() {
        let h264 = [
            0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x2A, // SPS (3-byte start code)
            0x00, 0x00, 0x01, 0x68, 0xEE, // PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // IDR
        ];
        assert!(needs_4byte_start_code_normalization(&h264));
        let norm = normalize_annex_b_4byte(&h264);
        assert!(!needs_4byte_start_code_normalization(&norm));
        let info = inspect_annex_b(&norm, VideoCodec::H264);
        assert!(info.has_config);
        assert!(info.has_idr);
        assert_eq!(
            info.config_nals,
            vec![
                0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x01, 0x68, 0xEE
            ]
        );

        let hevc = [
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, // VPS (type 32)
            0x00, 0x00, 0x00, 0x01, 0x42, 0x01, // SPS (type 33)
            0x00, 0x00, 0x00, 0x01, 0x26, 0x01, // IDR_W_RADL (type 19)
        ];
        let hevc_info = inspect_annex_b(&hevc, VideoCodec::Hevc);
        assert!(hevc_info.has_config);
        assert!(hevc_info.has_idr);
    }
}

