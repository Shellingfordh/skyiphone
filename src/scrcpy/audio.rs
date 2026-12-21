use anyhow::{bail, Context, Result};
use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::protocol::{FLAG_CODEC_CONFIG, MAX_PACKET_BYTES, PTS_MASK};

pub const CODEC_OPUS: [u8; 4] = *b"opus";
pub const CODEC_DISABLED: [u8; 4] = [0, 0, 0, 0];
pub const CODEC_RAW: [u8; 4] = *b"raw ";
pub const CODEC_AAC: [u8; 4] = *b"aac ";
pub const CODEC_FLAC: [u8; 4] = *b"flac";

/// scrcpy v5.1 audio socket starts directly with a 4-byte codec ID (no dummy byte).
/// `[0, 0, 0, 0]` indicates audio capture is disabled or unsupported on the device.
pub async fn read_audio_codec_id<R: AsyncRead + Unpin>(reader: &mut R) -> Result<[u8; 4]> {
    let mut codec = [0u8; 4];
    reader
        .read_exact(&mut codec)
        .await
        .context("failed reading scrcpy audio codec id")?;
    Ok(codec)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioPacket {
    /// MediaCodec CSD-0 (`OpusHead` header on Android, PTS flag bit62).
    Config { data: Bytes },
    /// Raw compressed audio frame (`pts_us` = low 61 bits of pts_flags).
    Frame { pts_us: u64, data: Bytes },
}

/// Audio packets share the 12-byte big-endian `[pts_flags: u64][size: u32]` framing with video.
pub async fn read_audio_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<AudioPacket>> {
    let mut hdr = [0u8; 12];
    match reader.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e).context("failed reading scrcpy audio packet header"),
    }
    let pts_flags = u64::from_be_bytes(hdr[..8].try_into().expect("8 bytes"));
    let size = u32::from_be_bytes(hdr[8..12].try_into().expect("4 bytes")) as usize;
    if size > MAX_PACKET_BYTES {
        bail!("scrcpy audio packet size {size} exceeds limit");
    }
    let mut payload = vec![0u8; size];
    if size > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .context("failed reading scrcpy audio packet payload")?;
    }
    let data = Bytes::from(payload);
    if pts_flags & FLAG_CODEC_CONFIG != 0 {
        Ok(Some(AudioPacket::Config { data }))
    } else {
        Ok(Some(AudioPacket::Frame {
            pts_us: pts_flags & PTS_MASK,
            data,
        }))
    }
}

/// Strips MediaCodec's `OpusHead` identification header if present; audio RTP payload uses raw Opus frames.
pub fn is_opus_head(data: &[u8]) -> bool {
    data.starts_with(b"OpusHead")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[tokio::test]
    async fn parses_opus_codec_header_and_fragmented_packets() {
        let mut wire = Vec::new();
        wire.extend_from_slice(b"opus");
        let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\x00\x00\x00\x00\x00";
        wire.extend_from_slice(&FLAG_CODEC_CONFIG.to_be_bytes());
        wire.extend_from_slice(&(head.len() as u32).to_be_bytes());
        wire.extend_from_slice(head);
        let frame: &'static [u8] = &[0xfc, 0x12, 0x34, 0x56, 0x78];
        wire.extend_from_slice(&98_765u64.to_be_bytes());
        wire.extend_from_slice(&(frame.len() as u32).to_be_bytes());
        wire.extend_from_slice(frame);

        let mut cursor = Cursor::new(wire);
        assert_eq!(read_audio_codec_id(&mut cursor).await.unwrap(), CODEC_OPUS);
        assert_eq!(
            read_audio_packet(&mut cursor).await.unwrap(),
            Some(AudioPacket::Config {
                data: Bytes::from_static(head)
            })
        );
        assert_eq!(
            read_audio_packet(&mut cursor).await.unwrap(),
            Some(AudioPacket::Frame {
                pts_us: 98_765,
                data: Bytes::from_static(frame),
            })
        );
        assert_eq!(read_audio_packet(&mut cursor).await.unwrap(), None);
        assert!(is_opus_head(head));
    }

    #[tokio::test]
    async fn parses_disabled_audio_marker() {
        let mut cursor = Cursor::new(vec![0u8; 4]);
        assert_eq!(
            read_audio_codec_id(&mut cursor).await.unwrap(),
            CODEC_DISABLED
        );
        assert!(read_audio_packet(&mut cursor).await.unwrap().is_none());
    }
}
