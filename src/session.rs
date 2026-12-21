use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch, Mutex};

use crate::geometry::GeometryTracker;
use crate::scrcpy::control::ControlHandle;
use crate::skydive::SessionSummary;

/// Shared handle to a running per-device session (Skydive WebRTC + scrcpy).
pub struct ActiveSession {
    pub serial: String,
    pub instruction_tx: mpsc::UnboundedSender<String>,
    pub control_rx: watch::Receiver<Option<ControlHandle>>,
    pub geometry: Arc<GeometryTracker>,
    pub stop_tx: watch::Sender<bool>,
    pub summary: Arc<Mutex<SessionSummary>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatus {
    pub serial: String,
    pub running: bool,
    pub session_id: Option<String>,
    pub video_width: u32,
    pub video_height: u32,
    pub actions_executed: u64,
    pub frames_received: u64,
    pub stop_reason: String,
}

/// Concurrent registry keyed by device serial; each entry owns isolated scrcpy scid/port and WebRTC session.
#[derive(Clone, Default)]
pub struct SessionRegistry {
    sessions: Arc<Mutex<HashMap<String, Arc<ActiveSession>>>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn insert(&self, serial: &str, session: Arc<ActiveSession>) {
        self.sessions
            .lock()
            .await
            .insert(serial.to_owned(), session);
    }

    pub async fn get(&self, serial: &str) -> Option<Arc<ActiveSession>> {
        self.sessions.lock().await.get(serial).cloned()
    }

    pub async fn list(&self) -> Vec<SessionStatus> {
        let entries: Vec<Arc<ActiveSession>> =
            self.sessions.lock().await.values().cloned().collect();
        let mut out = Vec::with_capacity(entries.len());
        for s in entries {
            let sum = s.summary.lock().await.clone();
            out.push(SessionStatus {
                serial: s.serial.clone(),
                running: sum.stop_reason.is_empty(),
                session_id: sum.session_id,
                video_width: sum.video_width,
                video_height: sum.video_height,
                actions_executed: sum.actions_executed,
                frames_received: sum.frames_received,
                stop_reason: sum.stop_reason,
            });
        }
        out
    }

    pub async fn stop(&self, serial: Option<&str>) -> usize {
        let entries: Vec<Arc<ActiveSession>> = match serial {
            Some(id) => self
                .sessions
                .lock()
                .await
                .get(id)
                .cloned()
                .into_iter()
                .collect(),
            None => self.sessions.lock().await.values().cloned().collect(),
        };
        let mut count = 0;
        for s in entries {
            s.stop_tx.send_replace(true);
            count += 1;
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::GeometrySnapshot;
    use crate::scrcpy::scid_arg;
    use std::collections::HashSet;

    #[tokio::test]
    async fn multi_device_sessions_are_isolated_and_stop_independently() {
        let reg = SessionRegistry::new();
        for serial in ["usb-device-A", "192.168.1.20:5555"] {
            let (itx, _irx) = mpsc::unbounded_channel();
            let (stx, _srx) = watch::channel(false);
            let (_ctx, crx) = watch::channel(None);
            reg.insert(
                serial,
                Arc::new(ActiveSession {
                    serial: serial.to_owned(),
                    instruction_tx: itx,
                    control_rx: crx,
                    geometry: GeometryTracker::new(GeometrySnapshot::passthrough(480, 1056)),
                    stop_tx: stx,
                    summary: Arc::new(Mutex::new(SessionSummary::default())),
                }),
            )
            .await;
        }
        assert_eq!(reg.list().await.len(), 2);
        assert_eq!(reg.stop(Some("usb-device-A")).await, 1);
        assert!(*reg.get("usb-device-A").await.unwrap().stop_tx.borrow());
        assert!(!*reg.get("192.168.1.20:5555").await.unwrap().stop_tx.borrow());

        // scid socket isolation: independent 31-bit ids map to distinct localabstract sockets.
        let mut sockets = HashSet::new();
        for scid in [0x0001_0001u32, 0x7fff_ffff, 0x1234_abcd] {
            sockets.insert(crate::scrcpy::socket_name(scid));
            assert_eq!(scid_arg(scid), format!("scid={scid:08x}"));
        }
        assert_eq!(sockets.len(), 3);
    }
}
