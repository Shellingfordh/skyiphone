use bytes::{BufMut, Bytes, BytesMut};

pub const NAL_NON_IDR_SLICE: u8 = 1;
pub const NAL_IDR_SLICE: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const START_CODE_4: &[u8] = &[0, 0, 0, 1];

/// Splits an Annex-B buffer into raw NAL units without start codes.
pub fn annexb_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0;
    let mut nal_start: Option<usize> = None;
    while i + 2 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        if let Some(start) = nal_start {
            if i > start {
                nalus.push(&data[start..i]);
            }
        }
        i += sc_len;
        nal_start = Some(i);
    }
    if let Some(start) = nal_start {
        if start < data.len() {
            nalus.push(&data[start..]);
        }
    }
    nalus
}

pub fn nal_type(nalu: &[u8]) -> Option<u8> {
    nalu.first().map(|b| b & 0x1f)
}

pub fn contains_idr(data: &[u8]) -> bool {
    annexb_nalus(data)
        .iter()
        .any(|n| nal_type(n) == Some(NAL_IDR_SLICE))
}

pub fn is_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(START_CODE_4)
}

/// Converts 4-byte length-prefixed AVCC into Annex-B if needed.
pub fn ensure_annexb(data: &[u8]) -> Bytes {
    if data.is_empty() || is_annexb(data) {
        return Bytes::copy_from_slice(data);
    }
    let mut out = BytesMut::with_capacity(data.len() + 16);
    let mut offset = 0usize;
    while offset + 4 <= data.len() {
        let len = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        offset += 4;
        if len == 0 || offset + len > data.len() {
            return Bytes::copy_from_slice(data);
        }
        out.put_slice(START_CODE_4);
        out.put_slice(&data[offset..offset + len]);
        offset += len;
    }
    if offset == data.len() && !out.is_empty() {
        out.freeze()
    } else {
        Bytes::copy_from_slice(data)
    }
}

/// Caches Annex-B SPS/PPS so each IDR carries fresh parameter sets for STAP-A packetization.
#[derive(Debug, Default, Clone)]
pub struct H264ConfigCache {
    config: Option<Bytes>,
    awaiting_config: bool,
}

impl H264ConfigCache {
    pub fn reset(&mut self) {
        self.config = None;
        self.awaiting_config = true;
    }

    pub fn set_config(&mut self, data: Bytes) {
        let annexb = ensure_annexb(&data);
        let nalus = annexb_nalus(&annexb);
        let has_sps = nalus.iter().any(|n| nal_type(n) == Some(NAL_SPS));
        let has_pps = nalus.iter().any(|n| nal_type(n) == Some(NAL_PPS));
        if has_sps || has_pps {
            let mut combined = BytesMut::new();
            if let Some(prev) = &self.config {
                for nal in annexb_nalus(prev) {
                    let ty = nal_type(nal);
                    if (ty == Some(NAL_SPS) && !has_sps) || (ty == Some(NAL_PPS) && !has_pps) {
                        combined.put_slice(START_CODE_4);
                        combined.put_slice(nal);
                    }
                }
            }
            for nal in nalus {
                if matches!(nal_type(nal), Some(NAL_SPS | NAL_PPS)) {
                    combined.put_slice(START_CODE_4);
                    combined.put_slice(nal);
                }
            }
            if !combined.is_empty() {
                self.config = Some(combined.freeze());
            } else {
                self.config = Some(annexb);
            }
            if has_sps && has_pps {
                self.awaiting_config = false;
            }
        }
    }

    pub fn ready(&self) -> bool {
        self.config.is_some() && !self.awaiting_config
    }

    /// Returns the Annex-B frame to packetize, or None if waiting for SPS/PPS after rotation.
    pub fn prepare_frame(&self, keyframe: bool, frame: &[u8]) -> Option<Bytes> {
        let frame = ensure_annexb(frame);
        let is_idr = keyframe || contains_idr(&frame);
        if !self.ready() {
            return is_idr.then_some(frame);
        }
        if is_idr {
            if let Some(cfg) = &self.config {
                let mut out = BytesMut::with_capacity(cfg.len() + frame.len());
                out.put_slice(cfg);
                out.put_slice(&frame);
                return Some(out.freeze());
            }
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::rtp::codecs::h264::{H264Payloader, STAPA_NALU_TYPE};
    use webrtc::rtp::packetizer::Payloader;

    #[test]
    fn annexb_split_and_avcc_conversion() {
        let data = [
            0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88,
        ];
        let nalus = annexb_nalus(&data);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nal_type(nalus[0]), Some(NAL_SPS));
        assert_eq!(nal_type(nalus[1]), Some(NAL_PPS));
        assert_eq!(nal_type(nalus[2]), Some(NAL_IDR_SLICE));
        assert!(contains_idr(&data));

        let avcc = [0, 0, 0, 2, 0x67, 0x42, 0, 0, 0, 2, 0x68, 0xce];
        let converted = ensure_annexb(&avcc);
        assert!(is_annexb(&converted));
        assert_eq!(annexb_nalus(&converted).len(), 2);
    }

    #[test]
    fn config_cache_and_payloader_emit_stapa_before_idr() {
        let mut cache = H264ConfigCache::default();
        cache.reset();
        let p_frame = [0, 0, 0, 1, 0x41, 0x9a];
        assert!(cache.prepare_frame(false, &p_frame).is_none());

        let cfg = [
            0, 0, 0, 1, 0x67, 0x42, 0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x06,
        ];
        cache.set_config(Bytes::copy_from_slice(&cfg));
        assert!(cache.ready());

        let idr = [0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21];
        let prepared = cache.prepare_frame(true, &idr).unwrap();
        let mut payloader = H264Payloader::default();
        let payloads = payloader.payload(1200, &prepared).unwrap();
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0][0] & 0x1f, STAPA_NALU_TYPE);
        assert_eq!(payloads[1][0] & 0x1f, NAL_IDR_SLICE);

        cache.reset();
        assert!(!cache.ready());
        assert!(cache.prepare_frame(false, &p_frame).is_none());
        assert!(cache.prepare_frame(true, &idr).is_some());
    }
}
