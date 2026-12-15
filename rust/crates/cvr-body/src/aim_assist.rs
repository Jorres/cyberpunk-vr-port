//! Aim assist for the VR guns (bullet magnetism): a shot that would pass close to an enemy is turned part of the way
//! onto it. A gun held up in the air by tracked controllers -- one of them for a pistol -- is much less steady than a
//! mouse or a stick, and the game's own aim assist turns the camera, which in VR is the head, so it cannot help. This
//! is the arithmetic alone: cvr-rig's vrik::aim_assist applies it to the shot (weapon_aim.rs, the PhysicalRay origin
//! callsite), cvr-ffi's mechanics::aim_assist finds the targets on the game thread.
//!
//! The rule, for a barrel `d` from the shot's origin and a target point `off` degrees from it:
//!   - only points within `cone` degrees of the barrel, in front of it and between `min_m` and `range_m` count; the
//!     nearest in ANGLE wins (a head next to the barrel beats a chest further off it, and the other way round);
//!   - the shot turns toward that point by `weight * off`, weight = strength * fade * (1 - off / cone), where `fade`
//!     goes from 1 at `fade_from_m` down to 0 at `range_m`.
//!
//! The error that remains, off * (1 - weight), then grows steadily with `off` (its derivative is 1 - s + 2s*off/cone,
//! never negative for s = strength * fade <= 1) and meets the unassisted error at the cone's edge: no step where the
//! help starts, no point where aiming better lands worse, and nothing pulls a shot that was not already near.
use crate::cmath::{atan2, cos, sin, sqrt};

pub type V3 = [f32; 3];

const DEG: f32 = 180.0 / core::f32::consts::PI;

/// One point a shot may be helped onto: a targeting part (head, chest, ...) of an enemy, in world metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub point: V3,
    /// The enemy's entity hash (several parts share it).
    pub entity: u64,
    /// The publisher's own index of the part, for its log (which name it was).
    pub part: u16,
}

/// How strong the help is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// The cone around the barrel, degrees.
    pub cone_deg: f32,
    /// 0..1: the share of the angle taken away at the cone's centre.
    pub strength: f32,
    /// Closer than this the shot is left alone (the muzzle against a body: its angles mean nothing).
    pub min_m: f32,
    /// Full help up to here...
    pub fade_from_m: f32,
    /// ...none beyond here.
    pub range_m: f32,
}
impl Default for Tuning {
    fn default() -> Self {
        Tuning { cone_deg: 3.0, strength: 0.6, min_m: 0.5, fade_from_m: 40.0, range_m: 60.0 }
    }
}

/// What the assist did with a shot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decision {
    /// The shot's new direction (unit).
    pub forward: V3,
    /// Index into the targets given.
    pub target: usize,
    /// The target's angle off the barrel, the angle the shot was turned by and the cone it was judged in, degrees.
    pub off_deg: f32,
    pub turn_deg: f32,
    pub cone_deg: f32,
    pub weight: f32,
    pub distance_m: f32,
    /// How far from the target point the shot's line passes, before and after (metres): the tuning's yardstick.
    pub miss_before_m: f32,
    pub miss_after_m: f32,
}

/// Why a shot was left alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Skip {
    /// Nothing in front of the barrel within the distances.
    NoTargets,
    /// The nearest point in angle was outside the cone (that angle and its distance, for the log).
    OutsideCone { nearest_deg: f32, distance_m: f32 },
    /// The tuning switches it off (no cone, no strength, no range).
    Off,
}

pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
pub fn length(a: V3) -> f32 {
    sqrt(dot(a, a))
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}
/// The unit vector along `a`; None for a zero or non-finite one.
pub fn unit(a: V3) -> Option<V3> {
    let l = length(a);
    (l.is_finite() && l > 1e-6).then(|| scale(a, 1.0 / l))
}

/// The angle between two unit vectors, radians. atan2 of the cross and dot products: exact near 0, where acos of
/// the dot product loses most of its digits -- and the cone is a few degrees wide.
pub fn angle(a: V3, b: V3) -> f32 {
    atan2(length(cross(a, b)), dot(a, b))
}

/// `from` turned toward `to` by `fraction` of the angle between them, in their common plane (both unit; the result is
/// unit). Rodrigues' rotation about from x to.
pub fn turn_toward(from: V3, to: V3, fraction: f32) -> V3 {
    let Some(axis) = unit(cross(from, to)) else { return from };
    let a = angle(from, to) * fraction;
    let (s, c) = (sin(a), cos(a));
    // v cos a + (k x v) sin a + k (k.v)(1 - cos a); k.v = 0 since the axis is perpendicular to `from`
    let kv = cross(axis, from);
    let r = [from[0] * c + kv[0] * s, from[1] * c + kv[1] * s, from[2] * c + kv[2] * s];
    unit(r).unwrap_or(from)
}

/// How far from `point` the line from `origin` along unit `dir` passes (to the origin itself when the point is behind).
pub fn miss_distance(origin: V3, dir: V3, point: V3) -> f32 {
    let v = sub(point, origin);
    let along = dot(v, dir);
    if along <= 0.0 {
        return length(v);
    }
    length(sub(v, scale(dir, along)))
}

/// The help at `distance_m`: 1 up to fade_from_m, falling straight to 0 at range_m.
pub fn range_fade(t: &Tuning, distance_m: f32) -> f32 {
    if distance_m < t.min_m || distance_m > t.range_m {
        return 0.0;
    }
    if distance_m <= t.fade_from_m || t.range_m <= t.fade_from_m {
        return 1.0;
    }
    1.0 - (distance_m - t.fade_from_m) / (t.range_m - t.fade_from_m)
}

/// The assisted direction for a shot from `origin` along unit `barrel`, or why there is none.
pub fn assist(origin: V3, barrel: V3, targets: &[Target], t: &Tuning) -> Result<Decision, Skip> {
    if !(t.cone_deg > 0.0 && t.strength > 0.0 && t.range_m > 0.0) {
        return Err(Skip::Off);
    }
    let Some(barrel) = unit(barrel) else { return Err(Skip::NoTargets) };
    let strength = t.strength.min(1.0);
    // the nearest point in angle, in front and within the distances
    let mut best: Option<(usize, f32, f32, V3)> = None;
    for (i, target) in targets.iter().enumerate() {
        let v = sub(target.point, origin);
        let distance = length(v);
        if !distance.is_finite() || distance < t.min_m || distance > t.range_m || dot(v, barrel) <= 0.0 {
            continue;
        }
        let dir = scale(v, 1.0 / distance);
        let off = angle(barrel, dir) * DEG;
        if best.is_none_or(|b| off < b.1) {
            best = Some((i, off, distance, dir));
        }
    }
    let Some((index, off_deg, distance_m, dir)) = best else { return Err(Skip::NoTargets) };
    if off_deg >= t.cone_deg {
        return Err(Skip::OutsideCone { nearest_deg: off_deg, distance_m });
    }
    let weight = strength * range_fade(t, distance_m) * (1.0 - off_deg / t.cone_deg);
    let forward = turn_toward(barrel, dir, weight);
    let point = targets[index].point;
    Ok(Decision {
        forward,
        target: index,
        off_deg,
        turn_deg: off_deg * weight,
        cone_deg: t.cone_deg,
        weight,
        distance_m,
        miss_before_m: miss_distance(origin, barrel, point),
        miss_after_m: miss_distance(origin, forward, point),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: V3 = [0.0, 0.0, 1.5];
    /// A target `deg` degrees to the right of a +Y barrel, `d` metres out.
    fn at(deg: f32, d: f32) -> Target {
        let r = deg / DEG;
        Target { point: [ORIGIN[0] + d * sin(r), ORIGIN[1] + d * cos(r), ORIGIN[2]], entity: 1, part: 0 }
    }
    fn tuning(strength: f32) -> Tuning {
        Tuning { cone_deg: 4.0, strength, min_m: 0.5, fade_from_m: 40.0, range_m: 60.0 }
    }
    const BARREL: V3 = [0.0, 1.0, 0.0];

    #[test]
    fn full_strength_on_a_near_miss_lands_almost_on_the_point() {
        let d = assist(ORIGIN, BARREL, &[at(0.4, 10.0)], &tuning(1.0)).unwrap();
        // weight 1 - 0.4/4 = 0.9: 0.04 degrees left of 0.4
        assert!((d.weight - 0.9).abs() < 1e-4, "{d:?}");
        assert!((d.turn_deg - 0.36).abs() < 1e-3, "{d:?}");
        assert!(d.miss_after_m < d.miss_before_m * 0.11, "{d:?}");
    }
    #[test]
    fn the_cone_edge_gets_no_help_and_outside_none_at_all() {
        let d = assist(ORIGIN, BARREL, &[at(3.999, 10.0)], &tuning(1.0)).unwrap();
        assert!(d.turn_deg < 0.01, "{d:?}");
        match assist(ORIGIN, BARREL, &[at(5.0, 10.0)], &tuning(1.0)) {
            Err(Skip::OutsideCone { nearest_deg, .. }) => assert!((nearest_deg - 5.0).abs() < 1e-3),
            other => panic!("{other:?}"),
        }
    }
    #[test]
    fn a_better_aim_never_lands_worse() {
        for s in [0.3f32, 0.6, 1.0] {
            let mut last = 0.0f32;
            for i in 1..400 {
                let off = i as f32 * 0.01;
                let d = assist(ORIGIN, BARREL, &[at(off, 20.0)], &tuning(s)).unwrap();
                let left = d.off_deg - d.turn_deg;
                assert!(left >= last - 1e-4, "strength {s}: {off} deg leaves {left}, less than {last}");
                last = left;
            }
        }
    }
    #[test]
    fn nearest_in_angle_wins_and_behind_does_not_count() {
        let behind = Target { point: [0.0, -10.0, 1.5], entity: 9, part: 0 };
        let targets = [at(2.0, 8.0), behind, at(-1.0, 30.0), at(3.0, 5.0)];
        let d = assist(ORIGIN, BARREL, &targets, &tuning(0.5)).unwrap();
        assert_eq!(d.target, 2);
        assert!(d.forward[0] < 0.0, "turned to the left one: {d:?}");
    }
    #[test]
    fn range_fades_the_help_and_ends_it() {
        let t = tuning(1.0);
        assert_eq!(range_fade(&t, 0.3), 0.0);
        assert_eq!(range_fade(&t, 20.0), 1.0);
        assert!((range_fade(&t, 50.0) - 0.5).abs() < 1e-5);
        assert_eq!(assist(ORIGIN, BARREL, &[at(1.0, 61.0)], &t), Err(Skip::NoTargets));
    }
    #[test]
    fn turning_keeps_a_unit_vector_in_the_plane() {
        let to = unit([0.3, 0.9, 0.2]).unwrap();
        let r = turn_toward(BARREL, to, 0.5);
        assert!((length(r) - 1.0).abs() < 1e-5);
        assert!((angle(BARREL, r) - angle(r, to)).abs() < 1e-4);
        assert!(dot(cross(BARREL, to), r).abs() < 1e-5);
    }
    #[test]
    fn switched_off_tuning_says_so() {
        assert_eq!(assist(ORIGIN, BARREL, &[at(1.0, 10.0)], &tuning(0.0)), Err(Skip::Off));
    }
}
