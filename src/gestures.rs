use serde::{Deserialize, Serialize};

use crate::geometry::GeometrySnapshot;

pub const POINTER_FINGER_0: i64 = -2;
pub const POINTER_FINGER_1: i64 = -3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemGesture {
    BackLeft,
    BackRight,
    Home,
    Recents,
    Notifications,
}

impl SystemGesture {
    pub fn name(self) -> &'static str {
        match self {
            Self::BackLeft => "back_left",
            Self::BackRight => "back_right",
            Self::Home => "home",
            Self::Recents => "recents",
            Self::Notifications => "notifications",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Hold,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestureStep {
    pub pointer_id: i64,
    pub phase: TouchPhase,
    pub x: u32,
    pub y: u32,
    pub delay_after_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TimedPoint {
    x: f64,
    y: f64,
    hold_ms: u64,
}

fn clamp_xy(x: f64, y: f64, w: u32, h: u32) -> (u32, u32) {
    let max_x = w.saturating_sub(1) as f64;
    let max_y = h.saturating_sub(1) as f64;
    (
        x.clamp(0.0, max_x).round() as u32,
        y.clamp(0.0, max_y).round() as u32,
    )
}

fn expand_timed(
    points: &[TimedPoint],
    step_ms: u64,
    pointer_id: i64,
    w: u32,
    h: u32,
) -> Vec<GestureStep> {
    let mut out = Vec::new();
    if points.is_empty() {
        return out;
    }
    let (x0, y0) = clamp_xy(points[0].x, points[0].y, w, h);
    out.push(GestureStep {
        pointer_id,
        phase: TouchPhase::Down,
        x: x0,
        y: y0,
        delay_after_ms: step_ms.max(24),
    });
    for p in points.iter().skip(1) {
        let (x, y) = clamp_xy(p.x, p.y, w, h);
        out.push(GestureStep {
            pointer_id,
            phase: TouchPhase::Move,
            x,
            y,
            delay_after_ms: step_ms,
        });
    }
    let last = points.last().expect("non-empty");
    let (lx, ly) = clamp_xy(last.x, last.y, w, h);
    if last.hold_ms > 0 {
        out.push(GestureStep {
            pointer_id,
            phase: TouchPhase::Hold,
            x: lx,
            y: ly,
            delay_after_ms: last.hold_ms,
        });
    }
    out.push(GestureStep {
        pointer_id,
        phase: TouchPhase::Up,
        x: lx,
        y: ly,
        delay_after_ms: 0,
    });
    out
}

/// Generates Android gesture-navigation trajectories inside clamped video coordinates.
pub fn system_gesture(gesture: SystemGesture, snap: &GeometrySnapshot) -> Vec<GestureStep> {
    let w = snap.video_w;
    let h = snap.video_h;
    let wf = w as f64;
    let hf = h as f64;
    let inset_x = (wf * 0.015).clamp(1.0, (wf * 0.04).max(1.0));
    let edge_y = (hf * 0.012).clamp(1.0, (hf * 0.03).max(1.0));
    let mid_y = hf * 0.55;
    let steps = 14;
    let point = |t: f64, x0: f64, y0: f64, x1: f64, y1: f64| TimedPoint {
        x: x0 + (x1 - x0) * t,
        y: y0 + (y1 - y0) * t,
        hold_ms: 0,
    };
    let pts: Vec<TimedPoint> = match gesture {
        SystemGesture::BackLeft => (0..=steps)
            .map(|i| point(i as f64 / steps as f64, inset_x, mid_y, wf * 0.30, mid_y))
            .collect(),
        SystemGesture::BackRight => (0..=steps)
            .map(|i| {
                point(
                    i as f64 / steps as f64,
                    wf - 1.0 - inset_x,
                    mid_y,
                    wf * 0.70,
                    mid_y,
                )
            })
            .collect(),
        SystemGesture::Home => (0..=steps)
            .map(|i| {
                point(
                    i as f64 / steps as f64,
                    wf * 0.50,
                    hf - edge_y,
                    wf * 0.50,
                    hf * 0.50,
                )
            })
            .collect(),
        SystemGesture::Recents => {
            let mut v: Vec<TimedPoint> = (0..=steps)
                .map(|i| {
                    point(
                        i as f64 / steps as f64,
                        wf * 0.50,
                        hf - edge_y,
                        wf * 0.50,
                        hf * 0.72,
                    )
                })
                .collect();
            if let Some(last) = v.last_mut() {
                last.hold_ms = 650;
            }
            v
        }
        SystemGesture::Notifications => (0..=steps)
            .map(|i| {
                point(
                    i as f64 / steps as f64,
                    wf * 0.50,
                    edge_y,
                    wf * 0.50,
                    hf * 0.45,
                )
            })
            .collect(),
    };
    expand_timed(&pts, 18, POINTER_FINGER_0, w, h)
}

/// Cubic ease-out fling (fast initial velocity, smooth deceleration) over 120–250 ms.
pub fn fling_steps(
    start_x: f64,
    start_y: f64,
    dx: f64,
    dy: f64,
    duration_ms: u64,
    snap: &GeometrySnapshot,
) -> Vec<GestureStep> {
    let dur = duration_ms.clamp(120, 250);
    let (x0, y0) = snap.map_point(start_x, start_y);
    let (vdx, vdy) = snap.map_delta(dx, dy);
    let steps = (dur / 14).clamp(8, 18) as usize;
    let step_ms = dur / steps as u64;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let ease = 1.0 - (1.0 - t).powi(3);
        pts.push(TimedPoint {
            x: x0 as f64 + vdx * ease,
            y: y0 as f64 + vdy * ease,
            hold_ms: 0,
        });
    }
    expand_timed(&pts, step_ms, POINTER_FINGER_0, snap.video_w, snap.video_h)
}

/// Synchronized two-finger pinch using distinct scrcpy pointer IDs (-2 and -3).
pub fn pinch_steps(
    center_x: f64,
    center_y: f64,
    start_span: f64,
    end_span: f64,
    duration_ms: u64,
    snap: &GeometrySnapshot,
) -> Vec<GestureStep> {
    let dur = duration_ms.clamp(120, 600);
    let steps = (dur / 20).clamp(6, 24) as usize;
    let step_ms = dur / steps as u64;
    let (cx, cy) = snap.map_point(center_x, center_y);
    let (s0, _) = snap.map_delta(start_span, 0.0);
    let (s1, _) = snap.map_delta(end_span, 0.0);
    let half0 = (s0.abs() / 2.0).max(4.0);
    let half1 = (s1.abs() / 2.0).max(4.0);
    let wf = snap.video_w;
    let hf = snap.video_h;

    let finger_pos = |half: f64| -> ((u32, u32), (u32, u32)) {
        (
            clamp_xy(cx as f64 - half, cy as f64, wf, hf),
            clamp_xy(cx as f64 + half, cy as f64, wf, hf),
        )
    };

    let (a0, b0) = finger_pos(half0);
    let mut out = Vec::with_capacity(steps * 2 + 4);
    out.push(GestureStep {
        pointer_id: POINTER_FINGER_0,
        phase: TouchPhase::Down,
        x: a0.0,
        y: a0.1,
        delay_after_ms: 0,
    });
    out.push(GestureStep {
        pointer_id: POINTER_FINGER_1,
        phase: TouchPhase::Down,
        x: b0.0,
        y: b0.1,
        delay_after_ms: step_ms,
    });
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let ease = t * t * (3.0 - 2.0 * t);
        let half = half0 + (half1 - half0) * ease;
        let (a, b) = finger_pos(half);
        out.push(GestureStep {
            pointer_id: POINTER_FINGER_0,
            phase: TouchPhase::Move,
            x: a.0,
            y: a.1,
            delay_after_ms: 0,
        });
        out.push(GestureStep {
            pointer_id: POINTER_FINGER_1,
            phase: TouchPhase::Move,
            x: b.0,
            y: b.1,
            delay_after_ms: step_ms,
        });
    }
    let (ae, be) = finger_pos(half1);
    out.push(GestureStep {
        pointer_id: POINTER_FINGER_1,
        phase: TouchPhase::Up,
        x: be.0,
        y: be.1,
        delay_after_ms: 0,
    });
    out.push(GestureStep {
        pointer_id: POINTER_FINGER_0,
        phase: TouchPhase::Up,
        x: ae.0,
        y: ae.1,
        delay_after_ms: 0,
    });
    out
}

/// Recognizes model drags originating at screen edges as Android system navigation gestures.
pub fn detect_edge_gesture(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    snap: &GeometrySnapshot,
) -> Option<SystemGesture> {
    let ww = snap.wire_w as f64;
    let wh = snap.wire_h as f64;
    let dx = x1 - x0;
    let dy = y1 - y0;
    if x0 <= ww * 0.04
        && dx >= ww * 0.10
        && dy.abs() < wh * 0.15
        && y0 > wh * 0.12
        && y0 < wh * 0.88
    {
        return Some(SystemGesture::BackLeft);
    }
    if x0 >= ww * 0.96
        && dx <= -(ww * 0.10)
        && dy.abs() < wh * 0.15
        && y0 > wh * 0.12
        && y0 < wh * 0.88
    {
        return Some(SystemGesture::BackRight);
    }
    if y0 >= wh * 0.94 && dy <= -(wh * 0.10) && dx.abs() < ww * 0.15 {
        return Some(SystemGesture::Home);
    }
    if y0 <= wh * 0.05 && dy >= wh * 0.10 && dx.abs() < ww * 0.15 {
        return Some(SystemGesture::Notifications);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_gestures_start_at_edges_and_stay_in_bounds() {
        let snap = GeometrySnapshot::passthrough(480, 1056);
        let back = system_gesture(SystemGesture::BackLeft, &snap);
        assert_eq!(back.first().unwrap().phase, TouchPhase::Down);
        assert!(back.first().unwrap().x <= 20);
        assert!(back.last().unwrap().x >= 100);
        assert_eq!(back.last().unwrap().phase, TouchPhase::Up);

        let back_r = system_gesture(SystemGesture::BackRight, &snap);
        assert!(back_r.first().unwrap().x >= 450);
        assert!(back_r.last().unwrap().x <= 360);

        let home = system_gesture(SystemGesture::Home, &snap);
        assert!(home.first().unwrap().y >= 1020);
        assert!(home.last().unwrap().y <= 600);

        let recents = system_gesture(SystemGesture::Recents, &snap);
        let hold = recents
            .iter()
            .find(|s| s.phase == TouchPhase::Hold)
            .unwrap();
        assert!(hold.delay_after_ms >= 350);

        let notif = system_gesture(SystemGesture::Notifications, &snap);
        assert!(notif.first().unwrap().y <= 32);
        assert!(notif.last().unwrap().y >= 400);

        for g in [
            SystemGesture::BackLeft,
            SystemGesture::BackRight,
            SystemGesture::Home,
            SystemGesture::Recents,
            SystemGesture::Notifications,
        ] {
            for s in system_gesture(g, &snap) {
                assert!(s.x < 480 && s.y < 1056);
            }
        }
    }

    #[test]
    fn fling_uses_ease_out_timing_and_clamps() {
        let snap = GeometrySnapshot::passthrough(480, 1056);
        let steps = fling_steps(240.0, 800.0, 300.0, -1500.0, 180, &snap);
        let total_ms: u64 = steps.iter().map(|s| s.delay_after_ms).sum();
        assert!((120..=250).contains(&total_ms));
        let moves: Vec<_> = steps
            .iter()
            .filter(|s| s.phase == TouchPhase::Move)
            .collect();
        let first_jump = moves[0].y.abs_diff(steps[0].y);
        let last_jump = moves.last().unwrap().y.abs_diff(moves[moves.len() - 2].y);
        assert!(
            first_jump > last_jump * 3,
            "ease-out should decelerate: {first_jump} vs {last_jump}"
        );
        assert!(steps.iter().all(|s| s.x < 480 && s.y < 1056));
    }

    #[test]
    fn pinch_uses_two_distinct_pointers_in_sync() {
        let snap = GeometrySnapshot::passthrough(480, 1056);
        let steps = pinch_steps(240.0, 500.0, 80.0, 360.0, 240, &snap);
        assert_eq!(steps[0].pointer_id, POINTER_FINGER_0);
        assert_eq!(steps[0].phase, TouchPhase::Down);
        assert_eq!(steps[1].pointer_id, POINTER_FINGER_1);
        assert_eq!(steps[1].phase, TouchPhase::Down);
        assert_eq!(steps[steps.len() - 2].phase, TouchPhase::Up);
        assert_eq!(steps[steps.len() - 1].phase, TouchPhase::Up);
        let first_span = steps[1].x.abs_diff(steps[0].x);
        let last_span = steps[steps.len() - 2].x.abs_diff(steps[steps.len() - 1].x);
        assert!(last_span > first_span * 2);
    }

    #[test]
    fn recognizes_model_edge_drags() {
        let snap = GeometrySnapshot::passthrough(480, 1056);
        assert_eq!(
            detect_edge_gesture(4.0, 500.0, 160.0, 510.0, &snap),
            Some(SystemGesture::BackLeft)
        );
        assert_eq!(
            detect_edge_gesture(476.0, 500.0, 320.0, 500.0, &snap),
            Some(SystemGesture::BackRight)
        );
        assert_eq!(
            detect_edge_gesture(240.0, 1045.0, 240.0, 600.0, &snap),
            Some(SystemGesture::Home)
        );
        assert_eq!(
            detect_edge_gesture(240.0, 10.0, 240.0, 400.0, &snap),
            Some(SystemGesture::Notifications)
        );
        assert_eq!(detect_edge_gesture(240.0, 500.0, 240.0, 300.0, &snap), None);
    }
}
