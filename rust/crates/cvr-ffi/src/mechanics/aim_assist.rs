//! Aim assist for the VR guns, the game thread's half (the rule: cvr_body::aim_assist; the shot: cvr-rig's
//! vrik::aim_assist, applied in weapon_aim.rs). Every frame a ranged gun is drawn and aimed by a tracked controller,
//! this publishes the enemy parts the shot may be turned onto: the targeting parts (head, chest, ...) of the people
//! the targeting system finds within range, hostile to the player (the settings may add neutral ones), not crowd, not
//! incapacitated, near enough the barrel to matter and in its sight. The roster of people and parts is asked at 4 Hz
//! (GetTargetParts, as the thrown knife's assist does in melee_throw.rs); their positions, their state and the sight
//! lines every frame, the sight lines only for the parts nearest the barrel.
//!
//! config\aim_assist.ini holds the settings; it is written with the defaults when missing and read again whenever it
//! changes. The log is `[aim-assist]` lines in the plugin log, by the ini's `log` level: 1 the settings and a summary
//! every 10 s of shooting, 2 each assisted shot, 3 every shot and the roster's changes.
use super::lobby_rtti::{self as rt, Val, A};
use super::menu_rt as r;
use crate::script_call::Value;
use cvr_body::aim_assist::{self as math, Skip, Target, Tuning};
use cvr_host::log;
use cvr_rig::vrik::aim_assist::{self as shot, Outcome, Settings, ShotRecord, CLASS_NAMES, COUNTS, COUNT_NAMES};
use red4ext_abi::cname::CName;
use red4ext_abi::handle::{Handle, WeakHandle};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

type V3 = [f32; 3];

/// The roster's refresh, the settings file's check and the summary's period.
const ROSTER_EVERY: Duration = Duration::from_millis(250);
const SETTINGS_EVERY: Duration = Duration::from_secs(1);
const SUMMARY_EVERY: Duration = Duration::from_secs(10);
/// At most this many sight lines a frame (the parts nearest the barrel first), and parts published.
const MAX_SIGHT_LINES: usize = 8;
const MAX_PUBLISHED: usize = 16;
/// What blocks the sight line counts only this far from the part (the hit is on the person, or right in front).
const SIGHT_SLACK_M: f64 = 0.35;
/// Parts this far outside the shot's cone are not looked at: the barrel still moves between this frame and the shot.
const PREFILTER_SCALE: f32 = 1.5;
const PREFILTER_MARGIN_DEG: f32 = 1.0;
// Utils/SharedSlots.hpp: the right gun's muzzle (position, valid) and barrel (forward, valid); the left gun's.
const K_MUZZLE_FWD: i32 = 24;
const K_MUZZLE_FWD_VALID: i32 = 27;
const K_MUZZLE_POS: i32 = 200;
const K_MUZZLE_POS_VALID: i32 = 203;
const K_DUAL_WIELD_ACTIVE: i32 = 165;
const K_LEFT_MUZZLE_POS: i32 = 166;
const K_LEFT_MUZZLE_FWD: i32 = 169;
const K_LEFT_MUZZLE_VALID: i32 = 172;

struct Part {
    component: WeakHandle,
    entity: WeakHandle,
    entity_hash: u64,
    /// Into State::names.
    name: u16,
}
struct State {
    settings: Settings,
    ini_stamp: Option<SystemTime>,
    next_settings: Instant,
    roster: Vec<Part>,
    next_roster: Instant,
    /// Part names, interned (Target::part is the index), and the people's display names, for the log.
    names: Vec<String>,
    people: HashMap<u64, String>,
    publishing: bool,
    // the summary's window
    window_start: Instant,
    frames: u64,
    published: u64,
    sight_lines: u64,
    blocked: u64,
    cost_us: u128,
    cost_max_us: u128,
    turn_sum_deg: f64,
    miss_before_sum_m: f64,
    miss_after_sum_m: f64,
    counts_at_window: [u64; 6],
}
// SAFETY: the handles are used on the game's main thread only (the mechanics' tick).
unsafe impl Send for State {}
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn ini_path() -> PathBuf {
    cvr_host::paths::file(cvr_host::paths::Folder::Config, "aim_assist.ini")
}
fn ini_text(s: &Settings) -> String {
    let t = &s.tuning;
    let c = &s.class_scale;
    format!(
        "; Aim assist for the VR guns (bullet magnetism). Read again whenever this file changes.\n\
         ; A shot that would pass within cone_deg degrees of an enemy's head, chest or limb is turned part of the way\n\
         ; onto it: strength of the angle at the cone's centre, less and less toward its edge, none outside. The laser\n\
         ; dot and the crosshair stay on the barrel.\n\
         enabled={}\n\
         cone_deg={:.2}\n\
         strength={:.2}\n\
         ; Distances in metres: no help closer than min_m, full help to fade_from_m, fading to none at range_m.\n\
         min_m={:.2}\n\
         fade_from_m={:.1}\n\
         range_m={:.1}\n\
         ; The cone's multiplier per weapon class (0 = no help for it) and while no support hand holds the gun.\n\
         pistol={:.2}\n\
         rifle={:.2}\n\
         shotgun={:.2}\n\
         sniper={:.2}\n\
         other={:.2}\n\
         one_hand={:.2}\n\
         ; 1 = only people hostile to you; 0 = neutral ones too (never friends, never the crowd).\n\
         hostile_only={}\n\
         ; 1 = also with the head-aim fallback (the gun follows the head).\n\
         head_aim={}\n\
         ; How old the enemy positions may be when a shot uses them, milliseconds.\n\
         max_age_ms={}\n\
         ; The plugin log's [aim-assist] lines: 0 none, 1 settings and a summary every 10 s of shooting,\n\
         ; 2 every assisted shot too, 3 every shot and who is in range.\n\
         log={}\n",
        u8::from(s.enabled),
        t.cone_deg,
        t.strength,
        t.min_m,
        t.fade_from_m,
        t.range_m,
        c[1],
        c[2],
        c[3],
        c[4],
        c[0],
        s.one_hand,
        u8::from(s.hostile_only),
        u8::from(s.head_aim),
        s.max_age_ms,
        s.log,
    )
}
/// The ini over the defaults: unknown keys and unreadable values are left at the defaults (and said).
fn parse(text: &str) -> (Settings, Vec<String>) {
    let mut s = Settings::default();
    let mut bad = Vec::new();
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        let Ok(x) = value.parse::<f32>() else {
            bad.push(format!("{key}={value}"));
            continue;
        };
        if !x.is_finite() {
            bad.push(format!("{key}={value}"));
            continue;
        }
        let pos = x.max(0.0);
        match key {
            "enabled" => s.enabled = x != 0.0,
            "cone_deg" => s.tuning.cone_deg = pos.min(30.0),
            "strength" => s.tuning.strength = pos.min(1.0),
            "min_m" => s.tuning.min_m = pos,
            "fade_from_m" => s.tuning.fade_from_m = pos,
            "range_m" => s.tuning.range_m = pos.min(200.0),
            "pistol" => s.class_scale[1] = pos,
            "rifle" => s.class_scale[2] = pos,
            "shotgun" => s.class_scale[3] = pos,
            "sniper" => s.class_scale[4] = pos,
            "other" => s.class_scale[0] = pos,
            "one_hand" => s.one_hand = pos,
            "hostile_only" => s.hostile_only = x != 0.0,
            "head_aim" => s.head_aim = x != 0.0,
            "max_age_ms" => s.max_age_ms = pos as u64,
            "log" => s.log = x as i32,
            _ => bad.push(format!("{key} (unknown)")),
        }
    }
    (s, bad)
}
fn describe(s: &Settings) -> String {
    let t = &s.tuning;
    let c = &s.class_scale;
    format!(
        "enabled={} cone={:.2}deg strength={:.2} range {:.1}..{:.0}..{:.0} m, class x pistol {:.2} rifle {:.2} shotgun {:.2} sniper {:.2} other {:.2}, one hand x{:.2}, hostile_only={} head_aim={} max_age={} ms log={}",
        s.enabled, t.cone_deg, t.strength, t.min_m, t.fade_from_m, t.range_m, c[1], c[2], c[3], c[4], c[0], s.one_hand, s.hostile_only, s.head_aim, s.max_age_ms, s.log
    )
}
/// The ini read again when its time stamp moved (written with the defaults when it is missing).
fn watch_settings(st: &mut State, now: Instant) {
    if now < st.next_settings {
        return;
    }
    st.next_settings = now + SETTINGS_EVERY;
    let path = ini_path();
    let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    if stamp.is_none() {
        let written = std::fs::write(&path, ini_text(&Settings::default()).replace('\n', "\r\n")).is_ok();
        log!("[aim-assist] {} missing: written with the defaults ({})\n", path.display(), if written { "ok" } else { "FAILED" });
        st.ini_stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        st.settings = Settings::default();
        shot::set_settings(st.settings);
        return;
    }
    if stamp == st.ini_stamp {
        return;
    }
    st.ini_stamp = stamp;
    let text = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let (s, bad) = parse(&text);
    st.settings = s;
    shot::set_settings(s);
    if s.log > 0 || !bad.is_empty() {
        log!("[aim-assist] settings: {}\n", describe(&s));
    }
    if !bad.is_empty() {
        log!("[aim-assist] settings: ignored {}\n", bad.join(", "));
    }
}

fn intern(names: &mut Vec<String>, name: String) -> u16 {
    if let Some(i) = names.iter().position(|n| *n == name) {
        return i as u16;
    }
    names.push(name);
    (names.len() - 1).min(u16::MAX as usize) as u16
}
fn hostile(st: &State, npc: &Handle, pl: &Handle) -> bool {
    if !r::is_a(npc, "ScriptedPuppet") || !r::b(npc, "IsActive", &[]) || r::b(npc, "IsIncapacitated", &[]) || r::b(npc, "IsCrowd", &[]) {
        return false;
    }
    let attitude = rt::static_num("GameObject", "GetAttitudeTowards", &[A::H(npc), A::H(pl)]).unwrap_or(-1.0);
    if attitude == rt::enum_value("EAIAttitude", "AIA_Hostile") {
        return true;
    }
    !st.settings.hostile_only
        && attitude == rt::enum_value("EAIAttitude", "AIA_Neutral")
        && !rt::static_call("GameObject", "IsFriendlyTowardsPlayer", &[A::H(npc)]).is_some_and(|o| Val::of(&o).bool())
}
/// The people and their parts within range (melee.rs npcs, the parts kept).
fn refresh_roster(st: &mut State, pl: &Handle) {
    let before: Vec<u64> = dedup(st.roster.iter().map(|p| p.entity_hash));
    st.roster.clear();
    let Some(mut q) = r::new_struct("TargetSearchQuery") else { return };
    let qv = r::val(&q);
    r::set(&qv, "testedSet", r::ev("TargetingSet", "Complete"));
    r::set(&qv, "maxDistance", f64::from(st.settings.tuning.range_m));
    r::set(&qv, "filterObjectByDistance", 1.0);
    r::set(&qv, "ignoreInstigator", 1.0);
    if let (Some(filter), Some(sf)) = (rt::global_call("TSF_NPC", &[]), qv.f("searchFilter")) {
        // SAFETY: the filter field and the global's result of the same type.
        unsafe { sf.ty.assign(sf.ptr, filter.as_ptr().cast()) };
    }
    let targeting = super::game_system("GetTargetingSystem");
    let Some((_, outs)) = rt::call_outs(&targeting, "GetTargetParts", &[A::H(pl), A::P(q.as_mut_ptr().cast_const().cast())], 1) else { return };
    let Some(parts) = outs.first() else { return };
    let mut judged: HashMap<u64, bool> = HashMap::new();
    for part in r::items(&Val::of(parts)) {
        let comp = rt::static_call("TS_TargetPartInfo", "GetComponent", &[A::P(part.ptr.cast_const())]).map(|o| Val::of(&o).handle()).unwrap_or_else(Handle::null);
        if comp.is_null() {
            continue;
        }
        let npc = r::o(&comp, "GetEntity", &[]);
        let hash = super::melee::entity_id(&npc);
        if npc.is_null() || hash == 0 {
            continue;
        }
        let ok = *judged.entry(hash).or_insert_with(|| hostile(st, &npc, pl));
        if !ok {
            continue;
        }
        let name = CName(r::id(&comp, "GetName", &[])).text().to_string();
        let name = intern(&mut st.names, name);
        if st.settings.log >= 2 {
            st.people.entry(hash).or_insert_with(|| r::s(&npc, "GetDisplayName", &[]));
        }
        st.roster.push(Part { component: WeakHandle::from_handle(&comp), entity: WeakHandle::from_handle(&npc), entity_hash: hash, name });
    }
    if st.settings.log >= 3 {
        let after: Vec<u64> = dedup(st.roster.iter().map(|p| p.entity_hash));
        for h in after.iter().filter(|h| !before.contains(h)) {
            let parts: Vec<&str> = st.roster.iter().filter(|p| p.entity_hash == *h).map(|p| st.names[p.name as usize].as_str()).collect();
            log!("[aim-assist] in range: {} ({h:016X}) parts {}\n", st.people.get(h).map_or("?", String::as_str), parts.join(","));
        }
        for h in before.iter().filter(|h| !after.contains(h)) {
            log!("[aim-assist] out of range: {} ({h:016X})\n", st.people.get(h).map_or("?", String::as_str));
        }
    }
    if st.people.len() > 512 {
        st.people.clear();
    }
}
fn dedup(it: impl Iterator<Item = u64>) -> Vec<u64> {
    let mut v: Vec<u64> = it.collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn shared3(i: i32) -> V3 {
    [super::belt::shared(i), super::belt::shared(i + 1), super::belt::shared(i + 2)]
}
/// The barrels the next shot can come from: the right gun's, and the left gun's while two are in hand.
fn barrels() -> Vec<(V3, V3)> {
    let mut out = Vec::with_capacity(2);
    if super::belt::shared(K_MUZZLE_POS_VALID) > 0.5 && super::belt::shared(K_MUZZLE_FWD_VALID) > 0.5 {
        if let Some(f) = math::unit(shared3(K_MUZZLE_FWD)) {
            out.push((shared3(K_MUZZLE_POS), f));
        }
    }
    if super::belt::shared(K_DUAL_WIELD_ACTIVE) > 0.5 && super::belt::shared(K_LEFT_MUZZLE_VALID) > 0.5 {
        if let Some(f) = math::unit(shared3(K_LEFT_MUZZLE_FWD)) {
            out.push((shared3(K_LEFT_MUZZLE_POS), f));
        }
    }
    out
}
/// Why nothing is published this frame (None: go on).
fn gate(st: &State, pl: &Handle) -> Option<&'static str> {
    if !st.settings.enabled {
        return Some("off in the settings");
    }
    if pl.is_null() || !r::b(pl, "IsAttached", &[]) || r::b(pl, "IsDead", &[]) {
        return Some("no player");
    }
    let weapon = super::frame_active_weapon(pl).unwrap_or_else(|_| Handle::null());
    if weapon.is_null() || !r::is_a(&weapon, "gameweaponObject") || !r::b(&weapon, "IsRanged", &[]) || super::gun_flight::active_is_loose(&weapon) {
        return Some("no gun drawn");
    }
    // SAFETY: plain engine-thread / XR globals (aim_threat.rs vr_tracked_aim_active).
    let tracked = unsafe { cvr_rig::vrik::env::g_VRBind == 4 && !cvr_rig::vrik::weapon_arm::cvr_anim_is_head_aim_weapon_active() };
    if !tracked && !st.settings.head_aim {
        return Some("not aimed by a tracked controller");
    }
    None
}
/// This frame's parts near a barrel and in its sight, nearest the barrel first.
fn gather(st: &mut State) -> Vec<Target> {
    let barrels = barrels();
    if barrels.is_empty() {
        return Vec::new();
    }
    // the widest cone any shot can have now (the class's, one hand), and some room for the barrel's motion
    let class = shot::weapon_class();
    let cone = shot::effective_tuning(&st.settings, class, false).cone_deg.max(st.settings.tuning.cone_deg);
    let prefilter = cone * PREFILTER_SCALE + PREFILTER_MARGIN_DEG;
    let near = Tuning { cone_deg: prefilter, strength: 1.0, ..st.settings.tuning };
    let mut alive: HashMap<u64, bool> = HashMap::new();
    let mut candidates: Vec<(f32, Target, V3)> = Vec::new();
    for part in &st.roster {
        let ok = *alive.entry(part.entity_hash).or_insert_with(|| {
            let npc = part.entity.lock();
            !npc.is_null() && r::b(&npc, "IsActive", &[]) && !r::b(&npc, "IsIncapacitated", &[])
        });
        if !ok {
            continue;
        }
        let comp = part.component.lock();
        if comp.is_null() {
            continue;
        }
        let Some(p) = rt::static_call("ProjectileTargetingHelper", "GetTargetingComponentsWorldPosition", &[A::H(&comp)]).map(|o| {
            // SAFETY: a Vector4 result.
            let v = unsafe { *(o.as_ptr() as *const [f32; 4]) };
            [v[0], v[1], v[2]]
        }) else {
            continue;
        };
        if !p.iter().all(|v| v.is_finite()) {
            continue;
        }
        let target = Target { point: p, entity: part.entity_hash, part: part.name };
        // the nearest barrel's angle to it, within the wide cone and the distances
        let mut best: Option<(f32, V3)> = None;
        for &(origin, fwd) in &barrels {
            if let Ok(d) = math::assist(origin, fwd, &[target], &near) {
                if best.is_none_or(|b| d.off_deg < b.0) {
                    best = Some((d.off_deg, origin));
                }
            }
        }
        if let Some((off, origin)) = best {
            candidates.push((off, target, origin));
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let queries = super::game_system("GetSpatialQueriesSystem");
    let mut out = Vec::new();
    for (_, target, origin) in candidates.into_iter().take(MAX_SIGHT_LINES) {
        st.sight_lines += 1;
        let (a, b) = (origin.map(f64::from), target.point.map(f64::from));
        let blocked = match super::view::raycast(queries.instance, "SyncRaycastByQueryPreset", a, b, "Sight Blocker", &[Value::Bool(true), Value::Bool(false)]) {
            Ok(Some(hit)) => super::melee::dist(hit, b) >= SIGHT_SLACK_M,
            _ => false,
        };
        if blocked {
            st.blocked += 1;
            continue;
        }
        out.push(target);
        if out.len() >= MAX_PUBLISHED {
            break;
        }
    }
    out
}

fn class_name(class: i32) -> &'static str {
    CLASS_NAMES.get(class as usize).copied().unwrap_or("?")
}
fn log_shot(st: &mut State, rec: &ShotRecord) {
    let level = st.settings.log;
    let who = |t: &Option<Target>| match t {
        Some(t) => format!(
            "{} {}",
            st.people.get(&t.entity).map_or_else(|| format!("{:016X}", t.entity), |n| if n.is_empty() { format!("{:016X}", t.entity) } else { n.clone() }),
            st.names.get(t.part as usize).map_or("?", String::as_str)
        ),
        None => "-".into(),
    };
    let gun = format!("{}{} {}", class_name(rec.class), if rec.left_gun { " (left)" } else { "" }, if rec.two_hands { "2H" } else { "1H" });
    match rec.outcome {
        Outcome::Assisted(d) => {
            st.turn_sum_deg += f64::from(d.turn_deg);
            st.miss_before_sum_m += f64::from(d.miss_before_m);
            st.miss_after_sum_m += f64::from(d.miss_after_m);
            if level >= 2 {
                log!(
                    "[aim-assist] shot {} {gun}: ASSIST -> {} at {:.1} m, off {:.2} deg of cone {:.2}, turned {:.2} deg (w {:.2}), passes {:.0} -> {:.0} cm from it; {} targets, {} ms old\n",
                    rec.seq,
                    who(&rec.target),
                    d.distance_m,
                    d.off_deg,
                    d.cone_deg,
                    d.turn_deg,
                    d.weight,
                    d.miss_before_m * 100.0,
                    d.miss_after_m * 100.0,
                    rec.targets,
                    rec.age_ms
                );
            }
        }
        _ if level < 3 => {}
        Outcome::Skipped(Skip::OutsideCone { nearest_deg, distance_m }) => {
            log!("[aim-assist] shot {} {gun}: none, nearest {:.2} deg off at {:.1} m (outside the cone); {} targets\n", rec.seq, nearest_deg, distance_m, rec.targets)
        }
        Outcome::Skipped(skip) => log!("[aim-assist] shot {} {gun}: none, {:?}; {} targets\n", rec.seq, skip, rec.targets),
        Outcome::Stale(age) => {
            log!("[aim-assist] shot {} {gun}: none, targets {}\n", rec.seq, if age == u64::MAX { "never published".to_string() } else { format!("{age} ms old") })
        }
        Outcome::Disabled => log!("[aim-assist] shot {} {gun}: none, off for this gun\n", rec.seq),
    }
    if level >= 3 {
        log!(
            "[aim-assist]   origin ({:.2}, {:.2}, {:.2}) barrel ({:.4}, {:.4}, {:.4})\n",
            rec.origin[0], rec.origin[1], rec.origin[2], rec.barrel[0], rec.barrel[1], rec.barrel[2]
        );
    }
}
fn summary(st: &mut State, now: Instant) {
    if now.duration_since(st.window_start) < SUMMARY_EVERY {
        return;
    }
    let counts: [u64; 6] = core::array::from_fn(|i| COUNTS[i].load(Ordering::Relaxed));
    let delta: [u64; 6] = core::array::from_fn(|i| counts[i] - st.counts_at_window[i]);
    if delta[0] > 0 && st.settings.log >= 1 {
        let assisted = delta[1].max(1) as f64;
        let parts: Vec<String> = (1..6).filter(|&i| delta[i] > 0).map(|i| format!("{} {}", COUNT_NAMES[i], delta[i])).collect();
        log!(
            "[aim-assist] last {:.0} s: {} shots ({}); assisted turned {:.2} deg and passed {:.0} -> {:.0} cm on average; frames {} published {} targets/frame {:.1}, sight lines {} blocked {}, cost {:.0} us/frame (max {})\n",
            now.duration_since(st.window_start).as_secs_f64(),
            delta[0],
            parts.join(", "),
            st.turn_sum_deg / assisted,
            st.miss_before_sum_m * 100.0 / assisted,
            st.miss_after_sum_m * 100.0 / assisted,
            st.frames,
            st.published,
            if st.frames > 0 { st.published as f64 / st.frames as f64 } else { 0.0 },
            st.sight_lines,
            st.blocked,
            if st.frames > 0 { st.cost_us as f64 / st.frames as f64 } else { 0.0 },
            st.cost_max_us
        );
    }
    st.window_start = now;
    st.counts_at_window = counts;
    (st.frames, st.published, st.sight_lines, st.blocked, st.cost_us, st.cost_max_us) = (0, 0, 0, 0, 0, 0);
    (st.turn_sum_deg, st.miss_before_sum_m, st.miss_after_sum_m) = (0.0, 0.0, 0.0);
}

pub(super) fn tick() {
    let now = Instant::now();
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let st = g.get_or_insert_with(|| State {
        settings: Settings::default(),
        ini_stamp: None,
        next_settings: now,
        roster: Vec::new(),
        next_roster: now,
        names: Vec::new(),
        people: HashMap::new(),
        publishing: false,
        window_start: now,
        frames: 0,
        published: 0,
        sight_lines: 0,
        blocked: 0,
        cost_us: 0,
        cost_max_us: 0,
        turn_sum_deg: 0.0,
        miss_before_sum_m: 0.0,
        miss_after_sum_m: 0.0,
        counts_at_window: [0; 6],
    });
    watch_settings(st, now);
    let pl = super::belt::player();
    match gate(st, &pl) {
        Some(why) => {
            if st.publishing {
                shot::withdraw();
                st.roster.clear();
                st.publishing = false;
                if st.settings.log >= 3 {
                    log!("[aim-assist] stopped: {why}\n");
                }
            }
        }
        None => {
            if !st.publishing && st.settings.log >= 3 {
                log!("[aim-assist] started: a gun out, aimed by a tracked controller\n");
            }
            st.publishing = true;
            if now >= st.next_roster {
                st.next_roster = now + ROSTER_EVERY;
                refresh_roster(st, &pl);
            }
            let targets = gather(st);
            shot::publish(&targets);
            st.frames += 1;
            st.published += targets.len() as u64;
            let cost = now.elapsed().as_micros();
            st.cost_us += cost;
            st.cost_max_us = st.cost_max_us.max(cost);
        }
    }
    let (shots, dropped) = shot::drain_shots();
    for rec in &shots {
        log_shot(st, rec);
    }
    if dropped > 0 && st.settings.log >= 2 {
        log!("[aim-assist] {dropped} shot lines dropped (the log was full)\n");
    }
    summary(st, now);
}
/// The world goes (save load, detach): no handle kept, no targets left for a shot.
pub(in crate::mechanics) fn detach() {
    shot::withdraw();
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(st) = g.as_mut() {
        st.roster.clear();
        st.people.clear();
        st.publishing = false;
    }
}
pub(super) fn shutdown() {
    detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_written_defaults_read_back_as_the_defaults() {
        let d = Settings::default();
        let (s, bad) = parse(&ini_text(&d));
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(s, d);
    }
    #[test]
    fn bad_and_unknown_lines_are_named_and_skipped() {
        let (s, bad) = parse("cone_deg = 5 ; wider\nstrength=lots\nwobble=1\n");
        assert_eq!(s.tuning.cone_deg, 5.0);
        assert_eq!(s.tuning.strength, Settings::default().tuning.strength);
        assert_eq!(bad.len(), 2);
    }
}
