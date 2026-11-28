//! Pure-Rust MPEG-TS (H.264/HEVC + AAC ADTS) to MP4 remuxer.
//! Used when `ffmpeg` is unavailable (e.g. Android) so every downloaded episode
//! is still a single standard `.mp4` file instead of a folder of `.bin` + `.m3u8`.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

const TS_PACKET_SIZE: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const STREAM_TYPE_H264: u8 = 0x1B;
const STREAM_TYPE_HEVC: u8 = 0x24;
const STREAM_TYPE_AAC: u8 = 0x0F;

const AAC_SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoCodec {
    H264,
    Hevc,
}

struct VideoSample {
    dts: i64,
    pts: i64,
    keyframe: bool,
    data: Vec<u8>,
}

struct AudioSample {
    data: Vec<u8>,
}

struct Demuxed {
    video_codec: Option<VideoCodec>,
    video_samples: Vec<VideoSample>,
    avc_sps: Vec<u8>,
    avc_pps: Vec<u8>,
    hevc_vps: Vec<u8>,
    hevc_sps: Vec<u8>,
    hevc_pps: Vec<u8>,
    audio_samples: Vec<AudioSample>,
    audio_sample_rate: u32,
    audio_channels: u8,
    audio_config: [u8; 2],
}

impl Demuxed {
    fn new() -> Self {
        Self {
            video_codec: None,
            video_samples: Vec::new(),
            avc_sps: Vec::new(),
            avc_pps: Vec::new(),
            hevc_vps: Vec::new(),
            hevc_sps: Vec::new(),
            hevc_pps: Vec::new(),
            audio_samples: Vec::new(),
            audio_sample_rate: 44100,
            audio_channels: 2,
            audio_config: [0x12, 0x10],
        }
    }
}

/// Remux a list of decrypted MPEG-TS segment files into a single `.mp4` file.
pub fn remux_ts_segments_to_mp4(segments: &[std::path::PathBuf], output_mp4: &Path) -> Result<(), String> {
    let mut demuxer = TsDemuxer::new();
    for seg in segments {
        let bytes = std::fs::read(seg).map_err(|e| format!("读取 TS 分片失败：{e}"))?;
        demuxer.push(&bytes);
    }
    let demuxed = demuxer.finish();
    if demuxed.video_samples.is_empty() {
        return Err("TS 流中未解析到视频帧".into());
    }
    if let Some(parent) = output_mp4.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    }
    let part = output_mp4.with_extension("mp4.part");
    let _ = std::fs::remove_file(&part);
    write_mp4(&demuxed, &part)?;
    std::fs::rename(&part, output_mp4).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("写出 MP4 失败：{e}")
    })?;
    Ok(())
}

/* ==================== MPEG-TS Demuxer ==================== */

struct TsDemuxer {
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    video_pes: Vec<u8>,
    audio_pes: Vec<u8>,
    last_video_dts: Option<i64>,
    dts_wrap_offset: i64,
    out: Demuxed,
}

impl TsDemuxer {
    fn new() -> Self {
        Self {
            pmt_pid: None,
            video_pid: None,
            audio_pid: None,
            video_pes: Vec::new(),
            audio_pes: Vec::new(),
            last_video_dts: None,
            dts_wrap_offset: 0,
            out: Demuxed::new(),
        }
    }

    fn push(&mut self, data: &[u8]) {
        let mut i = 0;
        while i + TS_PACKET_SIZE <= data.len() {
            if data[i] != TS_SYNC_BYTE {
                i += 1;
                continue;
            }
            let pkt = &data[i..i + TS_PACKET_SIZE];
            self.process_packet(pkt);
            i += TS_PACKET_SIZE;
        }
    }

    fn finish(mut self) -> Demuxed {
        self.flush_video_pes();
        self.flush_audio_pes();
        self.out
    }

    fn process_packet(&mut self, pkt: &[u8]) {
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;
        if afc == 0 || afc == 2 {
            return;
        }
        let mut pos = 4;
        if afc == 3 {
            let af_len = pkt[4] as usize;
            pos = 5 + af_len;
        }
        if pos >= TS_PACKET_SIZE {
            return;
        }
        let payload = &pkt[pos..];

        if pid == 0 {
            self.parse_pat(payload, pusi);
        } else if self.pmt_pid == Some(pid) {
            self.parse_pmt(payload, pusi);
        } else if self.video_pid == Some(pid) {
            if pusi {
                self.flush_video_pes();
            }
            self.video_pes.extend_from_slice(payload);
        } else if self.audio_pid == Some(pid) {
            if pusi {
                self.flush_audio_pes();
            }
            self.audio_pes.extend_from_slice(payload);
        }
    }

    fn parse_pat(&mut self, payload: &[u8], pusi: bool) {
        let mut pos = 0;
        if pusi {
            if payload.is_empty() {
                return;
            }
            pos = 1 + payload[0] as usize;
        }
        if pos + 8 > payload.len() || payload[pos] != 0x00 {
            return;
        }
        let section_len = (((payload[pos + 1] & 0x0F) as usize) << 8) | (payload[pos + 2] as usize);
        let end = (pos + 3 + section_len).min(payload.len());
        if end < pos + 12 {
            return;
        }
        let mut p = pos + 8;
        while p + 4 <= end - 4 {
            let prog = ((payload[p] as u16) << 8) | (payload[p + 1] as u16);
            let pid = (((payload[p + 2] & 0x1F) as u16) << 8) | (payload[p + 3] as u16);
            if prog != 0 {
                self.pmt_pid = Some(pid);
                return;
            }
            p += 4;
        }
    }

    fn parse_pmt(&mut self, payload: &[u8], pusi: bool) {
        let mut pos = 0;
        if pusi {
            if payload.is_empty() {
                return;
            }
            pos = 1 + payload[0] as usize;
        }
        if pos + 12 > payload.len() || payload[pos] != 0x02 {
            return;
        }
        let section_len = (((payload[pos + 1] & 0x0F) as usize) << 8) | (payload[pos + 2] as usize);
        let end = (pos + 3 + section_len).min(payload.len());
        if end < pos + 16 {
            return;
        }
        let prog_info_len = (((payload[pos + 10] & 0x0F) as usize) << 8) | (payload[pos + 11] as usize);
        let mut p = pos + 12 + prog_info_len;
        while p + 5 <= end - 4 {
            let stream_type = payload[p];
            let elem_pid = (((payload[p + 1] & 0x1F) as u16) << 8) | (payload[p + 2] as u16);
            let es_info_len = (((payload[p + 3] & 0x0F) as usize) << 8) | (payload[p + 4] as usize);
            match stream_type {
                STREAM_TYPE_H264 => {
                    self.video_pid = Some(elem_pid);
                    self.out.video_codec = Some(VideoCodec::H264);
                }
                STREAM_TYPE_HEVC => {
                    self.video_pid = Some(elem_pid);
                    self.out.video_codec = Some(VideoCodec::Hevc);
                }
                STREAM_TYPE_AAC => {
                    self.audio_pid = Some(elem_pid);
                }
                _ => {}
            }
            p += 5 + es_info_len;
        }
    }

    fn unwrap_ts(&mut self, raw: i64) -> i64 {
        const MOD: i64 = 1i64 << 33;
        let mut v = raw + self.dts_wrap_offset;
        if let Some(prev) = self.last_video_dts {
            if prev - v > MOD / 2 {
                self.dts_wrap_offset += MOD;
                v += MOD;
            }
        }
        v
    }

    fn flush_video_pes(&mut self) {
        if self.video_pes.len() < 9 {
            self.video_pes.clear();
            return;
        }
        let pes = std::mem::take(&mut self.video_pes);
        let Some((pts_opt, dts_opt, es)) = parse_pes(&pes) else {
            return;
        };
        let codec = match self.out.video_codec {
            Some(c) => c,
            None => return,
        };
        let raw_dts = dts_opt.or(pts_opt);
        let dts = match raw_dts {
            Some(v) => self.unwrap_ts(v),
            None => self.last_video_dts.map(|d| d + 3600).unwrap_or(0),
        };
        let pts = match pts_opt {
            Some(p) => {
                let unwrapped = p + self.dts_wrap_offset;
                if unwrapped < dts - (1i64 << 32) {
                    unwrapped + (1i64 << 33)
                } else {
                    unwrapped
                }
            }
            None => dts,
        };
        self.last_video_dts = Some(dts);

        let mut sample_data = Vec::new();
        let mut keyframe = false;

        for nal in split_annex_b(es) {
            if nal.is_empty() {
                continue;
            }
            match codec {
                VideoCodec::H264 => {
                    let nal_type = nal[0] & 0x1F;
                    match nal_type {
                        7 => {
                            if self.out.avc_sps.is_empty() {
                                self.out.avc_sps = nal.to_vec();
                            }
                        }
                        8 => {
                            if self.out.avc_pps.is_empty() {
                                self.out.avc_pps = nal.to_vec();
                            }
                        }
                        9 | 12 => {} // AUD / filler
                        _ => {
                            if nal_type == 5 {
                                keyframe = true;
                            }
                            sample_data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                            sample_data.extend_from_slice(nal);
                        }
                    }
                }
                VideoCodec::Hevc => {
                    let nal_type = (nal[0] >> 1) & 0x3F;
                    match nal_type {
                        32 => {
                            if self.out.hevc_vps.is_empty() {
                                self.out.hevc_vps = nal.to_vec();
                            }
                        }
                        33 => {
                            if self.out.hevc_sps.is_empty() {
                                self.out.hevc_sps = nal.to_vec();
                            }
                        }
                        34 => {
                            if self.out.hevc_pps.is_empty() {
                                self.out.hevc_pps = nal.to_vec();
                            }
                        }
                        35 => {} // AUD
                        _ => {
                            if (16..=21).contains(&nal_type) {
                                keyframe = true;
                            }
                            sample_data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                            sample_data.extend_from_slice(nal);
                        }
                    }
                }
            }
        }

        if !sample_data.is_empty() {
            self.out.video_samples.push(VideoSample {
                dts,
                pts,
                keyframe,
                data: sample_data,
            });
        }
    }

    fn flush_audio_pes(&mut self) {
        if self.audio_pes.len() < 9 {
            self.audio_pes.clear();
            return;
        }
        let pes = std::mem::take(&mut self.audio_pes);
        let Some((_, _, es)) = parse_pes(&pes) else {
            return;
        };
        let mut i = 0;
        while i + 7 <= es.len() {
            if es[i] != 0xFF || (es[i + 1] & 0xF0) != 0xF0 {
                i += 1;
                continue;
            }
            let protection_absent = (es[i + 1] & 0x01) != 0;
            let hdr_len = if protection_absent { 7 } else { 9 };
            let profile = ((es[i + 2] >> 6) & 0x03) + 1;
            let sf_idx = ((es[i + 2] >> 2) & 0x0F) as usize;
            let ch_cfg = ((es[i + 2] & 0x01) << 2) | ((es[i + 3] >> 6) & 0x03);
            let frame_len = (((es[i + 3] & 0x03) as usize) << 11)
                | ((es[i + 4] as usize) << 3)
                | (((es[i + 5] >> 5) & 0x07) as usize);
            if frame_len <= hdr_len || i + frame_len > es.len() {
                break;
            }
            if sf_idx < AAC_SAMPLE_RATES.len() {
                self.out.audio_sample_rate = AAC_SAMPLE_RATES[sf_idx];
                self.out.audio_channels = if ch_cfg == 0 { 2 } else { ch_cfg };
                self.out.audio_config = [
                    (profile << 3) | ((sf_idx as u8) >> 1),
                    (((sf_idx as u8) & 1) << 7) | (self.out.audio_channels << 3),
                ];
            }
            self.out.audio_samples.push(AudioSample {
                data: es[i + hdr_len..i + frame_len].to_vec(),
            });
            i += frame_len;
        }
    }
}

fn parse_pes(pes: &[u8]) -> Option<(Option<i64>, Option<i64>, &[u8])> {
    if pes.len() < 9 || pes[0] != 0x00 || pes[1] != 0x00 || pes[2] != 0x01 {
        return None;
    }
    let pts_dts_flags = (pes[7] >> 6) & 0x03;
    let hdr_data_len = pes[8] as usize;
    let payload_start = 9 + hdr_data_len;
    if payload_start > pes.len() {
        return None;
    }
    let mut pts = None;
    let mut dts = None;
    if pts_dts_flags == 2 && hdr_data_len >= 5 {
        pts = Some(read_ts33(&pes[9..14]));
    } else if pts_dts_flags == 3 && hdr_data_len >= 10 {
        pts = Some(read_ts33(&pes[9..14]));
        dts = Some(read_ts33(&pes[14..19]));
    }
    Some((pts, dts, &pes[payload_start..]))
}

fn read_ts33(b: &[u8]) -> i64 {
    let p0 = ((b[0] as i64 >> 1) & 0x07) << 30;
    let p1 = (b[1] as i64) << 22;
    let p2 = ((b[2] as i64 >> 1) & 0x7F) << 15;
    let p3 = (b[3] as i64) << 7;
    let p4 = (b[4] as i64 >> 1) & 0x7F;
    p0 | p1 | p2 | p3 | p4
}

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0;
    let mut start: Option<usize> = None;
    while i < data.len() {
        let sc_len = if i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else if i + 2 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else {
            0
        };
        if sc_len > 0 {
            if let Some(s) = start {
                if s < i {
                    nals.push(&data[s..i]);
                }
            }
            i += sc_len;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if s < data.len() {
            nals.push(&data[s..]);
        }
    }
    nals
}

/* ==================== Minimal SPS Dimension Parsers ==================== */

fn strip_epb(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if i + 2 < raw.len() && raw[i] == 0 && raw[i + 1] == 0 && raw[i + 2] == 3 {
            out.push(0);
            out.push(0);
            i += 3;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }
    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit / 8;
        if byte_idx >= self.data.len() {
            return None;
        }
        let shift = 7 - (self.bit % 8);
        self.bit += 1;
        Some(((self.data[byte_idx] >> shift) & 1) as u32)
    }
    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.read_bit()?;
        }
        Some(v)
    }
    fn skip_bits(&mut self, n: usize) -> Option<()> {
        if self.bit + n > self.data.len() * 8 {
            return None;
        }
        self.bit += n;
        Some(())
    }
    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let rest = self.read_bits(zeros)?;
        Some((1u32 << zeros) - 1 + rest)
    }
    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        let sign = if ue % 2 == 1 { 1 } else { -1 };
        Some(sign * ((ue + 1) / 2) as i32)
    }
}

fn parse_h264_sps_dims(sps: &[u8]) -> (u16, u16) {
    let fallback = (1080u16, 1920u16);
    if sps.len() < 4 {
        return fallback;
    }
    let rbsp = strip_epb(&sps[1..]);
    let mut r = BitReader::new(&rbsp);
    let Some(profile_idc) = r.read_bits(8) else { return fallback };
    let _ = r.skip_bits(16); // constraint flags + level_idc
    let _ = r.read_ue(); // seq_parameter_set_id
    let mut chroma_format_idc = 1u32;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let Some(cf) = r.read_ue() else { return fallback };
        chroma_format_idc = cf;
        if cf == 3 {
            let _ = r.read_bit();
        }
        let _ = r.read_ue(); // bit_depth_luma_minus8
        let _ = r.read_ue(); // bit_depth_chroma_minus8
        let _ = r.read_bit(); // qpprime_y_zero_transform_bypass_flag
        if r.read_bit() == Some(1) {
            let count = if cf != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.read_bit() == Some(1) {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last = 8i32;
                    let mut next = 8i32;
                    for _ in 0..size {
                        if next != 0 {
                            let Some(delta) = r.read_se() else { return fallback };
                            next = (last + delta + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    let _ = r.read_ue(); // log2_max_frame_num_minus4
    let Some(poc_type) = r.read_ue() else { return fallback };
    if poc_type == 0 {
        let _ = r.read_ue();
    } else if poc_type == 1 {
        let _ = r.read_bit();
        let _ = r.read_se();
        let _ = r.read_se();
        let Some(n) = r.read_ue() else { return fallback };
        for _ in 0..n {
            let _ = r.read_se();
        }
    }
    let _ = r.read_ue(); // max_num_ref_frames
    let _ = r.read_bit(); // gaps_in_frame_num_value_allowed_flag
    let Some(pic_w_mbs) = r.read_ue() else { return fallback };
    let Some(pic_h_map) = r.read_ue() else { return fallback };
    let Some(frame_mbs_only) = r.read_bit() else { return fallback };
    if frame_mbs_only == 0 {
        let _ = r.read_bit();
    }
    let _ = r.read_bit(); // direct_8x8_inference_flag
    let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0u32, 0u32, 0u32, 0u32);
    if r.read_bit() == Some(1) {
        crop_l = r.read_ue().unwrap_or(0);
        crop_r = r.read_ue().unwrap_or(0);
        crop_t = r.read_ue().unwrap_or(0);
        crop_b = r.read_ue().unwrap_or(0);
    }
    let (sub_x, sub_y) = match chroma_format_idc {
        1 => (2u32, 2u32),
        2 => (2u32, 1u32),
        _ => (1u32, 1u32),
    };
    let w = (pic_w_mbs + 1) * 16 - (crop_l + crop_r) * sub_x;
    let h = (2 - frame_mbs_only) * (pic_h_map + 1) * 16 - (crop_t + crop_b) * sub_y * (2 - frame_mbs_only);
    if w >= 64 && h >= 64 && w <= 8192 && h <= 8192 {
        (w as u16, h as u16)
    } else {
        fallback
    }
}

struct HevcSpsInfo {
    width: u16,
    height: u16,
    ptl_bytes: [u8; 12],
    chroma_format_idc: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
}

fn parse_hevc_sps(sps: &[u8]) -> HevcSpsInfo {
    let mut info = HevcSpsInfo {
        width: 1080,
        height: 1920,
        ptl_bytes: [0u8; 12],
        chroma_format_idc: 1,
        bit_depth_luma_minus8: 0,
        bit_depth_chroma_minus8: 0,
    };
    if sps.len() < 16 {
        return info;
    }
    let rbsp = strip_epb(&sps[2..]);
    let mut r = BitReader::new(&rbsp);
    let _ = r.skip_bits(4); // sps_video_parameter_set_id
    let Some(max_sub_layers_minus1) = r.read_bits(3) else { return info };
    let _ = r.skip_bits(1); // temporal_id_nesting_flag
    // profile_tier_level: 12 bytes for general profile/tier/level
    for b in &mut info.ptl_bytes {
        let Some(v) = r.read_bits(8) else { return info };
        *b = v as u8;
    }
    let mut sub_profile = [false; 8];
    let mut sub_level = [false; 8];
    for i in 0..(max_sub_layers_minus1 as usize).min(7) {
        sub_profile[i] = r.read_bit() == Some(1);
        sub_level[i] = r.read_bit() == Some(1);
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            let _ = r.skip_bits(2);
        }
    }
    for i in 0..(max_sub_layers_minus1 as usize).min(7) {
        if sub_profile[i] {
            let _ = r.skip_bits(88);
        }
        if sub_level[i] {
            let _ = r.skip_bits(8);
        }
    }
    let _ = r.read_ue(); // sps_seq_parameter_set_id
    let Some(chroma) = r.read_ue() else { return info };
    info.chroma_format_idc = chroma as u8;
    if chroma == 3 {
        let _ = r.read_bit();
    }
    let Some(w) = r.read_ue() else { return info };
    let Some(h) = r.read_ue() else { return info };
    if w >= 64 && h >= 64 && w <= 8192 && h <= 8192 {
        info.width = w as u16;
        info.height = h as u16;
    }
    if r.read_bit() == Some(1) {
        let _ = r.read_ue();
        let _ = r.read_ue();
        let _ = r.read_ue();
        let _ = r.read_ue();
    }
    if let Some(bd_l) = r.read_ue() {
        info.bit_depth_luma_minus8 = bd_l as u8;
    }
    if let Some(bd_c) = r.read_ue() {
        info.bit_depth_chroma_minus8 = bd_c as u8;
    }
    info
}

/* ==================== ISO BMFF / MP4 Muxer ==================== */

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_full_box(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.push(((flags >> 16) & 0xFF) as u8);
    body.push(((flags >> 8) & 0xFF) as u8);
    body.push((flags & 0xFF) as u8);
    body.extend_from_slice(payload);
    mp4_box(fourcc, &body)
}

fn build_ftyp(codec: VideoCodec) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(b"isom");
    p.extend_from_slice(&512u32.to_be_bytes());
    p.extend_from_slice(b"isom");
    p.extend_from_slice(b"iso2");
    p.extend_from_slice(match codec {
        VideoCodec::H264 => b"avc1",
        VideoCodec::Hevc => b"hvc1",
    });
    p.extend_from_slice(b"mp41");
    mp4_box(b"ftyp", &p)
}

fn build_mvhd(timescale: u32, duration: u64, next_track_id: u32) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u64.to_be_bytes()); // creation
    p.extend_from_slice(&0u64.to_be_bytes()); // modification
    p.extend_from_slice(&timescale.to_be_bytes());
    p.extend_from_slice(&duration.to_be_bytes());
    p.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    p.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    p.extend_from_slice(&[0u8; 10]); // reserved
    // unity matrix
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    p.extend_from_slice(&[0u8; 24]); // pre_defined
    p.extend_from_slice(&next_track_id.to_be_bytes());
    mp4_full_box(b"mvhd", 1, 0, &p)
}

fn build_tkhd(track_id: u32, duration: u64, width: u16, height: u16, is_audio: bool) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&track_id.to_be_bytes());
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(&duration.to_be_bytes());
    p.extend_from_slice(&[0u8; 8]);
    p.extend_from_slice(&0u16.to_be_bytes()); // layer
    p.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
    p.extend_from_slice(&(if is_audio { 0x0100u16 } else { 0u16 }).to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes());
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        p.extend_from_slice(&v.to_be_bytes());
    }
    p.extend_from_slice(&((width as u32) << 16).to_be_bytes());
    p.extend_from_slice(&((height as u32) << 16).to_be_bytes());
    mp4_full_box(b"tkhd", 1, 3, &p)
}

fn build_mdhd(timescale: u32, duration: u64) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&0u64.to_be_bytes());
    p.extend_from_slice(&timescale.to_be_bytes());
    p.extend_from_slice(&duration.to_be_bytes());
    p.extend_from_slice(&0x55C4u16.to_be_bytes()); // 'und'
    p.extend_from_slice(&0u16.to_be_bytes());
    mp4_full_box(b"mdhd", 1, 0, &p)
}

fn build_hdlr(handler_type: &[u8; 4], name: &[u8]) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(handler_type);
    p.extend_from_slice(&[0u8; 12]);
    p.extend_from_slice(name);
    p.push(0);
    mp4_full_box(b"hdlr", 0, 0, &p)
}

fn build_dinf() -> Vec<u8> {
    let url = mp4_full_box(b"url ", 0, 1, &[]);
    let mut dref_p = Vec::new();
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url);
    let dref = mp4_full_box(b"dref", 0, 0, &dref_p);
    mp4_box(b"dinf", &dref)
}

fn build_avcc(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut p = Vec::new();
    let profile = sps.get(1).copied().unwrap_or(0x64);
    let compat = sps.get(2).copied().unwrap_or(0x00);
    let level = sps.get(3).copied().unwrap_or(0x28);
    p.push(1); // configurationVersion
    p.push(profile);
    p.push(compat);
    p.push(level);
    p.push(0xFF); // 4-byte lengthSizeMinusOne
    if !sps.is_empty() {
        p.push(0xE1); // 1 SPS
        p.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        p.extend_from_slice(sps);
    } else {
        p.push(0xE0);
    }
    if !pps.is_empty() {
        p.push(1);
        p.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        p.extend_from_slice(pps);
    } else {
        p.push(0);
    }
    mp4_box(b"avcC", &p)
}

fn build_hvcc(vps: &[u8], sps: &[u8], pps: &[u8], info: &HevcSpsInfo) -> Vec<u8> {
    let mut p = Vec::new();
    p.push(1); // configurationVersion
    p.extend_from_slice(&info.ptl_bytes);
    p.extend_from_slice(&0xF000u16.to_be_bytes()); // min_spatial_segmentation_idc
    p.push(0xFC); // parallelismType
    p.push(0xFC | (info.chroma_format_idc & 0x03));
    p.push(0xF8 | (info.bit_depth_luma_minus8 & 0x07));
    p.push(0xF8 | (info.bit_depth_chroma_minus8 & 0x07));
    p.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate
    p.push(0x0F); // constantFrameRate=0, numTemporalLayers=1, temporalIdNested=1, lengthSizeMinusOne=3
    let arrays: &[(u8, &[u8])] = &[(32, vps), (33, sps), (34, pps)];
    let count = arrays.iter().filter(|(_, d)| !d.is_empty()).count() as u8;
    p.push(count);
    for (nal_type, data) in arrays {
        if data.is_empty() {
            continue;
        }
        p.push(0x80 | (*nal_type & 0x3F));
        p.extend_from_slice(&1u16.to_be_bytes());
        p.extend_from_slice(&(data.len() as u16).to_be_bytes());
        p.extend_from_slice(data);
    }
    mp4_box(b"hvcC", &p)
}

fn build_video_stsd(demuxed: &Demuxed, width: u16, height: u16, hevc_info: Option<&HevcSpsInfo>) -> Vec<u8> {
    let codec = demuxed.video_codec.unwrap_or(VideoCodec::H264);
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    entry.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution 72 dpi
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution 72 dpi
    entry.extend_from_slice(&0u32.to_be_bytes());
    entry.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    entry.extend_from_slice(&[0u8; 32]); // compressorname
    entry.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    entry.extend_from_slice(&0xFFFFu16.to_be_bytes()); // pre_defined -1
    let (fourcc, cfg) = match codec {
        VideoCodec::H264 => (b"avc1", build_avcc(&demuxed.avc_sps, &demuxed.avc_pps)),
        VideoCodec::Hevc => (
            b"hvc1",
            build_hvcc(
                &demuxed.hevc_vps,
                &demuxed.hevc_sps,
                &demuxed.hevc_pps,
                hevc_info.unwrap(),
            ),
        ),
    };
    entry.extend_from_slice(&cfg);
    let sample_entry = mp4_box(fourcc, &entry);
    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&sample_entry);
    mp4_full_box(b"stsd", 0, 0, &stsd_p)
}

fn build_audio_stsd(sample_rate: u32, channels: u8, asc: [u8; 2]) -> Vec<u8> {
    // esds box
    let esds_payload: Vec<u8> = vec![
        0x03, 25, // ES_DescrTag, len=25
        0x00, 0x02, // ES_ID=2
        0x00, // flags
        0x04, 17, // DecoderConfigDescrTag, len=17
        0x40, // MPEG-4 audio
        0x15, // audio stream
        0x00, 0x00, 0x00, // bufferSizeDB
        0x00, 0x01, 0xF4, 0x00, // maxBitrate 128000
        0x00, 0x01, 0xF4, 0x00, // avgBitrate 128000
        0x05, 0x02, // DecSpecificInfoTag, len=2
        asc[0], asc[1],
        0x06, 0x01, 0x02, // SLConfigDescrTag
    ];
    let esds = mp4_full_box(b"esds", 0, 0, &esds_payload);

    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    entry.extend_from_slice(&[0u8; 8]); // reserved
    entry.extend_from_slice(&(channels as u16).to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes()); // sampleSize
    entry.extend_from_slice(&0u32.to_be_bytes()); // pre_defined + reserved
    entry.extend_from_slice(&(sample_rate << 16).to_be_bytes());
    entry.extend_from_slice(&esds);

    let mp4a = mp4_box(b"mp4a", &entry);
    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&mp4a);
    mp4_full_box(b"stsd", 0, 0, &stsd_p)
}

fn build_stts(deltas: &[u32]) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &d in deltas {
        if let Some(last) = runs.last_mut() {
            if last.1 == d {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, d));
    }
    let mut p = Vec::with_capacity(4 + runs.len() * 8);
    p.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (cnt, delta) in runs {
        p.extend_from_slice(&cnt.to_be_bytes());
        p.extend_from_slice(&delta.to_be_bytes());
    }
    mp4_full_box(b"stts", 0, 0, &p)
}

fn build_ctts(offsets: &[i32]) -> Option<Vec<u8>> {
    if offsets.iter().all(|&o| o == 0) {
        return None;
    }
    let mut runs: Vec<(u32, i32)> = Vec::new();
    for &o in offsets {
        if let Some(last) = runs.last_mut() {
            if last.1 == o {
                last.0 += 1;
                continue;
            }
        }
        runs.push((1, o));
    }
    let mut p = Vec::with_capacity(4 + runs.len() * 8);
    p.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (cnt, off) in runs {
        p.extend_from_slice(&cnt.to_be_bytes());
        p.extend_from_slice(&off.to_be_bytes());
    }
    Some(mp4_full_box(b"ctts", 1, 0, &p))
}

fn build_stss(keyframes: &[u32]) -> Vec<u8> {
    let mut p = Vec::with_capacity(4 + keyframes.len() * 4);
    p.extend_from_slice(&(keyframes.len() as u32).to_be_bytes());
    for &idx in keyframes {
        p.extend_from_slice(&idx.to_be_bytes());
    }
    mp4_full_box(b"stss", 0, 0, &p)
}

fn build_stsc_single_chunk(sample_count: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(16);
    p.extend_from_slice(&1u32.to_be_bytes()); // entry_count
    p.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
    p.extend_from_slice(&sample_count.to_be_bytes());
    p.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
    mp4_full_box(b"stsc", 0, 0, &p)
}

fn build_stsz(sizes: &[u32]) -> Vec<u8> {
    let mut p = Vec::with_capacity(8 + sizes.len() * 4);
    p.extend_from_slice(&0u32.to_be_bytes()); // sample_size = 0 (variable)
    p.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
    for &s in sizes {
        p.extend_from_slice(&s.to_be_bytes());
    }
    mp4_full_box(b"stsz", 0, 0, &p)
}

fn build_co64(offset: u64) -> Vec<u8> {
    let mut p = Vec::with_capacity(12);
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&offset.to_be_bytes());
    mp4_full_box(b"co64", 0, 0, &p)
}

fn build_moov(
    demuxed: &Demuxed,
    video_chunk_offset: u64,
    audio_chunk_offset: u64,
) -> Vec<u8> {
    const VIDEO_TS: u32 = 90_000;
    let codec = demuxed.video_codec.unwrap_or(VideoCodec::H264);
    let hevc_info = (codec == VideoCodec::Hevc).then(|| parse_hevc_sps(&demuxed.hevc_sps));
    let (width, height) = match codec {
        VideoCodec::H264 => parse_h264_sps_dims(&demuxed.avc_sps),
        VideoCodec::Hevc => {
            let info = hevc_info.as_ref().unwrap();
            (info.width, info.height)
        }
    };

    // Compute video deltas & ctts
    let n_vid = demuxed.video_samples.len();
    let mut v_deltas = Vec::with_capacity(n_vid);
    let mut v_ctts = Vec::with_capacity(n_vid);
    let mut v_sync = Vec::new();
    let mut v_sizes = Vec::with_capacity(n_vid);
    let mut last_valid_delta = 3600u32;
    for i in 0..n_vid {
        let s = &demuxed.video_samples[i];
        v_sizes.push(s.data.len() as u32);
        if s.keyframe {
            v_sync.push((i + 1) as u32);
        }
        let delta = if i + 1 < n_vid {
            let diff = demuxed.video_samples[i + 1].dts - s.dts;
            if diff > 0 && diff < VIDEO_TS as i64 * 5 {
                last_valid_delta = diff as u32;
                diff as u32
            } else {
                last_valid_delta
            }
        } else {
            last_valid_delta
        };
        v_deltas.push(delta);
        v_ctts.push((s.pts - s.dts).clamp(i32::MIN as i64, i32::MAX as i64) as i32);
    }
    let video_dur: u64 = v_deltas.iter().map(|&d| d as u64).sum();

    let has_audio = !demuxed.audio_samples.is_empty();
    let audio_ts = demuxed.audio_sample_rate.max(8000);
    let audio_dur: u64 = (demuxed.audio_samples.len() as u64) * 1024;
    let movie_dur = video_dur.max(if has_audio {
        audio_dur.saturating_mul(VIDEO_TS as u64) / (audio_ts as u64)
    } else {
        0
    });

    // Video trak
    let mut v_stbl = Vec::new();
    v_stbl.extend_from_slice(&build_video_stsd(demuxed, width, height, hevc_info.as_ref()));
    v_stbl.extend_from_slice(&build_stts(&v_deltas));
    if let Some(ctts) = build_ctts(&v_ctts) {
        v_stbl.extend_from_slice(&ctts);
    }
    if !v_sync.is_empty() {
        v_stbl.extend_from_slice(&build_stss(&v_sync));
    }
    v_stbl.extend_from_slice(&build_stsc_single_chunk(n_vid as u32));
    v_stbl.extend_from_slice(&build_stsz(&v_sizes));
    v_stbl.extend_from_slice(&build_co64(video_chunk_offset));

    let mut v_minf = Vec::new();
    v_minf.extend_from_slice(&mp4_full_box(b"vmhd", 0, 1, &[0u8; 8]));
    v_minf.extend_from_slice(&build_dinf());
    v_minf.extend_from_slice(&mp4_box(b"stbl", &v_stbl));

    let mut v_mdia = Vec::new();
    v_mdia.extend_from_slice(&build_mdhd(VIDEO_TS, video_dur));
    v_mdia.extend_from_slice(&build_hdlr(b"vide", b"VideoHandler"));
    v_mdia.extend_from_slice(&mp4_box(b"minf", &v_minf));

    let mut v_trak = Vec::new();
    v_trak.extend_from_slice(&build_tkhd(1, video_dur, width, height, false));
    v_trak.extend_from_slice(&mp4_box(b"mdia", &v_mdia));

    let mut moov_body = Vec::new();
    moov_body.extend_from_slice(&build_mvhd(VIDEO_TS, movie_dur, if has_audio { 3 } else { 2 }));
    moov_body.extend_from_slice(&mp4_box(b"trak", &v_trak));

    // Audio trak
    if has_audio {
        let a_sizes: Vec<u32> = demuxed.audio_samples.iter().map(|s| s.data.len() as u32).collect();
        let a_deltas = vec![1024u32; a_sizes.len()];
        let a_movie_dur = audio_dur.saturating_mul(VIDEO_TS as u64) / (audio_ts as u64);

        let mut a_stbl = Vec::new();
        a_stbl.extend_from_slice(&build_audio_stsd(
            audio_ts,
            demuxed.audio_channels,
            demuxed.audio_config,
        ));
        a_stbl.extend_from_slice(&build_stts(&a_deltas));
        a_stbl.extend_from_slice(&build_stsc_single_chunk(a_sizes.len() as u32));
        a_stbl.extend_from_slice(&build_stsz(&a_sizes));
        a_stbl.extend_from_slice(&build_co64(audio_chunk_offset));

        let mut a_minf = Vec::new();
        a_minf.extend_from_slice(&mp4_full_box(b"smhd", 0, 0, &[0u8; 4]));
        a_minf.extend_from_slice(&build_dinf());
        a_minf.extend_from_slice(&mp4_box(b"stbl", &a_stbl));

        let mut a_mdia = Vec::new();
        a_mdia.extend_from_slice(&build_mdhd(audio_ts, audio_dur));
        a_mdia.extend_from_slice(&build_hdlr(b"soun", b"SoundHandler"));
        a_mdia.extend_from_slice(&mp4_box(b"minf", &a_minf));

        let mut a_trak = Vec::new();
        a_trak.extend_from_slice(&build_tkhd(2, a_movie_dur, 0, 0, true));
        a_trak.extend_from_slice(&mp4_box(b"mdia", &a_mdia));

        moov_body.extend_from_slice(&mp4_box(b"trak", &a_trak));
    }

    mp4_box(b"moov", &moov_body)
}

fn write_mp4(demuxed: &Demuxed, dest: &Path) -> Result<(), String> {
    let codec = demuxed.video_codec.unwrap_or(VideoCodec::H264);
    let ftyp = build_ftyp(codec);
    let video_bytes: u64 = demuxed.video_samples.iter().map(|s| s.data.len() as u64).sum();
    let audio_bytes: u64 = demuxed.audio_samples.iter().map(|s| s.data.len() as u64).sum();
    let mdat_payload = video_bytes + audio_bytes;
    let mdat_header_len: u64 = if mdat_payload + 8 > u32::MAX as u64 { 16 } else { 8 };

    // Pass 1: compute exact moov size (co64 is fixed-size, so size won't change in pass 2).
    let moov_probe = build_moov(demuxed, 0, 0);
    let video_offset = (ftyp.len() as u64) + (moov_probe.len() as u64) + mdat_header_len;
    let audio_offset = video_offset + video_bytes;
    let moov = build_moov(demuxed, video_offset, audio_offset);
    debug_assert_eq!(moov.len(), moov_probe.len());

    let file = File::create(dest).map_err(|e| format!("创建 MP4 文件失败：{e}"))?;
    let mut w = BufWriter::with_capacity(256 * 1024, file);
    w.write_all(&ftyp).map_err(|e| format!("写入 MP4 失败：{e}"))?;
    w.write_all(&moov).map_err(|e| format!("写入 MP4 失败：{e}"))?;
    if mdat_header_len == 16 {
        w.write_all(&1u32.to_be_bytes()).map_err(|e| format!("写入 MP4 失败：{e}"))?;
        w.write_all(b"mdat").map_err(|e| format!("写入 MP4 失败：{e}"))?;
        w.write_all(&(mdat_payload + 16).to_be_bytes()).map_err(|e| format!("写入 MP4 失败：{e}"))?;
    } else {
        w.write_all(&((mdat_payload + 8) as u32).to_be_bytes()).map_err(|e| format!("写入 MP4 失败：{e}"))?;
        w.write_all(b"mdat").map_err(|e| format!("写入 MP4 失败：{e}"))?;
    }
    for s in &demuxed.video_samples {
        w.write_all(&s.data).map_err(|e| format!("写入 MP4 失败：{e}"))?;
    }
    for s in &demuxed.audio_samples {
        w.write_all(&s.data).map_err(|e| format!("写入 MP4 失败：{e}"))?;
    }
    w.flush().map_err(|e| format!("刷新 MP4 失败：{e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_annex_b_handles_3_and_4_byte_start_codes() {
        let buf = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3];
        let nals = split_annex_b(&buf);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0], &[0x67, 1, 2]);
        assert_eq!(nals[1], &[0x68, 3]);
    }
}
