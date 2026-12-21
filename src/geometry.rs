use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use arc_swap::ArcSwap;

pub const DEFAULT_MAX_LONG_EDGE: u32 = 1056;

pub fn align16(value: u32) -> u32 {
    (value & !15).max(16)
}

/// Computes a 16-pixel-aligned streaming size whose longest edge fits `max_long_edge`.
pub fn compute_stream_size(physical_w: u32, physical_h: u32, max_long_edge: u32) -> (u32, u32) {
    if physical_w == 0 || physical_h == 0 {
        return (0, 0);
    }
    let max_edge = max_long_edge.max(16);
    let long = physical_w.max(physical_h);
    let (mut w, mut h) = if long <= max_edge {
        (physical_w, physical_h)
    } else {
        let scale = max_edge as f64 / long as f64;
        (
            (physical_w as f64 * scale).round() as u32,
            (physical_h as f64 * scale).round() as u32,
        )
    };
    if w >= h {
        h = align16(h);
        w = (w + 8) & !15;
    } else {
        w = align16(w);
        h = (h + 8) & !15;
    }
    (w.max(16), h.max(16))
}

/// Immutable geometry state shared across video and input tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeometrySnapshot {
    pub wire_w: u32,
    pub wire_h: u32,
    pub video_w: u32,
    pub video_h: u32,
    pub rotation_epoch: u64,
}

impl GeometrySnapshot {
    pub fn new(wire_w: u32, wire_h: u32, video_w: u32, video_h: u32, rotation_epoch: u64) -> Self {
        Self {
            wire_w: wire_w.max(1),
            wire_h: wire_h.max(1),
            video_w: video_w.max(1),
            video_h: video_h.max(1),
            rotation_epoch,
        }
    }

    pub fn passthrough(width: u32, height: u32) -> Self {
        Self::new(width, height, width, height, 0)
    }

    /// Maps a point in model wire coordinates into clamped video-frame pixel coordinates.
    pub fn map_point(&self, mx: f64, my: f64) -> (u32, u32) {
        let max_x = (self.video_w - 1) as f64;
        let max_y = (self.video_h - 1) as f64;
        let vx = if mx.is_finite() {
            (mx * self.video_w as f64 / self.wire_w as f64).clamp(0.0, max_x)
        } else {
            0.0
        };
        let vy = if my.is_finite() {
            (my * self.video_h as f64 / self.wire_h as f64).clamp(0.0, max_y)
        } else {
            0.0
        };
        (vx.round() as u32, vy.round() as u32)
    }

    /// Maps a delta in model wire coordinates into a video-frame pixel delta.
    pub fn map_delta(&self, dx: f64, dy: f64) -> (f64, f64) {
        let sx = self.video_w as f64 / self.wire_w as f64;
        let sy = self.video_h as f64 / self.wire_h as f64;
        let dx = if dx.is_finite() { dx * sx } else { 0.0 };
        let dy = if dy.is_finite() { dy * sy } else { 0.0 };
        (dx, dy)
    }
}

#[derive(Debug)]
pub struct GeometryTracker {
    snapshot: ArcSwap<GeometrySnapshot>,
    epoch: AtomicU64,
}

impl GeometryTracker {
    pub fn new(initial: GeometrySnapshot) -> Arc<Self> {
        Arc::new(Self {
            snapshot: ArcSwap::from_pointee(initial),
            epoch: AtomicU64::new(initial.rotation_epoch),
        })
    }

    pub fn load(&self) -> GeometrySnapshot {
        **self.snapshot.load()
    }

    pub fn shared(&self) -> Arc<GeometrySnapshot> {
        self.snapshot.load_full()
    }

    pub fn update_video_size(&self, video_w: u32, video_h: u32) {
        if video_w == 0 || video_h == 0 {
            return;
        }
        let prev = **self.snapshot.load();
        if prev.rotation_epoch > 0
            && prev.video_w == video_w
            && prev.video_h == video_h
            && prev.wire_w == video_w
            && prev.wire_h == video_h
        {
            return;
        }
        let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.snapshot.store(Arc::new(GeometrySnapshot::new(
            video_w, video_h, video_w, video_h, epoch,
        )));
    }

    pub fn update(&self, next: GeometrySnapshot) {
        self.epoch.store(next.rotation_epoch, Ordering::SeqCst);
        self.snapshot.store(Arc::new(next));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: &[(u32, u32)] = &[
        (720, 1280),
        (1080, 1920),
        (1080, 2400),
        (1440, 3168),
        (1440, 3088),
        (2208, 1768),
        (2560, 1600),
    ];

    #[test]
    fn stream_size_matrix_portrait_and_landscape() {
        for &(w, h) in DEVICES {
            for (pw, ph) in [(w, h), (h, w)] {
                let (sw, sh) = compute_stream_size(pw, ph, 1056);
                assert_eq!(sw % 16, 0, "width not 16-aligned for {pw}x{ph}");
                assert_eq!(sh % 16, 0, "height not 16-aligned for {pw}x{ph}");
                assert!(
                    sw.max(sh) <= 1072,
                    "long edge too large for {pw}x{ph}: {sw}x{sh}"
                );
                assert!(
                    sw.max(sh) >= 1056,
                    "long edge too small for {pw}x{ph}: {sw}x{sh}"
                );
                let orig_aspect = pw as f64 / ph as f64;
                let stream_aspect = sw as f64 / sh as f64;
                assert!(
                    (orig_aspect - stream_aspect).abs() / orig_aspect < 0.04,
                    "aspect drift for {pw}x{ph} -> {sw}x{sh}"
                );
            }
        }
        assert_eq!(compute_stream_size(1440, 3168, 1056), (480, 1056));
        assert_eq!(compute_stream_size(3168, 1440, 1056), (1056, 480));
    }

    #[test]
    fn coordinate_mapping_matrix_passthrough_and_wire_scaling() {
        for &(w, h) in DEVICES {
            for (pw, ph) in [(w, h), (h, w)] {
                let (vw, vh) = compute_stream_size(pw, ph, 1056);
                for (ww, wh) in [(vw, vh), (vw / 2, vh / 2), (vw + 96, vh + 96)] {
                    let snap = GeometrySnapshot::new(ww, wh, vw, vh, 0);
                    assert_eq!(snap.map_point(0.0, 0.0), (0, 0));
                    let (cx, cy) = snap.map_point(ww as f64 / 2.0, wh as f64 / 2.0);
                    let expect_x = ((ww as f64 / 2.0) * vw as f64 / ww as f64).round() as u32;
                    let expect_y = ((wh as f64 / 2.0) * vh as f64 / wh as f64).round() as u32;
                    assert_eq!((cx, cy), (expect_x, expect_y));
                    assert_eq!(snap.map_point(-50.0, -10.0), (0, 0));
                    assert_eq!(
                        snap.map_point(ww as f64 + 500.0, wh as f64 + 500.0),
                        (vw - 1, vh - 1)
                    );
                    assert_eq!(snap.map_point(f64::NAN, f64::INFINITY), (0, 0));
                }
            }
        }
    }

    #[test]
    fn rotation_epoch_updates_atomically() {
        let tracker = GeometryTracker::new(GeometrySnapshot::passthrough(480, 1056));
        assert_eq!(tracker.load().rotation_epoch, 0);
        tracker.update_video_size(480, 1056);
        assert_eq!(tracker.load().rotation_epoch, 1);
        tracker.update_video_size(480, 1056);
        assert_eq!(tracker.load().rotation_epoch, 1);
        tracker.update_video_size(1056, 480);
        let snap = tracker.shared();
        assert_eq!(snap.rotation_epoch, 2);
        assert_eq!(
            (snap.wire_w, snap.wire_h, snap.video_w, snap.video_h),
            (1056, 480, 1056, 480)
        );
        assert_eq!(snap.map_point(528.0, 240.0), (528, 240));
    }
}
