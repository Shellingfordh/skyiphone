use std::time::Duration;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionKind {
    Usb,
    Wireless,
}

impl ConnectionKind {
    pub fn from_serial(serial: &str) -> Self {
        if serial.contains(':') {
            Self::Wireless
        } else {
            Self::Usb
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamTier {
    pub bitrate: u32,
    pub fps: u32,
}

impl StreamTier {
    pub const USB_DEFAULT: Self = Self {
        bitrate: 4_000_000,
        fps: 24,
    };
    pub const WIRELESS_DEFAULT: Self = Self {
        bitrate: 2_000_000,
        fps: 15,
    };
    pub const MIN_BITRATE: u32 = 600_000;
    pub const MIN_FPS: u32 = 8;

    pub fn default_for(kind: ConnectionKind) -> Self {
        match kind {
            ConnectionKind::Usb => Self::USB_DEFAULT,
            ConnectionKind::Wireless => Self::WIRELESS_DEFAULT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReconnectPolicy {
    Never,
    ScrcpyOnly,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisconnectKind {
    ScrcpyEof,
    AdbOffline,
    SessionClosed,
    HandshakeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectDecision {
    RetryScrcpy { delay: Duration, attempt: u32 },
    RetryFullSession { delay: Duration, attempt: u32 },
    GiveUp,
}

/// Exponential backoff state machine for USB/Wi-Fi drops and session failures.
#[derive(Debug, Clone)]
pub struct ReconnectMachine {
    pub policy: ReconnectPolicy,
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    attempt: u32,
}

impl ReconnectMachine {
    pub fn new(policy: ReconnectPolicy, max_attempts: u32) -> Self {
        Self {
            policy,
            max_attempts,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            attempt: 0,
        }
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    pub fn on_connected(&mut self) {
        self.attempt = 0;
    }

    pub fn on_disconnect(&mut self, kind: DisconnectKind) -> ReconnectDecision {
        let session_level = matches!(
            kind,
            DisconnectKind::SessionClosed | DisconnectKind::HandshakeFailed
        );
        let allowed = match self.policy {
            ReconnectPolicy::Never => false,
            ReconnectPolicy::ScrcpyOnly => !session_level,
            ReconnectPolicy::Always => true,
        };
        if !allowed || self.attempt >= self.max_attempts {
            return ReconnectDecision::GiveUp;
        }
        let exp = self.attempt.min(16);
        let delay = (self.base_delay * 2u32.pow(exp)).min(self.max_delay);
        self.attempt += 1;
        if session_level {
            ReconnectDecision::RetryFullSession {
                delay,
                attempt: self.attempt,
            }
        } else {
            ReconnectDecision::RetryScrcpy {
                delay,
                attempt: self.attempt,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetworkSample {
    pub fraction_lost: f64,
    pub rtt_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateAdjustment {
    Hold,
    Decrease(StreamTier),
    Increase(StreamTier),
}

/// Adjusts scrcpy encoder bitrate/fps from RTCP loss & RTT with hysteresis and cooldown.
#[derive(Debug, Clone)]
pub struct AdaptiveBitrate {
    pub target: StreamTier,
    pub current: StreamTier,
    bad_windows: u32,
    good_windows: u32,
    cooldown_windows: u32,
    pub enabled: bool,
}

impl AdaptiveBitrate {
    pub fn new(initial: StreamTier, enabled: bool) -> Self {
        Self {
            target: initial,
            current: initial,
            bad_windows: 0,
            good_windows: 0,
            cooldown_windows: 0,
            enabled,
        }
    }

    pub fn observe(&mut self, sample: NetworkSample) -> BitrateAdjustment {
        if !self.enabled {
            return BitrateAdjustment::Hold;
        }
        if self.cooldown_windows > 0 {
            self.cooldown_windows -= 1;
            return BitrateAdjustment::Hold;
        }
        let rtt = sample.rtt_ms.unwrap_or(0.0);
        let congested = sample.fraction_lost >= 0.05 || rtt >= 300.0;
        let healthy = sample.fraction_lost <= 0.01 && (sample.rtt_ms.is_none() || rtt <= 120.0);

        if congested {
            self.bad_windows += 1;
            self.good_windows = 0;
            if self.bad_windows >= 2 && self.current.bitrate > StreamTier::MIN_BITRATE {
                let next = StreamTier {
                    bitrate: ((self.current.bitrate as f64 * 0.70) as u32)
                        .max(StreamTier::MIN_BITRATE),
                    fps: (self.current.fps.saturating_sub(3)).max(StreamTier::MIN_FPS),
                };
                self.current = next;
                self.bad_windows = 0;
                self.cooldown_windows = 2;
                return BitrateAdjustment::Decrease(next);
            }
        } else if healthy {
            self.good_windows += 1;
            self.bad_windows = 0;
            if self.good_windows >= 6 && self.current.bitrate < self.target.bitrate {
                let next = StreamTier {
                    bitrate: ((self.current.bitrate as f64 * 1.25) as u32).min(self.target.bitrate),
                    fps: (self.current.fps + 2).min(self.target.fps),
                };
                self.current = next;
                self.good_windows = 0;
                self.cooldown_windows = 3;
                return BitrateAdjustment::Increase(next);
            }
        } else {
            self.bad_windows = 0;
            self.good_windows = 0;
        }
        BitrateAdjustment::Hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_kind_and_default_tiers() {
        assert_eq!(ConnectionKind::from_serial("cd198c0"), ConnectionKind::Usb);
        assert_eq!(
            ConnectionKind::from_serial("192.168.1.10:5555"),
            ConnectionKind::Wireless
        );
        assert_eq!(
            StreamTier::default_for(ConnectionKind::Usb),
            StreamTier {
                bitrate: 4_000_000,
                fps: 24
            }
        );
        assert_eq!(
            StreamTier::default_for(ConnectionKind::Wireless),
            StreamTier {
                bitrate: 2_000_000,
                fps: 15
            }
        );
    }

    #[test]
    fn reconnect_backoff_and_policies() {
        let mut m = ReconnectMachine::new(ReconnectPolicy::ScrcpyOnly, 3);
        let d1 = m.on_disconnect(DisconnectKind::ScrcpyEof);
        assert_eq!(
            d1,
            ReconnectDecision::RetryScrcpy {
                delay: Duration::from_millis(500),
                attempt: 1
            }
        );
        let d2 = m.on_disconnect(DisconnectKind::AdbOffline);
        assert_eq!(
            d2,
            ReconnectDecision::RetryScrcpy {
                delay: Duration::from_secs(1),
                attempt: 2
            }
        );
        assert_eq!(
            m.on_disconnect(DisconnectKind::SessionClosed),
            ReconnectDecision::GiveUp
        );
        m.on_connected();
        assert_eq!(m.attempt(), 0);

        let mut m2 = ReconnectMachine::new(ReconnectPolicy::Always, 10);
        for _ in 0..8 {
            let _ = m2.on_disconnect(DisconnectKind::SessionClosed);
        }
        assert_eq!(
            m2.on_disconnect(DisconnectKind::SessionClosed),
            ReconnectDecision::RetryFullSession {
                delay: Duration::from_secs(8),
                attempt: 9
            }
        );

        let mut never = ReconnectMachine::new(ReconnectPolicy::Never, 10);
        assert_eq!(
            never.on_disconnect(DisconnectKind::ScrcpyEof),
            ReconnectDecision::GiveUp
        );
    }

    #[test]
    fn adaptive_bitrate_steps_down_and_recovers() {
        let mut ab = AdaptiveBitrate::new(StreamTier::WIRELESS_DEFAULT, true);
        assert_eq!(
            ab.observe(NetworkSample {
                fraction_lost: 0.08,
                rtt_ms: Some(350.0)
            }),
            BitrateAdjustment::Hold
        );
        let step = ab.observe(NetworkSample {
            fraction_lost: 0.09,
            rtt_ms: Some(400.0),
        });
        match step {
            BitrateAdjustment::Decrease(t) => {
                assert!(t.bitrate < 2_000_000);
                assert!(t.fps < 15);
            }
            other => panic!("expected decrease, got {other:?}"),
        }
        assert_eq!(
            ab.observe(NetworkSample {
                fraction_lost: 0.10,
                rtt_ms: Some(500.0)
            }),
            BitrateAdjustment::Hold
        );
        let mut recovered = false;
        for _ in 0..20 {
            if matches!(
                ab.observe(NetworkSample {
                    fraction_lost: 0.0,
                    rtt_ms: Some(40.0)
                }),
                BitrateAdjustment::Increase(_)
            ) {
                recovered = true;
                break;
            }
        }
        assert!(recovered);
    }
}
