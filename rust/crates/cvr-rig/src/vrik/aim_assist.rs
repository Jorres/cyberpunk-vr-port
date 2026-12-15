//! Aim assist on the shot (cvr_body::aim_assist is the arithmetic, the rule and why). Three parties meet here:
//!
//!   - the game thread (cvr-ffi mechanics::aim_assist) sets the settings from config\aim_assist.ini and, every frame
//!     a gun is out, publishes the enemy parts near the barrel that it can see (`publish`); it also drains the
//!     shot log (`drain_shots`) and writes it to the plugin log there, never from the shot's own thread;
//!   - the shot (weapon_aim.rs, Hooked_WaPhysicalRayOrigin) asks `on_shot` for its direction. The PhysicalRay
//!     evaluators run on the effect workers, one call per pellet: the decision is made once per gun and muzzle frame
//!     (g_provMuzzleSeq advances with each SetVRMuzzleQuat) and every pellet of that shot gets the same one, so a
//!     shotgun's pattern moves as a whole and keeps its shape (the forward callsite rotates it onto this axis);
//!   - nothing else: the laser dot and the crosshair stay on the barrel, so what the player sees is where they aim.
//!
//! A snapshot older than the settings' max_age_ms is not used: a paused game, a holstered gun or a mechanic that
//! stopped publishing never leaves shots bending toward where an enemy was.
use cvr_body::aim_assist::{self as math, Decision, Skip, Target, Tuning, V3};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[allow(non_upper_case_globals)]
extern "C" {
    static CyberpunkVR_TwoHandActive: i32;
    static CyberpunkVR_WeaponClass: i32;
}

/// The weapon classes (provider.rs SetVRWeaponClass: 0 unknown, 1 handgun/revolver, 2 rifle/SMG/LMG, 3 shotgun,
/// 4 sniper/precision rifle, 5 melee).
pub const CLASS_NAMES: [&str; 6] = ["other", "pistol", "rifle", "shotgun", "sniper", "melee"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub tuning: Tuning,
    /// The cone's multiplier per weapon class (0 = no help for that class).
    pub class_scale: [f32; 6],
    /// The cone's multiplier while no support hand holds the gun (a pistol in one hand, a rifle held by the grip).
    pub one_hand: f32,
    /// Only enemies hostile to the player (else neutral non-crowd people too).
    pub hostile_only: bool,
    /// Also with the head-aim fallback (the barrel follows the head, not a controller).
    pub head_aim: bool,
    /// The target snapshot's useful life.
    pub max_age_ms: u64,
    /// 0 off, 1 settings and a summary every 10 s, 2 each assisted shot, 3 every shot and the target roster.
    pub log: i32,
}
impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: true,
            tuning: Tuning::default(),
            class_scale: [1.0, 1.25, 1.0, 0.75, 0.5, 0.0],
            one_hand: 1.25,
            hostile_only: true,
            head_aim: false,
            max_age_ms: 150,
            log: 1,
        }
    }
}
static SETTINGS: Mutex<Option<Settings>> = Mutex::new(None);
pub fn settings() -> Settings {
    SETTINGS.lock().unwrap_or_else(|p| p.into_inner()).unwrap_or_default()
}
pub fn set_settings(s: Settings) {
    *SETTINGS.lock().unwrap_or_else(|p| p.into_inner()) = Some(s);
}

/// The drawn gun's class (the right hand's, or the only gun's).
pub fn weapon_class() -> i32 {
    // SAFETY: a plain exported int, written on the game thread.
    unsafe { core::ptr::read_volatile(&raw const CyberpunkVR_WeaponClass) }
}
/// The cone for a shot: the settings' cone scaled by the gun's class and, with no support hand on it, by one_hand.
pub fn effective_tuning(s: &Settings, class: i32, two_hands: bool) -> Tuning {
    let class_scale = s.class_scale.get(class as usize).copied().unwrap_or(1.0);
    let hands = if two_hands { 1.0 } else { s.one_hand };
    Tuning { cone_deg: s.tuning.cone_deg * class_scale * hands, ..s.tuning }
}

// ---------------------------------------------------------------- the targets, from the game thread
struct Snapshot {
    targets: Vec<Target>,
    stamp_ms: u64,
}
static SNAPSHOT: Mutex<Snapshot> = Mutex::new(Snapshot { targets: Vec::new(), stamp_ms: 0 });

fn now_ms() -> u64 {
    // SAFETY: a plain kernel call.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}
/// This frame's targets (an empty list still stamps the frame: "looked, nothing there").
pub fn publish(targets: &[Target]) {
    let mut g = SNAPSHOT.lock().unwrap_or_else(|p| p.into_inner());
    g.targets.clear();
    g.targets.extend_from_slice(targets);
    g.stamp_ms = now_ms();
}
/// No targets until the next publish (no gun, a menu, the assist off).
pub fn withdraw() {
    let mut g = SNAPSHOT.lock().unwrap_or_else(|p| p.into_inner());
    g.targets.clear();
    g.stamp_ms = 0;
}

// ---------------------------------------------------------------- the shot log, drained by the game thread
#[derive(Clone, Copy, Debug)]
pub enum Outcome {
    Assisted(Decision),
    Skipped(Skip),
    /// The snapshot was older than max_age_ms (or never published): its age, u64::MAX for none.
    Stale(u64),
    /// Off in the settings, or the class's scale is 0.
    Disabled,
}
#[derive(Clone, Copy, Debug)]
pub struct ShotRecord {
    pub seq: u32,
    pub left_gun: bool,
    pub class: i32,
    pub two_hands: bool,
    pub origin: V3,
    pub barrel: V3,
    pub targets: usize,
    pub age_ms: u64,
    pub outcome: Outcome,
    /// The assisted target itself (its entity and the publisher's part index), when there was one.
    pub target: Option<Target>,
}
const LOG_CAPACITY: usize = 64;
static SHOTS: Mutex<Vec<ShotRecord>> = Mutex::new(Vec::new());
/// Shots dropped from the log because the game thread had not drained it.
static SHOTS_DROPPED: AtomicU64 = AtomicU64::new(0);
pub fn drain_shots() -> (Vec<ShotRecord>, u64) {
    let shots = std::mem::take(&mut *SHOTS.lock().unwrap_or_else(|p| p.into_inner()));
    (shots, SHOTS_DROPPED.swap(0, Ordering::Relaxed))
}
fn record(r: ShotRecord) {
    // never wait on the game thread here: a busy log loses a line, not a frame
    let Ok(mut g) = SHOTS.try_lock() else {
        SHOTS_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    if g.len() >= LOG_CAPACITY {
        g.remove(0);
        SHOTS_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    g.push(r);
}

/// Running totals since the game started: shots seen, assisted, outside the cone, no targets, stale, disabled.
pub static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub const COUNT_NAMES: [&str; 6] = ["shots", "assisted", "outside-cone", "no-targets", "stale", "disabled"];
fn bump(i: usize) {
    COUNTS[i].fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------- the shot
/// The decision of the shot in flight, per gun (right, left): its muzzle frame and the direction it gave.
static SHOT: Mutex<[(u32, V3); 2]> = Mutex::new([(u32::MAX, [0.0; 3]); 2]);

/// The direction for a player's shot from `origin` along unit `barrel` (the barrel itself when nothing helps).
/// `seq` is the muzzle frame (g_provMuzzleSeq) the shot's origin evaluator sampled, `class` the gun's.
pub fn on_shot(origin: V3, barrel: V3, seq: u32, left_gun: bool, class: i32) -> V3 {
    let gun = usize::from(left_gun);
    {
        let g = SHOT.lock().unwrap_or_else(|p| p.into_inner());
        if g[gun].0 == seq {
            return g[gun].1; // another pellet of the same shot
        }
    }
    let s = settings();
    // SAFETY: a plain exported int, written by the grip on the game thread.
    let two_hands = !left_gun && unsafe { core::ptr::read_volatile(&raw const CyberpunkVR_TwoHandActive) } != 0;
    let tuning = effective_tuning(&s, class, two_hands);
    let (targets, stamp) = {
        let g = SNAPSHOT.lock().unwrap_or_else(|p| p.into_inner());
        (g.targets.clone(), g.stamp_ms)
    };
    let age = if stamp == 0 { u64::MAX } else { now_ms().saturating_sub(stamp) };
    let mut target = None;
    let (forward, outcome) = if !s.enabled || !(tuning.cone_deg > 0.0) {
        bump(5);
        (barrel, Outcome::Disabled)
    } else if age > s.max_age_ms {
        bump(4);
        (barrel, Outcome::Stale(age))
    } else {
        match math::assist(origin, barrel, &targets, &tuning) {
            Ok(d) => {
                bump(1);
                target = targets.get(d.target).copied();
                (d.forward, Outcome::Assisted(d))
            }
            Err(skip) => {
                bump(if matches!(skip, Skip::OutsideCone { .. }) { 2 } else { 3 });
                (barrel, Outcome::Skipped(skip))
            }
        }
    };
    bump(0);
    SHOT.lock().unwrap_or_else(|p| p.into_inner())[gun] = (seq, forward);
    if s.log > 0 {
        record(ShotRecord { seq, left_gun, class, two_hands, origin, barrel, targets: targets.len(), age_ms: age, outcome, target });
    }
    forward
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_and_hands_scale_the_cone() {
        let s = Settings::default();
        let pistol_one_hand = effective_tuning(&s, 1, false);
        assert!((pistol_one_hand.cone_deg - 3.0 * 1.25 * 1.25).abs() < 1e-5);
        assert_eq!(effective_tuning(&s, 5, false).cone_deg, 0.0);
        assert_eq!(effective_tuning(&s, 2, true).cone_deg, 3.0);
        assert_eq!(effective_tuning(&s, 99, true).cone_deg, 3.0);
    }
}
