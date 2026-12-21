use serde::{Deserialize, Serialize};

use crate::geometry::{compute_stream_size, GeometrySnapshot, DEFAULT_MAX_LONG_EDGE};

/// Interface orientation reported by WebDriverAgent (`/session/:id/orientation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IosOrientation {
    Portrait,
    PortraitUpsideDown,
    LandscapeLeft,
    LandscapeRight,
}

impl IosOrientation {
    pub fn from_wda(value: &str) -> Self {
        match value.trim().to_ascii_uppercase().as_str() {
            "PORTRAIT_UPSIDE_DOWN"
            | "PORTRAITUPSIDEDOWN"
            | "UIA_DEVICE_ORIENTATION_PORTRAIT_UPSIDEDOWN" => Self::PortraitUpsideDown,
            "LANDSCAPE_LEFT" | "LANDSCAPELEFT" | "UIA_DEVICE_ORIENTATION_LANDSCAPELEFT" => {
                Self::LandscapeLeft
            }
            "LANDSCAPE_RIGHT" | "LANDSCAPERIGHT" | "UIA_DEVICE_ORIENTATION_LANDSCAPERIGHT" => {
                Self::LandscapeRight
            }
            _ => Self::Portrait,
        }
    }

    pub fn as_wda_str(self) -> &'static str {
        match self {
            Self::Portrait => "PORTRAIT",
            Self::PortraitUpsideDown => "PORTRAIT_UPSIDE_DOWN",
            Self::LandscapeLeft => "LANDSCAPE_LEFT",
            Self::LandscapeRight => "LANDSCAPE_RIGHT",
        }
    }

    pub fn is_landscape(self) -> bool {
        matches!(self, Self::LandscapeLeft | Self::LandscapeRight)
    }
}

/// Physical portrait resolution, UIKit scale factor (@2x/@3x), and current orientation.
///
/// Captured video frames (from `simctl io screenshot`, WDA `/screenshot`, or WDA MJPEG)
/// are already oriented upright, so landscape swaps the active width/height axes in both
/// the encoded frame and UIKit point space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IosScreenGeometry {
    pub physical_w: u32,
    pub physical_h: u32,
    pub scale: f64,
    pub orientation: IosOrientation,
}

impl IosScreenGeometry {
    pub fn new(physical_w: u32, physical_h: u32, scale: f64, orientation: IosOrientation) -> Self {
        Self {
            physical_w: physical_w.max(1),
            physical_h: physical_h.max(1),
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                2.0
            },
            orientation,
        }
    }

    pub fn portrait(physical_w: u32, physical_h: u32, scale: f64) -> Self {
        Self::new(physical_w, physical_h, scale, IosOrientation::Portrait)
    }

    pub fn with_orientation(self, orientation: IosOrientation) -> Self {
        Self {
            orientation,
            ..self
        }
    }

    pub fn oriented_physical(self) -> (u32, u32) {
        if self.orientation.is_landscape() {
            (self.physical_h, self.physical_w)
        } else {
            (self.physical_w, self.physical_h)
        }
    }

    pub fn oriented_points(self) -> (f64, f64) {
        let (w, h) = self.oriented_physical();
        (w as f64 / self.scale, h as f64 / self.scale)
    }

    pub fn stream_size(self, max_long_edge: u32) -> (u32, u32) {
        let (w, h) = self.oriented_physical();
        compute_stream_size(w, h, max_long_edge.max(DEFAULT_MAX_LONG_EDGE.min(16)))
    }
}

/// Three-layer coordinate mapper: model wire coordinates -> WebRTC encoded video pixels -> UIKit points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosCoordMapper {
    pub screen: IosScreenGeometry,
    pub wire_w: u32,
    pub wire_h: u32,
    pub video_w: u32,
    pub video_h: u32,
}

impl IosCoordMapper {
    pub fn new(
        screen: IosScreenGeometry,
        wire_w: u32,
        wire_h: u32,
        video_w: u32,
        video_h: u32,
    ) -> Self {
        Self {
            screen,
            wire_w: wire_w.max(1),
            wire_h: wire_h.max(1),
            video_w: video_w.max(1),
            video_h: video_h.max(1),
        }
    }

    pub fn from_snapshot(screen: IosScreenGeometry, snap: &GeometrySnapshot) -> Self {
        Self::new(screen, snap.wire_w, snap.wire_h, snap.video_w, snap.video_h)
    }

    pub fn for_stream(screen: IosScreenGeometry, max_long_edge: u32) -> Self {
        let (vw, vh) = screen.stream_size(max_long_edge);
        Self::new(screen, vw, vh, vw, vh)
    }

    /// Layer 1 -> Layer 2: model wire point to clamped encoded video pixel.
    pub fn model_to_video(self, mx: f64, my: f64) -> (u32, u32) {
        GeometrySnapshot::new(self.wire_w, self.wire_h, self.video_w, self.video_h, 0)
            .map_point(mx, my)
    }

    /// Layer 2 -> Layer 3: encoded video pixel to clamped UIKit point (floating point).
    ///
    /// Endpoint-preserving linear mapping sends `(0, 0)` to `(0, 0)` and `(video - 1)` to
    /// `(points - 1)`, keeping origin, center, and edges symmetric across @2x/@3x and rotations.
    pub fn video_to_points_f64(self, vx: f64, vy: f64) -> (f64, f64) {
        let (pw, ph) = self.screen.oriented_points();
        let max_px = (pw - 1.0).max(0.0);
        let max_py = (ph - 1.0).max(0.0);
        let span_vx = self.video_w.saturating_sub(1).max(1) as f64;
        let span_vy = self.video_h.saturating_sub(1).max(1) as f64;
        let px = if vx.is_finite() {
            (vx * max_px / span_vx).clamp(0.0, max_px)
        } else {
            0.0
        };
        let py = if vy.is_finite() {
            (vy * max_py / span_vy).clamp(0.0, max_py)
        } else {
            0.0
        };
        (px, py)
    }

    pub fn video_to_points(self, vx: f64, vy: f64) -> (u32, u32) {
        let (px, py) = self.video_to_points_f64(vx, vy);
        (px.round() as u32, py.round() as u32)
    }

    /// Layer 1 -> Layer 3: model wire point directly to UIKit integer points for WDA W3C Actions.
    pub fn model_to_points(self, mx: f64, my: f64) -> (u32, u32) {
        let (vx, vy) = self.model_to_video(mx, my);
        self.video_to_points(vx as f64, vy as f64)
    }

    /// Maps a model wire delta to UIKit points (used for scroll/fling distances).
    pub fn model_delta_to_points(self, dx: f64, dy: f64) -> (f64, f64) {
        let (pw, ph) = self.screen.oriented_points();
        let sx = pw / self.wire_w as f64;
        let sy = ph / self.wire_h as f64;
        let dx = if dx.is_finite() { dx * sx } else { 0.0 };
        let dy = if dy.is_finite() { dy * sy } else { 0.0 };
        (dx, dy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IPHONES: &[(u32, u32, f64)] = &[
        (750, 1334, 2.0),  // iPhone SE / 8 (@2x -> 375x667 pt)
        (1242, 2208, 3.0), // iPhone 8 Plus (@3x -> 414x736 pt)
        (1179, 2556, 3.0), // iPhone 14 Pro / 15 Pro (@3x -> 393x852 pt)
        (1206, 2622, 3.0), // iPhone 17 / 17 Pro (@3x -> 402x874 pt)
        (1320, 2868, 3.0), // iPhone 17 Pro Max (@3x -> 440x956 pt)
        (2048, 2732, 2.0), // iPad Pro 12.9 (@2x -> 1024x1366 pt)
    ];

    #[test]
    fn ios_three_layer_mapping_covers_2x_3x_and_all_orientations() {
        for &(pw, ph, scale) in IPHONES {
            for orientation in [
                IosOrientation::Portrait,
                IosOrientation::PortraitUpsideDown,
                IosOrientation::LandscapeLeft,
                IosOrientation::LandscapeRight,
            ] {
                let screen = IosScreenGeometry::new(pw, ph, scale, orientation);
                let (ow, oh) = screen.oriented_physical();
                let (vw, vh) = screen.stream_size(1056);
                assert_eq!(vw % 16, 0);
                assert_eq!(vh % 16, 0);
                assert_eq!(vw >= vh, ow >= oh);

                let (pt_w, pt_h) = screen.oriented_points();
                let mapper = IosCoordMapper::new(screen, vw, vh, vw, vh);

                // Top-left stays at origin; bottom-right clamps inside valid UIKit bounds.
                assert_eq!(mapper.model_to_points(0.0, 0.0), (0, 0));
                assert_eq!(
                    mapper.model_to_points(-10.0, f64::NAN),
                    (0, 0),
                    "non-finite/negative coordinates must clamp to origin"
                );
                let (brx, bry) = mapper.model_to_points(vw as f64 + 500.0, vh as f64 + 500.0);
                assert!((brx as f64) < pt_w && (bry as f64) < pt_h);
                assert!(brx as f64 >= pt_w - 2.0 && bry as f64 >= pt_h - 2.0);

                // Screen center maps within <= 1 UIKit point of exact point-space center.
                let (cx, cy) = mapper.model_to_points(vw as f64 / 2.0, vh as f64 / 2.0);
                assert!(
                    ((cx as f64) - pt_w / 2.0).abs() <= 1.0,
                    "center x drift for {pw}x{ph}@{scale} {orientation:?}: {cx} vs {}",
                    pt_w / 2.0
                );
                assert!(
                    ((cy as f64) - pt_h / 2.0).abs() <= 1.0,
                    "center y drift for {pw}x{ph}@{scale} {orientation:?}: {cy} vs {}",
                    pt_h / 2.0
                );

                // Even when the model sees a different wire resolution (e.g. 1000x1000 desktop viewport),
                // fractional positions still land on the same UIKit point within 1pt.
                let alt = IosCoordMapper::new(screen, 1000, 1000, vw, vh);
                let (ax, ay) = alt.model_to_points(846.0, 480.0);
                assert!((ax as f64 - pt_w * 0.846).abs() <= 1.0);
                assert!((ay as f64 - pt_h * 0.480).abs() <= 1.0);
            }
        }
    }

    #[test]
    fn iphone_17_settings_icon_maps_from_encoded_frame_to_wda_points() {
        // iPhone 17: 1206x2622 @3x -> 480x1056 H.264 stream -> 402x874 UIKit points.
        let screen = IosScreenGeometry::portrait(1206, 2622, 3.0);
        let mapper = IosCoordMapper::for_stream(screen, 1056);
        assert_eq!((mapper.video_w, mapper.video_h), (480, 1056));
        assert_eq!(screen.oriented_points(), (402.0, 874.0));

        // Settings icon center on the 480x1056 encoded frame is (406, 507) -> WDA (340, 420).
        assert_eq!(mapper.model_to_points(406.0, 507.0), (340, 420));
    }

    #[test]
    fn scroll_deltas_respect_scale_and_landscape_axes() {
        let portrait =
            IosCoordMapper::for_stream(IosScreenGeometry::portrait(750, 1334, 2.0), 1056);
        let (dx, dy) = portrait.model_delta_to_points(0.0, 264.0);
        assert_eq!(dx, 0.0);
        assert!(dy > 160.0 && dy < 170.0, "dy={dy}");

        let landscape = IosCoordMapper::for_stream(
            IosScreenGeometry::new(1206, 2622, 3.0, IosOrientation::LandscapeRight),
            1056,
        );
        let (ldx, ldy) = landscape.model_delta_to_points(264.0, 0.0);
        assert!(ldx > 215.0 && ldx < 222.0, "ldx={ldx}");
        assert_eq!(ldy, 0.0);
    }
}
