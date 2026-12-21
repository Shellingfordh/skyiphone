use std::sync::Arc;

use anyhow::{Context, Result};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_HEVC, MIME_TYPE_OPUS};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::RTCDataChannel;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtcp::receiver_report::ReceiverReport;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability, RTPCodecType,
};
use webrtc::rtp_transceiver::rtp_sender::RTCRtpSender;
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;

use crate::adapt::{rtt_ms_from_rtcp, system_time_to_ntp};
use crate::reconnect::NetworkSample;
use crate::scrcpy::VideoCodec;

#[derive(Debug, Clone, Default)]
pub struct RtcpStats {
    pub sample: NetworkSample,
    pub pli_fir_count: u64,
}

pub const DATA_CHANNEL_LABEL: &str = "skydive_v1";
pub const H264_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";

pub struct RtcPeer {
    pub pc: Arc<RTCPeerConnection>,
    pub video_track: Arc<TrackLocalStaticSample>,
    pub audio_track: Arc<TrackLocalStaticSample>,
    pub data_channel: Arc<RTCDataChannel>,
}

pub fn configure_media_engine() -> Result<MediaEngine> {
    let mut media_engine = MediaEngine::default();
    media_engine.register_default_codecs()?;
    register_common_header_extensions(&mut media_engine)?;
    Ok(media_engine)
}

pub fn configure_media_engine_for_codec(codec: VideoCodec) -> Result<MediaEngine> {
    let mut media_engine = MediaEngine::default();
    media_engine.register_codec(
        RTCRtpCodecParameters {
            capability: RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: 111,
            ..Default::default()
        },
        RTPCodecType::Audio,
    )?;
    let (mime_type, fmtp, payload_type) = match codec {
        VideoCodec::H264 => (MIME_TYPE_H264, H264_FMTP, 125),
        VideoCodec::H265 => (MIME_TYPE_HEVC, "", 126),
    };
    let rtcp_feedback = vec![
        RTCPFeedback {
            typ: "goog-remb".to_owned(),
            parameter: String::new(),
        },
        RTCPFeedback {
            typ: "ccm".to_owned(),
            parameter: "fir".to_owned(),
        },
        RTCPFeedback {
            typ: "nack".to_owned(),
            parameter: String::new(),
        },
        RTCPFeedback {
            typ: "nack".to_owned(),
            parameter: "pli".to_owned(),
        },
    ];
    media_engine.register_codec(
        RTCRtpCodecParameters {
            capability: RTCRtpCodecCapability {
                mime_type: mime_type.to_owned(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: fmtp.to_owned(),
                rtcp_feedback,
            },
            payload_type,
            ..Default::default()
        },
        RTPCodecType::Video,
    )?;
    register_common_header_extensions(&mut media_engine)?;
    Ok(media_engine)
}

fn register_common_header_extensions(media_engine: &mut MediaEngine) -> Result<()> {
    for kind in [RTPCodecType::Audio, RTPCodecType::Video] {
        media_engine.register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: webrtc::sdp::extmap::SDES_MID_URI.to_owned(),
            },
            kind,
            None,
        )?;
    }
    Ok(())
}

pub async fn create_peer_and_offer() -> Result<(RtcPeer, String)> {
    create_peer_and_offer_with_codec(VideoCodec::H264).await
}

pub async fn create_peer_and_offer_with_codec(codec: VideoCodec) -> Result<(RtcPeer, String)> {
    let mut media_engine = configure_media_engine_for_codec(codec)?;

    let mut registry = Registry::new();
    registry = register_default_interceptors(registry, &mut media_engine)?;

    let mut settings = SettingEngine::default();
    settings.set_ip_filter(Box::new(|ip| match ip {
        std::net::IpAddr::V6(v6) => !v6.is_unicast_link_local(),
        std::net::IpAddr::V4(_) => true,
    }));

    let api = APIBuilder::new()
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .with_setting_engine(settings)
        .build();

    let config = RTCConfiguration::default();
    let pc = Arc::new(
        api.new_peer_connection(config)
            .await
            .context("failed to create RTCPeerConnection")?,
    );

    let audio_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48_000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
            rtcp_feedback: vec![],
        },
        "audio0".to_owned(),
        "stream0".to_owned(),
    ));
    let (mime_type, fmtp) = match codec {
        VideoCodec::H264 => (MIME_TYPE_H264, H264_FMTP),
        VideoCodec::H265 => (MIME_TYPE_HEVC, ""),
    };
    let video_track = Arc::new(TrackLocalStaticSample::new(
        RTCRtpCodecCapability {
            mime_type: mime_type.to_owned(),
            clock_rate: 90_000,
            channels: 0,
            sdp_fmtp_line: fmtp.to_owned(),
            rtcp_feedback: vec![],
        },
        "video0".to_owned(),
        "stream0".to_owned(),
    ));

    pc.add_track(audio_track.clone() as Arc<dyn TrackLocal + Send + Sync>)
        .await
        .context("failed to add audio track")?;
    pc.add_track(video_track.clone() as Arc<dyn TrackLocal + Send + Sync>)
        .await
        .context("failed to add video track")?;

    let dc = pc
        .create_data_channel(
            DATA_CHANNEL_LABEL,
            Some(RTCDataChannelInit {
                ordered: Some(true),
                ..Default::default()
            }),
        )
        .await
        .context("failed to create skydive_v1 data channel")?;

    let mut gathering_done = pc.gathering_complete_promise().await;
    let offer = pc.create_offer(None).await.context("create_offer failed")?;
    pc.set_local_description(offer)
        .await
        .context("set_local_description failed")?;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), gathering_done.recv()).await;

    let local = pc
        .local_description()
        .await
        .context("missing local description after ICE gathering")?;
    Ok((
        RtcPeer {
            pc,
            video_track,
            audio_track,
            data_channel: dc,
        },
        local.sdp,
    ))
}

impl RtcPeer {
    pub async fn apply_answer(&self, answer_sdp: &str) -> Result<()> {
        self.apply_answer_with_codec(answer_sdp, VideoCodec::H264)
            .await
    }

    pub async fn apply_answer_with_codec(&self, answer_sdp: &str, codec: VideoCodec) -> Result<()> {
        if !answer_supports_codec(answer_sdp, codec) {
            let label = match codec {
                VideoCodec::H264 => "video/H264",
                VideoCodec::H265 => "video/H265",
            };
            let hint = match codec {
                VideoCodec::H264 => "this endpoint did not accept H.264 video",
                VideoCodec::H265 => {
                    "this endpoint does not support H.265/HEVC (Skydive currently negotiates H.264 only; use --video-codec h264)"
                }
            };
            anyhow::bail!("remote WebRTC peer did not negotiate {label} in its SDP answer; {hint}");
        }
        let answer = RTCSessionDescription::answer(answer_sdp.to_owned())
            .context("invalid SDP answer from Skydive")?;
        self.pc
            .set_remote_description(answer)
            .await
            .context("set_remote_description failed")?;
        Ok(())
    }

    pub fn spawn_rtcp_keyframe_listener<F>(
        &self,
        sender: Arc<RTCRtpSender>,
        on_keyframe: F,
        stats: Arc<tokio::sync::Mutex<RtcpStats>>,
    ) where
        F: Fn() + Send + Sync + 'static,
    {
        let on_keyframe = Arc::new(on_keyframe);
        tokio::spawn(async move {
            while let Ok((pkts, _)) = sender.read_rtcp().await {
                let needs_idr = pkts.iter().any(|p| {
                    p.as_any().is::<PictureLossIndication>() || p.as_any().is::<FullIntraRequest>()
                });
                let (msw, lsw) = system_time_to_ntp(std::time::SystemTime::now());
                let mut latest_loss = None;
                let mut latest_rtt = None;
                for p in &pkts {
                    if let Some(rr) = p.as_any().downcast_ref::<ReceiverReport>() {
                        for rep in &rr.reports {
                            latest_loss = Some(rep.fraction_lost as f64 / 256.0);
                            if let Some(rtt) =
                                rtt_ms_from_rtcp(rep.last_sender_report, rep.delay, msw, lsw)
                            {
                                latest_rtt = Some(rtt);
                            }
                        }
                    }
                }
                {
                    let mut s = stats.lock().await;
                    if let Some(loss) = latest_loss {
                        s.sample.fraction_lost = loss;
                    }
                    if latest_rtt.is_some() {
                        s.sample.rtt_ms = latest_rtt;
                    }
                    if needs_idr {
                        s.pli_fir_count += 1;
                    }
                }
                if needs_idr {
                    tracing::debug!("received PLI/FIR; requesting scrcpy keyframe reset");
                    on_keyframe();
                }
            }
        });
    }
}

pub fn answer_supports_codec(answer_sdp: &str, codec: VideoCodec) -> bool {
    let needles: &[&str] = match codec {
        VideoCodec::H264 => &["H264/90000"],
        VideoCodec::H265 => &["H265/90000", "HEVC/90000"],
    };
    let mut in_video = false;
    for line in answer_sdp.lines() {
        let line = line.trim();
        if let Some(m) = line.strip_prefix("m=") {
            let mut cols = m.split_whitespace();
            in_video = cols.next() == Some("video") && cols.next().is_some_and(|port| port != "0");
        } else if in_video {
            let upper = line.to_ascii_uppercase();
            if let Some(rtpmap) = upper.strip_prefix("A=RTPMAP:") {
                if needles.iter().any(|needle| rtpmap.contains(needle)) {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_negotiated_video_codecs_in_sdp_answer() {
        let h264_only = "v=0\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
            a=rtpmap:111 opus/48000/2\r\n\
            m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
            a=rtpmap:102 H264/90000\r\n\
            a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n";
        assert!(answer_supports_codec(h264_only, VideoCodec::H264));
        assert!(!answer_supports_codec(h264_only, VideoCodec::H265));

        let h265_negotiated = "v=0\r\n\
            m=video 9 UDP/TLS/RTP/SAVPF 116\r\n\
            a=rtpmap:116 H265/90000\r\n";
        assert!(answer_supports_codec(h265_negotiated, VideoCodec::H265));
        assert!(!answer_supports_codec(h265_negotiated, VideoCodec::H264));

        let hevc_alias = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 116\r\na=rtpmap:116 hevc/90000\r\n";
        assert!(answer_supports_codec(hevc_alias, VideoCodec::H265));

        let rejected_video = "v=0\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
            a=rtpmap:111 opus/48000/2\r\n\
            m=video 0 UDP/TLS/RTP/SAVPF 116\r\n\
            a=rtpmap:116 H265/90000\r\n";
        assert!(!answer_supports_codec(rejected_video, VideoCodec::H265));
        assert!(!answer_supports_codec(rejected_video, VideoCodec::H264));
    }

    #[tokio::test]
    async fn offer_advertises_only_requested_video_codec() {
        let (h264_peer, h264_offer) = create_peer_and_offer_with_codec(VideoCodec::H264)
            .await
            .unwrap();
        assert!(h264_offer.contains("H264/90000"));
        assert!(!h264_offer.contains("H265/90000"));
        let _ = h264_peer.pc.close().await;

        let (h265_peer, h265_offer) = create_peer_and_offer_with_codec(VideoCodec::H265)
            .await
            .unwrap();
        assert!(h265_offer.contains("H265/90000"));
        assert!(!h265_offer.contains("H264/90000"));
        let _ = h265_peer.pc.close().await;
    }
}
