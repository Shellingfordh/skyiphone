use anyhow::{bail, Context, Result};
use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt};

pub const FLAG_STREAM_META: u64 = 1 << 63;
pub const FLAG_CODEC_CONFIG: u64 = 1 << 62;
pub const FLAG_KEYFRAME: u64 = 1 << 61;
pub const PTS_MASK: u64 = (1 << 61) - 1;
pub const MAX_PACKET_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamHandshake {
    pub device_name: String,
    pub codec_id: [u8; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub pts_flags: u64,
    pub size: u32,
}

impl PacketHeader {
    pub fn parse(raw: [u8; 12]) -> Self {
        let pts_flags = u64::from_be_bytes(raw[..8].try_into().expect("8 bytes"));
        let size = u32::from_be_bytes(raw[8..12].try_into().expect("4 bytes"));
        Self { pts_flags, size }
    }

    pub fn is_stream_meta(&self) -> bool {
        self.pts_flags & FLAG_STREAM_META != 0
    }

    pub fn is_codec_config(&self) -> bool {
        !self.is_stream_meta() && (self.pts_flags & FLAG_CODEC_CONFIG != 0)
    }

    pub fn is_keyframe(&self) -> bool {
        !self.is_stream_meta() && !self.is_codec_config() && (self.pts_flags & FLAG_KEYFRAME != 0)
    }

    pub fn pts_us(&self) -> u64 {
        self.pts_flags & PTS_MASK
    }

    pub fn meta_dimensions(&self) -> Option<(u32, u32)> {
        self.is_stream_meta()
            .then_some(((self.pts_flags & 0xffff_ffff) as u32, self.size))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoPacket {
    StreamMeta {
        width: u32,
        height: u32,
    },
    CodecConfig {
        data: Bytes,
    },
    Frame {
        keyframe: bool,
        pts_us: u64,
        data: Bytes,
    },
}

pub async fn read_handshake<R: AsyncRead + Unpin>(reader: &mut R) -> Result<StreamHandshake> {
    let mut dummy = [0u8; 1];
    reader
        .read_exact(&mut dummy)
        .await
        .context("failed reading scrcpy dummy byte")?;
    if dummy[0] != 0 {
        bail!("unexpected scrcpy dummy byte: 0x{:02x}", dummy[0]);
    }
    let mut raw_name = [0u8; 64];
    reader
        .read_exact(&mut raw_name)
        .await
        .context("failed reading scrcpy device metadata")?;
    let mut codec_id = [0u8; 4];
    reader
        .read_exact(&mut codec_id)
        .await
        .context("failed reading scrcpy codec id")?;
    if &codec_id != b"h264" && &codec_id != b"h265" {
        bail!(
            "unsupported scrcpy codec id {:?} (expected h264 or h265)",
            String::from_utf8_lossy(&codec_id)
        );
    }
    let end = raw_name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw_name.len());
    let device_name = String::from_utf8_lossy(&raw_name[..end]).into_owned();
    Ok(StreamHandshake {
        device_name,
        codec_id,
    })
}

pub async fn read_video_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<VideoPacket>> {
    let mut hdr_buf = [0u8; 12];
    match reader.read_exact(&mut hdr_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e).context("failed reading scrcpy packet header"),
    }
    decode_video_packet(hdr_buf, reader).await.map(Some)
}

pub async fn decode_video_packet<R: AsyncRead + Unpin>(
    raw_header: [u8; 12],
    reader: &mut R,
) -> Result<VideoPacket> {
    let hdr = PacketHeader::parse(raw_header);
    if let Some((width, height)) = hdr.meta_dimensions() {
        return Ok(VideoPacket::StreamMeta { width, height });
    }
    let size = hdr.size as usize;
    if size > MAX_PACKET_BYTES {
        bail!("scrcpy packet size {size} exceeds limit {MAX_PACKET_BYTES}");
    }
    let mut payload = vec![0u8; size];
    if size > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .context("failed reading scrcpy packet payload")?;
    }
    let data = Bytes::from(payload);
    if hdr.is_codec_config() {
        Ok(VideoPacket::CodecConfig { data })
    } else {
        Ok(VideoPacket::Frame {
            keyframe: hdr.is_keyframe(),
            pts_us: hdr.pts_us(),
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use super::*;

    struct FragmentedReader {
        inner: Cursor<Vec<u8>>,
        max_chunk: usize,
    }

    impl AsyncRead for FragmentedReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let limit = buf.remaining().min(self.max_chunk);
            if limit == 0 {
                return Poll::Ready(Ok(()));
            }
            let pos = self.inner.position() as usize;
            let data = self.inner.get_ref();
            if pos >= data.len() {
                return Poll::Ready(Ok(()));
            }
            let n = limit.min(data.len() - pos);
            buf.put_slice(&data[pos..pos + n]);
            self.inner.set_position((pos + n) as u64);
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn header_flags_and_pts_mask() {
        let meta = PacketHeader::parse([0x80, 0, 0, 0, 0, 0, 0x01, 0xe0, 0, 0, 0x04, 0x20]);
        assert!(meta.is_stream_meta());
        assert!(!meta.is_codec_config());
        assert_eq!(meta.meta_dimensions(), Some((480, 1056)));

        let mut cfg_raw = [0u8; 12];
        cfg_raw[..8].copy_from_slice(&FLAG_CODEC_CONFIG.to_be_bytes());
        cfg_raw[8..].copy_from_slice(&12u32.to_be_bytes());
        let cfg = PacketHeader::parse(cfg_raw);
        assert!(cfg.is_codec_config());
        assert!(!cfg.is_keyframe());

        let pts = 0x0001_ffff_1234_5678u64;
        let mut kf_raw = [0u8; 12];
        kf_raw[..8].copy_from_slice(&(FLAG_KEYFRAME | pts).to_be_bytes());
        kf_raw[8..].copy_from_slice(&64u32.to_be_bytes());
        let kf = PacketHeader::parse(kf_raw);
        assert!(kf.is_keyframe());
        assert_eq!(kf.pts_us(), pts);
    }

    #[tokio::test]
    async fn parses_fragmented_handshake_and_packets() {
        let mut stream = Vec::new();
        stream.push(0u8);
        let mut name = [0u8; 64];
        name[..11].copy_from_slice(b"OPPO PHY110");
        stream.extend_from_slice(&name);
        stream.extend_from_slice(b"h264");

        stream.extend_from_slice(&(FLAG_STREAM_META | 480).to_be_bytes());
        stream.extend_from_slice(&1056u32.to_be_bytes());

        let sps_pps = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce];
        stream.extend_from_slice(&FLAG_CODEC_CONFIG.to_be_bytes());
        stream.extend_from_slice(&(sps_pps.len() as u32).to_be_bytes());
        stream.extend_from_slice(&sps_pps);

        let idr = [0, 0, 0, 1, 0x65, 0x88, 0x84];
        stream.extend_from_slice(&(FLAG_KEYFRAME | 123_456u64).to_be_bytes());
        stream.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        stream.extend_from_slice(&idr);

        for chunk in [1, 2, 3, 7, 64] {
            let mut reader = FragmentedReader {
                inner: Cursor::new(stream.clone()),
                max_chunk: chunk,
            };
            let hs = read_handshake(&mut reader).await.unwrap();
            assert_eq!(hs.device_name, "OPPO PHY110");
            assert_eq!(&hs.codec_id, b"h264");

            let p1 = read_video_packet(&mut reader).await.unwrap().unwrap();
            assert_eq!(
                p1,
                VideoPacket::StreamMeta {
                    width: 480,
                    height: 1056
                }
            );
            let p2 = read_video_packet(&mut reader).await.unwrap().unwrap();
            assert_eq!(
                p2,
                VideoPacket::CodecConfig {
                    data: Bytes::copy_from_slice(&sps_pps)
                }
            );
            let p3 = read_video_packet(&mut reader).await.unwrap().unwrap();
            assert_eq!(
                p3,
                VideoPacket::Frame {
                    keyframe: true,
                    pts_us: 123_456,
                    data: Bytes::copy_from_slice(&idr),
                }
            );
            assert!(read_video_packet(&mut reader).await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn rejects_invalid_handshake_and_oversized_packets() {
        let mut bad_codec = vec![0u8];
        bad_codec.extend_from_slice(&[0u8; 64]);
        bad_codec.extend_from_slice(b"vp09");
        assert!(read_handshake(&mut Cursor::new(bad_codec)).await.is_err());

        let mut huge = Vec::new();
        huge.extend_from_slice(&0u64.to_be_bytes());
        huge.extend_from_slice(&((MAX_PACKET_BYTES as u32) + 1).to_be_bytes());
        assert!(read_video_packet(&mut Cursor::new(huge)).await.is_err());
    }
}
