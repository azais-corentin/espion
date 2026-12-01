//! The 3D view's camera: an orbit around a target point (world z up), projected onto the
//! screen with a pinhole on the CPU, so the view is drawn with egui's painter alone.

use eframe::egui::{Pos2, Rect, Vec2, pos2};
use nalgebra::{Point3, Vector3};

/// Vertical field of view, radians.
const FOV_Y: f64 = 40.0 * std::f64::consts::PI / 180.0;
/// Points closer to the eye than this along the view axis are not drawn, m.
const NEAR: f64 = 0.05;
/// Highest elevation, radians (short of the pole, where "up" turns over).
const PITCH_MAX: f64 = 1.45;
/// Lowest elevation, radians: a little under the floor, never from below it.
const PITCH_MIN: f64 = -0.15;
/// Nearest and farthest distance from the target, m.
const DISTANCE: (f64, f64) = (0.3, 60.0);
/// Radians of turn per point of drag.
const TURN_PER_POINT: f64 = 0.008;
/// Zoom factor per point of scroll (e to the power of it).
const ZOOM_PER_POINT: f64 = 0.002;

/// An orbit camera: `distance` from `target`, at azimuth `yaw` (from +x towards +y) and
/// elevation `pitch` (up from the floor).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Orbit {
    pub target: Point3<f64>,
    pub yaw: f64,
    pub pitch: f64,
    pub distance: f64,
}

/// The view's axes and the screen it projects onto, for one frame.
#[derive(Debug, Clone, Copy)]
pub struct Projector {
    eye: Point3<f64>,
    right: Vector3<f64>,
    up: Vector3<f64>,
    forward: Vector3<f64>,
    centre: Pos2,
    /// Focal length, points.
    focal: f64,
}

impl Orbit {
    /// Looking at the middle of a room from `[min, max]` (world, m), from a corner above it
    /// and far enough to see all of it.
    pub fn looking_at(min: Point3<f64>, max: Point3<f64>) -> Self {
        // The room's bounding sphere just fits the view's height.
        let radius = (max - min).norm().max(1.0) / 2.0;
        Self {
            target: nalgebra::center(&min, &max),
            yaw: -2.2,
            pitch: 0.6,
            distance: (radius / (FOV_Y / 2.0).sin()).clamp(DISTANCE.0, DISTANCE.1),
        }
    }

    pub fn eye(&self) -> Point3<f64> {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        self.target + self.distance * Vector3::new(cp * cy, cp * sy, sp)
    }

    /// Turns the view by a drag of `delta` points: right turns the scene with the pointer,
    /// down raises the eye.
    pub fn rotate(&mut self, delta: Vec2) {
        self.yaw -= f64::from(delta.x) * TURN_PER_POINT;
        self.pitch = (self.pitch + f64::from(delta.y) * TURN_PER_POINT).clamp(PITCH_MIN, PITCH_MAX);
    }

    /// Moves the eye towards the target for a scroll of `points` up (away for down).
    pub fn zoom(&mut self, points: f32) {
        self.distance = (self.distance * (-f64::from(points) * ZOOM_PER_POINT).exp())
            .clamp(DISTANCE.0, DISTANCE.1);
    }

    /// Slides the view by a drag of `delta` points on a screen `height` points high: the
    /// target's point on the screen follows the pointer.
    pub fn pan(&mut self, delta: Vec2, height: f32) {
        let p = self.projector(Rect::from_min_size(Pos2::ZERO, Vec2::new(1.0, height)));
        let per_point = self.distance / p.focal;
        self.target += (-f64::from(delta.x) * p.right + f64::from(delta.y) * p.up) * per_point;
    }

    /// The projection onto `rect` for the current view.
    pub fn projector(&self, rect: Rect) -> Projector {
        let eye = self.eye();
        let forward = (self.target - eye).normalize();
        let right = forward.cross(&Vector3::z()).normalize();
        let up = right.cross(&forward);
        Projector {
            eye,
            right,
            up,
            forward,
            centre: rect.center(),
            focal: f64::from(rect.height()) / 2.0 / (FOV_Y / 2.0).tan(),
        }
    }
}

impl Projector {
    /// `p` in view coordinates: right, up, depth along the view axis (m).
    fn view(&self, p: &Point3<f64>) -> Vector3<f64> {
        let d = p - self.eye;
        Vector3::new(d.dot(&self.right), d.dot(&self.up), d.dot(&self.forward))
    }

    fn screen(&self, v: &Vector3<f64>) -> Pos2 {
        pos2(
            self.centre.x + (self.focal * v.x / v.z) as f32,
            self.centre.y - (self.focal * v.y / v.z) as f32,
        )
    }

    /// Where `p` shows on the screen; `None` behind the eye (or too close to it).
    pub fn project(&self, p: &Point3<f64>) -> Option<Pos2> {
        let v = self.view(p);
        (v.z >= NEAR).then(|| self.screen(&v))
    }

    /// The part of the segment `a`-`b` in front of the eye, on the screen.
    pub fn segment(&self, a: &Point3<f64>, b: &Point3<f64>) -> Option<[Pos2; 2]> {
        let (mut va, mut vb) = (self.view(a), self.view(b));
        if va.z < NEAR && vb.z < NEAR {
            return None;
        }
        // Cut the end behind the near plane at the plane.
        let cut = |behind: &Vector3<f64>, front: &Vector3<f64>| {
            let t = (NEAR - behind.z) / (front.z - behind.z);
            behind + (front - behind) * t
        };
        if va.z < NEAR {
            va = cut(&va, &vb);
        } else if vb.z < NEAR {
            vb = cut(&vb, &va);
        }
        Some([self.screen(&va), self.screen(&vb)])
    }

    /// Points per metre at the depth of `p` (for sizes that shrink with distance).
    pub fn scale_at(&self, p: &Point3<f64>) -> f64 {
        self.focal / self.view(p).z.max(NEAR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect::from_min_size(pos2(10.0, 20.0), Vec2::new(800.0, 600.0))
    }

    fn orbit() -> Orbit {
        Orbit {
            target: Point3::new(0.5, -0.25, 1.0),
            yaw: 0.7,
            pitch: 0.4,
            distance: 6.0,
        }
    }

    fn close(a: Pos2, b: Pos2) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn the_target_is_in_the_middle_and_the_axes_go_their_way() {
        let o = orbit();
        let p = o.projector(rect());
        let t = p.project(&o.target).unwrap();
        assert!(close(t, rect().center()), "{t:?}");
        // Up in the world is up on the screen; the eye's right is right.
        let above = p.project(&(o.target + Vector3::z() * 0.5)).unwrap();
        assert!(above.y < t.y && (above.x - t.x).abs() < 1e-3);
        let right = p.project(&(o.target + p.right * 0.5)).unwrap();
        assert!(right.x > t.x && (right.y - t.y).abs() < 1e-3);
        // 1 m across at the target's depth is focal / distance points.
        let want = 300.0 / (FOV_Y / 2.0).tan() / 6.0;
        assert!(((right.x - t.x) as f64 - 0.5 * want).abs() < 1e-3);
        assert!((p.scale_at(&o.target) - want).abs() < 1e-9);
    }

    #[test]
    fn nothing_behind_the_eye_is_projected_and_segments_are_cut_at_the_near_plane() {
        let o = orbit();
        let p = o.projector(rect());
        let behind = o.eye() + (o.eye() - o.target);
        assert_eq!(p.project(&behind), None);
        assert_eq!(p.segment(&behind, &(behind + Vector3::x())), None);
        let [a, b] = p.segment(&behind, &o.target).unwrap();
        assert!(close(b, rect().center()));
        assert!(a.x.is_finite() && a.y.is_finite());
        // A segment through the eye's axis: the cut end stays on the axis.
        assert!(close(a, rect().center()), "{a:?}");
    }

    #[test]
    fn panning_moves_the_scene_with_the_pointer() {
        let mut o = orbit();
        let before = o.projector(rect()).project(&o.target).unwrap();
        let old = o.target;
        o.pan(Vec2::new(40.0, -25.0), rect().height());
        let after = o.projector(rect()).project(&old).unwrap();
        assert!(
            close(Pos2::ZERO + (after - before), pos2(40.0, -25.0)),
            "{:?}",
            after - before
        );
    }

    #[test]
    fn rotating_keeps_the_target_and_clamps_the_elevation() {
        let mut o = orbit();
        let d = (o.eye() - o.target).norm();
        o.rotate(Vec2::new(120.0, 0.0));
        assert!(((o.eye() - o.target).norm() - d).abs() < 1e-9);
        assert!((o.yaw - (0.7 - 120.0 * TURN_PER_POINT)).abs() < 1e-12);
        o.rotate(Vec2::new(0.0, 10_000.0));
        assert_eq!(o.pitch, PITCH_MAX);
        o.rotate(Vec2::new(0.0, -20_000.0));
        assert_eq!(o.pitch, PITCH_MIN);
        // Still a proper view straight from above or below.
        let p = o.projector(rect());
        assert!(close(p.project(&o.target).unwrap(), rect().center()));
    }

    #[test]
    fn zooming_in_brings_the_eye_closer_and_things_grow() {
        let mut o = orbit();
        let size = |o: &Orbit| {
            let p = o.projector(rect());
            (p.project(&(o.target + Vector3::z())).unwrap() - p.project(&o.target).unwrap())
                .length()
        };
        let before = size(&o);
        o.zoom(200.0);
        assert!(o.distance < 6.0);
        assert!(size(&o) > before);
        o.zoom(1e6);
        assert_eq!(o.distance, DISTANCE.0);
        o.zoom(-1e6);
        assert_eq!(o.distance, DISTANCE.1);
    }

    #[test]
    fn the_default_view_sees_the_whole_room() {
        let (min, max) = (Point3::new(-2.0, -2.0, 0.0), Point3::new(2.0, 2.0, 2.5));
        let o = Orbit::looking_at(min, max);
        let p = o.projector(rect());
        for x in [min.x, max.x] {
            for y in [min.y, max.y] {
                for z in [min.z, max.z] {
                    let s = p.project(&Point3::new(x, y, z)).unwrap();
                    assert!(rect().contains(s), "corner ({x}, {y}, {z}) at {s:?}");
                }
            }
        }
    }
}
