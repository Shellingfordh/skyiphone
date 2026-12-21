use bytes::{BufMut, Bytes, BytesMut};

use super::h264::{annexb_nalus, ensure_annexb, START_CODE_4};

pub const HEVC_NAL_IDR_W_RADL: u8 = 19;
pub const HEVC_NAL_IDR_N_LP: u8 = 20;
pub const HEVC_NAL_CRA: u8 = 21;
pub const HEVC_NAL_VPS: u8 = 32;
pub const HEVC_NAL_SPS: u8 = 33;
pub const HEVC_NAL_PPS: u8 = 34;

pub fn hevc_nal_type(nalu: &[u8]) -> Option<u8> {
    nalu.first().map(|b| (b >> 1) & 0x3f)
}

pub fn is_hevc_keyframe(data: &[u8]) -> bool {
    annexb_nalus(data).iter().any(|n| {
        matches!(
            hevc_nal_type(n),
            Some(HEVC_NAL_IDR_W_RADL | HEVC_NAL_IDR_N_LP | HEVC_NAL_CRA)
        )
    })
}

/// Caches Annex-B VPS/SPS/PPS and emits config as a standalone sample before IDR slices
/// (webrtc-rs HevcPayloader expects parameter sets in a separate sample from slices).
#[derive(Debug, Default, Clone)]
pub struct HevcConfigCache {
    config: Option<Bytes>,
    awaiting_config: bool,
}

impl HevcConfigCache {
    pub fn reset(&mut self) {
        self.config = None;
        self.awaiting_config = true;
    }

    pub fn ready(&self) -> bool {
        self.config.is_some() && !self.awaiting_config
    }

    pub fn set_config(&mut self, data: Bytes) {
        let annexb = ensure_annexb(&data);
        let nalus = annexb_nalus(&annexb);
        let has_vps = nalus.iter().any(|n| hevc_nal_type(n) == Some(HEVC_NAL_VPS));
        let has_sps = nalus.iter().any(|n| hevc_nal_type(n) == Some(HEVC_NAL_SPS));
        let has_pps = nalus.iter().any(|n| hevc_nal_type(n) == Some(HEVC_NAL_PPS));
        let mut out = BytesMut::new();
        for n in nalus {
            if matches!(
                hevc_nal_type(n),
                Some(HEVC_NAL_VPS | HEVC_NAL_SPS | HEVC_NAL_PPS)
            ) {
                out.put_slice(START_CODE_4);
                out.put_slice(n);
            }
        }
        if !out.is_empty() {
            self.config = Some(out.freeze());
        }
        if has_vps && has_sps && has_pps {
            self.awaiting_config = false;
        }
    }

    pub fn prepare_frame(&self, keyframe: bool, frame: &[u8]) -> Option<Bytes> {
        let frame = ensure_annexb(frame);
        if !self.ready() {
            return (keyframe || is_hevc_keyframe(&frame)).then_some(frame);
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hevc_nal_types_and_config() {
        let vps = [0x40, 0x01];
        let sps = [0x42, 0x01];
        let pps = [0x44, 0x01];
        let idr = [0x26, 0x01, 0xaf];
        assert_eq!(hevc_nal_type(&vps), Some(HEVC_NAL_VPS));
        assert_eq!(hevc_nal_type(&sps), Some(HEVC_NAL_SPS));
        assert_eq!(hevc_nal_type(&pps), Some(HEVC_NAL_PPS));
        assert_eq!(hevc_nal_type(&idr), Some(HEVC_NAL_IDR_W_RADL));

        let mut annexb = Vec::new();
        for n in [&vps[..], &sps[..], &pps[..], &idr[..]] {
            annexb.extend_from_slice(START_CODE_4);
            annexb.extend_from_slice(n);
        }
        assert!(is_hevc_keyframe(&annexb));
        let mut cache = HevcConfigCache::default();
        cache.reset();
        cache.set_config(Bytes::from(annexb.clone()));
        assert!(cache.ready());
    }
}
