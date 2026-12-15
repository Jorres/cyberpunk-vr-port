//! Controller-driven Monowire choreography. All distances in metres, all clocks in seconds.
//! The animation graph owns this state alongside COMBAT. No changes to the exported Wire ABI.
use crate::wire::{dot, finite, length, unit, v3, Vec3, Wire, COUNT};
use cvr_body::cmath::{cos, exp, sin};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    Original,
    Flow,
    Horizontal,
    Diagonal,
    Orbit,
    Rift,
    Cross,
    Scissors,
    #[allow(dead_code)]
    Crescent, // reference only
    Cascade,
    Phantom,
    Guillotine,
    Afterimage,
    Fracture,
    Shuffle,
    Adaptive,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub style: Style,
    pub sensitivity: f32,
    pub reach: f32,
    pub tempo: f32,
    pub join: bool,
    pub both: bool,
    pub triggers: bool,
    pub record: bool,
    pub travel: f32,
    pub native_pose: bool,
    pub pull: bool,
    pub far_width: f32,
    pub vanish: bool,
    pub centered: bool,
}
impl Settings {
    pub const DEFAULT: Self = Self {
        style: Style::Cross,
        sensitivity: 1.,
        reach: 1.,
        tempo: 0.72,
        join: true,
        both: true,
        triggers: true,
        record: true,
        travel: 0.105,
        native_pose: true,
        pull: false,
        far_width: 3.65,
        vanish: true,
        centered: false,
    };
    pub fn parse(text: &str) -> Option<Self> {
        let mut cfg = Self::DEFAULT;
        let mut found = false;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split([';', '#']).next()?.trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            let value = value.trim();
            let number = || value.parse::<f32>().ok().filter(|n| n.is_finite());
            match key.trim() {
                "draw" => {
                    cfg.pull = match value {
                        "pull" => true,
                        "auto" => false,
                        _ => return None,
                    }
                }
                "recovery" => {
                    cfg.vanish = match value {
                        "vanish" => true,
                        "return" => false,
                        _ => return None,
                    }
                }
                "scissors" => {
                    cfg.centered = match value {
                        "sweep" => false,
                        "lunge" => true,
                        _ => return None,
                    }
                }
                "far_width" => cfg.far_width = number()?.clamp(1., 9.),
                "travel_cm" => cfg.travel = number()?.clamp(5., 30.) * 0.01,
                "native_pose" => {
                    cfg.native_pose = match value {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    }
                }
                "record" => {
                    cfg.record = match value {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    }
                }
                "deploy" => {
                    cfg.triggers = match value {
                        "triggers" => true,
                        "grips" => false,
                        _ => return None,
                    }
                }
                "mode" | "grips" => {
                    cfg.both = match value {
                        "both" => true,
                        "independent" => false,
                        _ => return None,
                    }
                }
                "style" => {
                    cfg.style = match value {
                        "phantom" => Style::Phantom,
                        "guillotine" => Style::Guillotine,
                        "afterimage" => Style::Afterimage,
                        "fracture" => Style::Fracture,
                        "cross" => Style::Cross,
                        "horizontal" => Style::Horizontal,
                        "diagonal" => Style::Diagonal,

                        "rift" => Style::Rift,
                        "scissors" => Style::Scissors,
                        "cascade" => Style::Cascade,
                        "shuffle" => Style::Shuffle,
                        "adaptive" => Style::Adaptive,
                        "original" => Style::Original,
                        _ => return None,
                    };
                    found = true;
                }
                "sensitivity" => cfg.sensitivity = number()?.clamp(0.5, 2.),
                "reach" => cfg.reach = number()?.clamp(0.5, 1.),
                "tempo" => cfg.tempo = number()?.clamp(0.65, 1.5),
                "join" => {
                    cfg.join = match value {
                        "1" => true,
                        "0" => false,
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        found.then_some(cfg)
    }
}

pub static RAW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static ACTIVE_CFG: std::sync::Mutex<(Settings, Option<Decision>)> =
    std::sync::Mutex::new((Settings::DEFAULT, None));
pub static BOTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub static TRAVEL_MM: [std::sync::atomic::AtomicU32; 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 2];
pub static TAUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static NATIVE_POSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub static TRIGGERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub static GATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub fn buttons(available: bool, both: bool, triggers: bool, raw: u32) -> [bool; 2] {
    let v = if triggers { raw >> 16 } else { raw };
    let pressed = [v & 255 >= 128, (v >> 8) & 255 >= 128];
    if !available || (both && pressed != [true, true]) {
        [false, false]
    } else {
        pressed
    }
}
pub fn strong(side: usize) -> bool {
    use std::sync::atomic::Ordering;
    let raw = RAW.load(Ordering::Acquire);
    buttons(true, false, !TRIGGERS.load(Ordering::Acquire), raw)[side]
}

pub static REQUESTED: std::sync::Mutex<Settings> = std::sync::Mutex::new(Settings::DEFAULT);
pub static CUSTOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

// Released, idle, or in the outward part of an intentional stroke. The game thread still
// requires moving contact geometry and retains the native strong-attack and hit paths.
pub static SEQUENCE: [std::sync::atomic::AtomicU32; 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 2];
// Per side, high 16 bits = farthest visible sample range in mm,
// low 16 bits = nominal diameter there in micrometres, before rasterization.
pub static CORE_SAMPLE: [std::sync::atomic::AtomicU32; 2] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 2];
pub static CASTING: [std::sync::atomic::AtomicBool; 2] =
    [const { std::sync::atomic::AtomicBool::new(false) }; 2];

const CUSTOM_STYLES: [Style; 9] = [
    Style::Phantom,
    Style::Guillotine,
    Style::Afterimage,
    Style::Fracture,
    Style::Horizontal,
    Style::Diagonal,
    Style::Scissors,
    Style::Cascade,
    Style::Rift,
];
impl Style {
    fn paired(self) -> bool {
        !matches!(self, Style::Flow | Style::Original | Style::Shuffle)
    }
}
fn envelope(phase: f32) -> f32 {
    ease(phase / 0.23) * (1. - ease((phase - 0.51) / 0.49))
}
// Preserve near-field exposure and increase the projected area of the emissive core.
pub fn width(distance: f32, peak: f32) -> f32 {
    if !distance.is_finite() {
        return 1.;
    }
    // For the 2.6 mm core hold angular diameter beyond 1.4 m, up to 6 m.
    // Lower presets preserve the previous bounded curve for comparisons.
    if peak > 4.5 {
        let scale = (distance.min(6.) * (peak * 0.25)).max(1.);
        return 1. + (scale - 1.) * ease((distance - 0.95) / 0.45);
    }
    let d = (distance - 0.95).max(0.);
    1. + (peak - 1.) * (0.30 * ease(d / 1.05) + 0.70 * ease((d - 0.72) / 2.25))
}
pub fn radial(width: f32, axis: Vec3) -> [f32; 3] {
    [axis.x, axis.y, axis.z].map(|v| 1. + (width - 1.) * (1. - v * v).clamp(0., 1.))
}
const ZERO: Vec3 = v3(0., 0., 0.);
fn ease(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}
fn mix(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    a + (b - a) * t
}
// Left wrist pickup is shared by both arms and advances once per XR epoch.
#[derive(Clone, Copy)]
pub struct Pickup {
    pub latched: bool,
    pub transfer: f32,
    pub ready: bool,
    furthest: f32,
    last: f32,
    quiet: f32,
}
impl Pickup {
    pub const NEW: Self = Self {
        latched: false,
        transfer: 0.,
        ready: false,
        furthest: 0.,
        last: 0.,
        quiet: 0.,
    };
    pub fn update(&mut self, held: bool, near: f32, span: f32, dt: f32) {
        if !held || !near.is_finite() || !span.is_finite() || !dt.is_finite() || dt > 0.25 {
            *self = Self::NEW;
            return;
        }
        if self.ready {
            return;
        }
        if !self.latched {
            if near > 0.20 || span > 0.30 {
                return;
            }
            self.latched = true;
            self.last = span;
        }
        self.furthest = self.furthest.max(span);
        self.transfer = ease((self.furthest - 0.20) / 0.15);
        let h = dt.clamp(0., 0.05);
        if self.transfer == 1. && (span - self.last).abs() <= 0.65 * h + 0.001 {
            self.quiet += h;
        } else {
            self.quiet = 0.;
        }
        self.last = span;
        self.ready = self.quiet >= 0.105;
    }
    pub fn start(&self, slot: Vec3, left: Vec3) -> Vec3 {
        mix(slot, left, self.transfer)
    }
}
#[derive(Clone, Copy)]
struct Stroke {
    samples: [Vec3; 24],
    periods: [f32; 24],
    cursor: usize,
    last_wrist: Vec3,
    quiet: f32,
    travel: f32,
    axis: Vec3,
    tangent: Vec3,
    age: f32,
    armed: bool,
    energy: f32,
    reprise: [Vec3; COUNT],
    blend: bool,
    // Flow is a continuously driven chain of lagging directions.
    trail: [Vec3; COUNT],
}
impl Stroke {
    const NEW: Self = Self {
        samples: [ZERO; 24],
        periods: [0.; 24],
        cursor: 0,
        last_wrist: ZERO,
        quiet: 0.,
        travel: 0.,
        axis: ZERO,
        tangent: ZERO,
        age: 10.,
        armed: true,
        energy: 0.,
        reprise: [ZERO; COUNT],
        blend: false,
        trail: [ZERO; COUNT],
    };
    fn sample(
        &mut self,
        w: &mut Wire,
        a: Vec3,
        d: Vec3,
        forward: Vec3,
        held: bool,
        dt: f32,
        carry: Vec3,
        cfg: Settings,
        locked: bool,
        wrist: Vec3,
    ) {
        // A chord of real controller translations. Neither the animated thumb
        // nor finger curl nor a change in pointing direction can start a cast.
        let delta = wrist - self.last_wrist - carry;
        let reset = !w.valid || dt > 0.10 || length(delta) > 0.42 || !finite(delta);
        let h = dt.clamp(0., 0.05);
        let axis = unit(forward);
        if reset {
            *self = Self::NEW;
            self.trail.fill(axis);
            w.motion = ZERO;
            w.velocity.fill(ZERO);
            w.deployed = 0.;
            w.planes.fill(Default::default());
        }
        self.last_wrist = wrist;
        if !held || reset || w.deployed < 0.7 {
            self.periods.fill(0.);
            self.travel = 0.;
            w.motion = ZERO;
        } else if h > 0.0001 {
            self.samples[self.cursor] = delta;
            self.periods[self.cursor] = h;
            self.cursor = (self.cursor + 1) % 24;
            let mut chord = ZERO;
            let mut span = 0f32;
            for k in 0..24 {
                let j = (self.cursor + 23 - k) % 24;
                let sample = self.periods[j];
                if sample <= 0. || span >= 0.105 {
                    break;
                }
                let take = sample.min(0.105 - span);
                chord = chord + self.samples[j] * (take / sample);
                span += take;
            }
            self.travel = length(chord);
            let avg = chord * (1. / span.max(0.055));
            w.motion = mix(w.motion, avg, 1. - exp(-h / 0.022));
        }
        w.valid = true;
        w.last_anchor = a;
        w.last_direction = d;
        w.deployed = (w.deployed + h * if held { 8. } else { -10. }).clamp(0., 1.);
        // Advance the lead-in and tail faster without speeding up the sweep.
        let rate = if cfg.style == Style::Flow {
            1.
        } else {
            1. + 0.34 * (1. - ease(self.age / 0.115)) + 0.21 * ease((self.age - 0.46) / 0.14)
        };
        self.age += h * cfg.tempo * rate;
        let lateral = w.motion - axis * dot(w.motion, axis);
        let speed = length(lateral) * cfg.sensitivity;
        let drive = (length(w.motion) * cfg.sensitivity).min(8.);
        let flow = cfg.style == Style::Flow;
        let threshold = if flow { 1.16 } else { 1.32 };
        let deliberate = self.travel >= cfg.travel && drive >= threshold;
        let reversed = dot(lateral, self.tangent) < -1.05;
        if drive < 0.48 {
            self.quiet += h;
        } else {
            self.quiet = 0.;
        }
        if self.quiet >= 0.075 || reversed {
            self.armed = true;
        }
        if !held {
            self.armed = true;
            if w.deployed == 0. {
                *self = Self::NEW;
                self.trail.fill(axis);
                w.motion = ZERO;
            }
        } else if !locked && w.deployed >= 0.95 && self.armed && deliberate && self.age > 0.40 {
            self.blend = w.swing_tension > 0.01;
            if self.blend {
                for j in 0..COUNT {
                    self.reprise[j] = w.point[j] - w.point[0];
                }
            }
            self.age = 0.;
            // Preserve the measured swing plane. A forward thrust goes
            // forward rather than being assigned a random vertical direction.
            self.axis = unit(axis * 0.78 + unit(w.motion) * 0.22);
            self.tangent = if speed > 0.40 {
                unit(lateral - self.axis * dot(lateral, self.axis))
            } else {
                ZERO
            };
            self.armed = false;
        }
        let target = if held
            && self.age < 0.55
            && w.deployed >= 0.95
            && (deliberate || drive > 0.65 && self.energy > 0.2)
        {
            ease((drive - 0.45) / 1.50)
        } else {
            0.
        };
        let target = if flow && self.age < 0.205 && held {
            target.max(0.69)
        } else {
            target
        };
        self.energy += (target - self.energy)
            * (1. - exp(-h * cfg.tempo / if target > self.energy { 0.095 } else { 0.16 }));
        if self.energy < 0.02 {
            self.energy = 0.;
        }
        let duration = 0.62;
        let phase = self.age / duration;
        w.swing_tension = if flow {
            ease(self.energy * 1.55)
        } else {
            envelope(phase)
        };
        if flow {
            let steer = unit(axis * 0.78 + lateral * (1.15 / length(lateral).max(1.)));
            // Cascaded filters advance from tip to root to keep the delay independent of frame rate.
            let steps = (h * 360.).ceil().max(1.) as usize;
            let k = 1. - exp(-h * cfg.tempo * 205. / steps as f32);
            for _ in 0..steps {
                for i in (1..COUNT).rev() {
                    self.trail[i] = unit(mix(self.trail[i], self.trail[i - 1], k));
                }
                self.trail[0] = steer;
            }
        }
    }
    fn direction(&self, cfg: Settings, u: f32, i: usize) -> Vec3 {
        if cfg.style == Style::Flow {
            return self.trail[i];
        }
        let phase = self.age / 0.62;
        // A travelling bend: the base leads, the end still sweeps after the wrist stops.
        let angle = 1.75 * ease((phase - 0.02 - 0.20 * u * u) / 0.58) - 0.56;
        unit(self.axis * cos(angle) + self.tangent * sin(angle))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decision {
    pub id: u32,
    pub lead: usize,
    pub family: &'static str,
    pub vector: [f32; 3],
    pub speed: f32,
    pub acceleration: f32,
    pub displacement: f32,
    pub sync: f32,
    pub intensity: f32,
    pub weights: [u16; 9],
    pub roll: u32,
}

impl Pair {
    // All candidates share the normal cast gate. The second hand is an optional bonus.
    fn adapt(&mut self, lead: usize, motion: [Vec3; 2], acceleration: f32) {
        let v = motion[lead];
        let speed = length(v);
        let other = motion[1 - lead];
        let sync = (dot(v, other) / speed.max(length(other)).max(0.01).powi(2)).clamp(0., 1.);
        let right = v3(self.facing.y, -self.facing.x, 0.);
        let dir = unit(v);
        let x = dot(dir, right);
        let y = dot(dir, self.facing);
        let z = dir.z;
        let h = x.abs();
        let up = z.abs();
        let diag = 2. * h * up;
        let flat = (h - 0.85 * up).max(0.);
        let vertical = (up - 0.85 * h).max(0.);
        let push = y.max(0.);
        let intensity = (0.55 * ease((speed - 1.3) / 1.1)
            + 0.25 * ease((acceleration - 7.) / 25.)
            + 0.20 * ease((self.distance(lead) - 0.105) / 0.10))
        .clamp(0., 1.);
        let family = if y.abs() > h.max(up) {
            if y > 0. {
                "forward"
            } else {
                "back"
            }
        } else if diag > 0.52 {
            "diagonal"
        } else if h > up {
            "horizontal"
        } else if z > 0. {
            "up"
        } else {
            "down"
        };
        // In CUSTOM_STYLES order. The broad variations remain available even
        // to someone using only one comfortable direction and speed.
        let scores = [
            8. + 10. * diag + 9. * intensity,
            1.5 + 48. * vertical + 5. * up,
            5. + 10. * flat + 17. * intensity,
            0., // Fracture remains available manually and in Shuffle.
            2. + 148. * flat * flat + 26. * h,
            2. + 137. * diag * diag + 20. * diag,
            0.5 + (31. + 42. * sync) * push * push * push,
            3. + 7. * intensity + 19. * sync,
            6. + 20. * y.abs() + 10. * sync + 5. * h,
        ];
        let weights = std::array::from_fn::<_, 9, _>(|i| {
            if CUSTOM_STYLES[i] == self.selected {
                0
            } else {
                (scores[i] * 10.).round() as u16
            }
        });
        let total: usize = weights.iter().map(|&x| x as usize).sum();
        let roll = self.random(total);
        let mut edge = 0;
        for (i, weight) in weights.iter().enumerate() {
            edge += *weight as usize;
            if roll < edge {
                self.selected = CUSTOM_STYLES[i];
                break;
            }
        }
        self.decision = Decision {
            id: self.decision.id.wrapping_add(1),
            lead,
            family,
            vector: [x, y, z],
            speed,
            acceleration,
            displacement: self.distance(lead),
            sync,
            intensity,
            weights,
            roll: roll as u32,
        };
    }
}

#[derive(Clone, Copy)]
pub struct Pair {
    pub decision: Decision,
    strokes: [Stroke; 2],
    joined: f32,
    loop_driver: Option<usize>,
    deck: [Style; 9],
    remaining: usize,
    seed: u32,
    selected: Style,
    consumed: bool,
    pub drawing: bool,
    mid: Vec3,
    launch: Vec3,
    pub body: Vec3,
    pub facing: Vec3,
}
impl Pair {
    pub const NEW: Self = Self {
        decision: Decision {
            id: 0,
            lead: 0,
            family: "idle",
            vector: [0.; 3],
            speed: 0.,
            acceleration: 0.,
            displacement: 0.,
            sync: 0.,
            intensity: 0.,
            weights: [0; 9],
            roll: 0,
        },
        strokes: [Stroke::NEW; 2],
        joined: 0.,
        loop_driver: None,
        deck: CUSTOM_STYLES,
        remaining: 0,
        seed: 0,
        selected: Style::Shuffle,
        consumed: false,
        drawing: false,
        mid: ZERO,
        launch: ZERO,
        body: ZERO,
        facing: v3(0., 1., 0.),
    };
    pub fn seed_once(&mut self, time: u64) {
        if self.seed == 0 {
            self.seed = (time as u32 ^ 0x9e3779b9).max(1);
        }
    }
    fn random(&mut self, n: usize) -> usize {
        self.seed_once(0);
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed as usize) % n
    }
    fn draw(&mut self) {
        if self.remaining == 0 {
            self.remaining = self.deck.len();
            for i in (1..self.remaining).rev() {
                let j = self.random(i + 1);
                self.deck.swap(i, j);
            }
            if self.deck[self.remaining - 1] == self.selected {
                let j = self.random(self.remaining - 1);
                self.deck.swap(j, self.remaining - 1);
            }
        }
        self.remaining -= 1;
        self.selected = self.deck[self.remaining];
        self.consumed = false;
    }
    pub fn effective(&self, style: Style) -> Style {
        if matches!(style, Style::Shuffle | Style::Adaptive) {
            self.selected
        } else {
            style
        }
    }
    // Render-only folds. The underlying Loop path remains the collision and damage path.
    // Alternating signs across the two hands keep the outgoing and returning arcs distinct.
    pub fn fold(&self, style: Style, side: usize, points: &mut [Vec3; COUNT]) {
        let Some(lead) = self.loop_driver else { return };
        let adaptive = style == Style::Adaptive;
        let style = self.effective(style);
        if !style.paired() {
            return;
        }
        let axis = self.strokes[lead].axis;
        let right = unit(v3(axis.y, -axis.x, 0.));
        let up = v3(0., 0., 1.);
        let phase = self.strokes[lead].age / 0.62;
        let strength = ease(self.joined) * envelope(phase);
        if strength <= 0. {
            return;
        }
        let sign = if side == lead { 1. } else { -1. };
        // Normalize the reach once. Keep the bend visible until the span is reeled in.
        let span = length(points[COUNT - 1] - points[0]);
        let radius = (span * 0.78 / strength.max(0.18)).min(2.65);
        let release = ease((phase - 0.51) / 0.49);
        let tilt = if dot(self.strokes[lead].tangent, right) < 0. {
            -1.
        } else {
            1.
        };
        let tilt = if adaptive && self.decision.vector[2] < 0. {
            -tilt
        } else {
            tilt
        };
        for j in 1..COUNT - 1 {
            let u = j as f32 / (COUNT - 1) as f32;
            let turn = sin(core::f32::consts::PI * u);
            let wave = sin(core::f32::consts::PI * 2. * u + (0.50 - phase) * 1.55 * turn);
            let pi = core::f32::consts::PI;
            let hand = if side == 0 { -1. } else { 1. };
            let offset = match style {
                Style::Horizontal => right * (sign * wave) + up * (0.22 * hand * turn),
                Style::Diagonal => {
                    (up + right * tilt) * (sign * wave * 0.78) + right * (0.22 * hand * turn)
                }
                Style::Orbit => {
                    // A counterposed double helix rolls around the measured swing axis.
                    let theta = pi * (2.1 * u - 1.6 * phase) * tilt;
                    let rim = sign * (turn * 2.15).min(1.) * (1. - 0.24 * u);
                    (right * cos(theta) + up * sin(theta)) * rim
                }
                Style::Rift => {
                    // Two staggered figure eights, opening on opposite sides of the stroke.
                    let t = 2. * pi * u + turn * (phase - 0.46) * 1.75;
                    right * (hand * sin(t) * 1.13)
                        + up * (0.86 * sin(2. * t + sign * turn * 0.52) * tilt)
                }
                Style::Scissors => {
                    // Both strands climb together while their horizontal order reverses.
                    let x = hand * (0.78 * sin(2. * pi * u) + 0.34 * (0.45 - phase) * turn);
                    let z = turn * (1.15 * (phase - 0.47) + 1.08 * (2. * u - 1.) * 2.35);
                    right * x + up * z
                }
                Style::Crescent => {
                    // Two edges of one wide bow. Roll the bow into the hand's sweep.
                    let arch = turn * (0.74 + 0.18 * sign);
                    right * (hand * 1.04 * turn)
                        + up * (arch * (0.38 + 0.93 * cos(pi * u))
                            + hand * turn * (phase - 0.5) * 0.82)
                }
                Style::Cascade => {
                    // A travelling train of successively smaller echoes, staggered across hands.
                    let theta = 6. * pi * u - 4.8 * pi * phase + sign * 0.52;
                    let env = (turn * 4.).min(1.) * (1. - 0.68 * u);
                    right * (env * 0.76 * cos(theta) + hand * turn * 0.32) + up * (env * sin(theta))
                }
                Style::Cross => {
                    up * (sign * wave * (0.78 + 0.22 * turn)).clamp(-0.32, 0.65)
                        + right * (0.32 * sign * wave)
                }
                _ => ZERO,
            };
            let curl = (up * (-0.55) + right * (0.58 * hand - 0.32 * tilt)) * turn;
            let returning = mix(offset, curl, release * (1. - u * 0.6));
            points[j] = points[j] + returning * (strength * radius);
        }
    }
    pub fn started(&self, side: usize) -> bool {
        self.strokes[side].age == 0.
    }
    pub fn casting(&self, side: usize, style: Style) -> bool {
        let style = self.effective(style);
        if style.paired() && self.loop_driver.is_some_and(|driver| driver != side) {
            return false;
        }
        let s = &self.strokes[side];
        match style {
            Style::Original => false,
            Style::Flow => s.energy > 0.27,
            _ => s.age < 0.465,
        }
    }
    pub fn settled(&self) -> bool {
        self.joined >= 1. && self.strokes.iter().all(|s| s.age >= 0.62 && s.energy == 0.)
    }
    pub fn distance(&self, side: usize) -> f32 {
        self.strokes[side].travel
    }
    pub fn advance(
        &mut self,
        wires: [&mut Wire; 2],
        anchors: [Vec3; 2],
        dirs: [Vec3; 2],
        held: [bool; 2],
        forward: Vec3,
        dt: f32,
        carry: Vec3,
        reach: f32,
        cfg: Settings,
    ) {
        self.tracked(
            wires, anchors, dirs, held, forward, dt, carry, reach, cfg, anchors,
        )
    }
    pub fn tracked(
        &mut self,
        wires: [&mut Wire; 2],
        anchors: [Vec3; 2],
        dirs: [Vec3; 2],
        held: [bool; 2],
        forward: Vec3,
        dt: f32,
        carry: Vec3,
        reach: f32,
        cfg: Settings,
        wrists: [Vec3; 2],
    ) {
        if !dt.is_finite()
            || !finite(forward)
            || !finite(carry)
            || !reach.is_finite()
            || anchors
                .iter()
                .chain(dirs.iter())
                .chain(wrists.iter())
                .any(|&v| !finite(v))
        {
            *self = Self::NEW;
            for w in wires {
                w.reset();
            }
            return;
        }
        let held = if cfg.both && held != [true, true] {
            [false, false]
        } else {
            held
        };
        let adaptive = cfg.style == Style::Adaptive;
        let old_motion = [wires[0].motion, wires[1].motion];
        let mut cfg = cfg;
        if cfg.style == Style::Shuffle {
            let finished = self.loop_driver.is_none()
                && self
                    .strokes
                    .iter()
                    .all(|s| s.age >= 0.62 && (self.selected != Style::Flow || s.energy == 0.));
            if self.selected == Style::Shuffle || (self.consumed && finished) {
                self.draw();
            }
            cfg.style = self.selected;
        }
        let locked = self.loop_driver;
        if self.drawing {
            self.loop_driver = None;
            self.strokes = [Stroke::NEW; 2];
            for i in 0..2 {
                self.strokes[i].last_wrist = wrists[i];
                self.strokes[i].trail.fill(forward);
                wires[i].motion = ZERO;
                wires[i].deployed = 1.;
                wires[i].valid = true;
            }
            self.joined = 1.;
        }
        for i in 0..2 {
            self.strokes[i].sample(
                wires[i],
                anchors[i],
                unit(dirs[i]),
                forward,
                held[i],
                dt,
                carry,
                cfg,
                self.drawing || locked.is_some(),
                wrists[i],
            );
        }
        self.facing = unit(v3(forward.x, forward.y, 0.));
        self.mid = (anchors[0] + anchors[1]) * 0.5;
        let span = length(anchors[1] - anchors[0]);
        // A symmetric tensioning gesture should leave the line taut. Keep the two
        // arms independent for a single sweep or when the hands move together.
        let opposing = dot(wires[0].motion, wires[1].motion);
        if cfg.join
            && held == [true, true]
            && opposing < -0.005
            && length(wires[0].motion + wires[1].motion)
                < 0.48 * (length(wires[0].motion) + length(wires[1].motion))
        {
            for i in 0..2 {
                if self.strokes[i].age == 0. {
                    self.strokes[i].age = 10.;
                    self.strokes[i].armed = true;
                }
                if cfg.style == Style::Flow {
                    self.strokes[i].energy = 0.;
                    wires[i].swing_tension = 0.;
                }
            }
        }
        if self.started(0) || self.started(1) {
            self.consumed = true;
        }
        let both = cfg.join && held == [true, true] && span < 2.1;
        let h = dt.clamp(0., 0.05);
        self.joined = (self.joined + h * if both { 9. } else { -12. }).clamp(0., 1.);
        let join = ease(self.joined);
        let max_len = reach.clamp(0.2, 5.) * cfg.reach;
        let mut loop_points = [[ZERO; COUNT]; 2];
        // Keep one coherent stroke until recovery, even when both wrists cross.
        // Never swap the direction of a full-length loop on a one-frame speed tie.
        let mut lead = usize::from(wires[1].swing_tension > wires[0].swing_tension);
        if cfg.style.paired() && both {
            if let Some(driver) = locked {
                if self.strokes[driver].age >= 0.62 {
                    self.loop_driver = None;
                } else {
                    lead = driver;
                }
            }
            if self.loop_driver.is_none() {
                let active = self.strokes.map(|s| s.age < 0.62);
                if active[0] || active[1] {
                    lead = usize::from(
                        active[1]
                            && (!active[0] || length(wires[1].motion) > length(wires[0].motion)),
                    );
                    if adaptive && self.started(lead) {
                        let acceleration =
                            length(wires[lead].motion - old_motion[lead]) / h.max(0.001);
                        self.adapt(lead, [wires[0].motion, wires[1].motion], acceleration);
                    }
                    self.loop_driver = Some(lead);
                    self.launch = self.mid;
                }
            }
        } else {
            self.loop_driver = None;
        }
        if adaptive && self.decision.id != 0 {
            cfg.style = self.selected;
        }
        let loop_weight = if cfg.style.paired() {
            join * wires[lead].swing_tension
        } else {
            0.
        };
        if loop_weight > 0. {
            // A single world-space bight. The opposite lateral lobes fold back into one
            // moving apex. Budget both halves together, preserving their common endpoint.
            let stroke = &self.strokes[lead];
            let angle = 1.55 * ease((stroke.age - 0.03) / 0.38) - 0.55
                + 0.38 * ease((stroke.age - 0.36) / 0.26);
            let ray = if cfg.style == Style::Scissors && cfg.centered {
                self.facing
            } else {
                unit(stroke.axis * cos(angle) + stroke.tangent * sin(angle))
            };
            let across = if length(stroke.tangent) < 0.1 {
                unit(anchors[lead] - anchors[1 - lead])
            } else {
                stroke.tangent * cos(angle) - stroke.axis * sin(angle)
            };
            let normal = v3(
                ray.y * across.z - ray.z * across.y,
                ray.z * across.x - ray.x * across.z,
                ray.x * across.y - ray.y * across.x,
            );
            let mut longest = 0.0f32;
            for side in 0..2 {
                let sign = if side == lead { 1. } else { -1. };
                let mut total = 0.;
                for j in 1..COUNT {
                    let u = j as f32 / (COUNT - 1) as f32;
                    let z = sin(core::f32::consts::PI * u);
                    let offset = ray * (u * (1.72 - 0.72 * u))
                        + across * (sign * 0.24 * z - 0.21 * z * (1. - u))
                        + normal * (sign * 0.105 * sin(2. * core::f32::consts::PI * u));
                    loop_points[side][j] = offset;
                    total += length(offset - loop_points[side][j - 1]);
                }
                longest = longest.max(total);
            }
            let scale = (max_len - span * 0.5).max(0.) / longest.max(1.);
            for side in 0..2 {
                let mut arc = [0.; COUNT];
                let mut curve = [ZERO; COUNT];
                for j in 0..COUNT {
                    let u = j as f32 / (COUNT - 1) as f32;
                    curve[j] = mix(anchors[side], anchors[1 - side], 0.5 * u)
                        + loop_points[side][j] * scale;
                    if j > 0 {
                        arc[j] = arc[j - 1] + length(curve[j] - curve[j - 1]);
                    }
                }
                let mut k = 1;
                for j in 0..COUNT {
                    let dist = arc[COUNT - 1] * j as f32 / (COUNT - 1) as f32;
                    while k < COUNT - 1 && arc[k] < dist {
                        k += 1;
                    }
                    loop_points[side][j] = mix(
                        curve[k - 1],
                        curve[k],
                        (dist - arc[k - 1]) / (arc[k] - arc[k - 1]).max(1e-6),
                    );
                }
            }
        }
        let wires_lead_t = wires[lead].swing_tension;
        let idle_join = join * (1. - wires_lead_t);

        for (i, w) in wires.into_iter().enumerate() {
            let a = anchors[i];
            let across = anchors[1 - i] - a;
            let t = w.swing_tension;
            let out = ease(w.deployed);
            let dir = unit(forward * 0.55 + w.last_direction * 0.45);
            let mut cast = a;
            let mut prev = a;

            let ds = max_len / (COUNT - 1) as f32;
            w.point[0] = a;
            // Do not feed stale planes, gravity or prior stroke points into a held span.
            if join == 1. && out == 1. && wires_lead_t == 0. {
                for j in 1..COUNT {
                    w.point[j] = mix(a, anchors[1 - i], 0.5 * j as f32 / (COUNT - 1) as f32);
                }
                w.velocity.fill(ZERO);
                continue;
            }
            for j in 1..COUNT {
                let u = j as f32 / (COUNT - 1) as f32;
                let resting = a + dir * (0.63 * u) + v3(0., 0., -0.44 * u * u);
                let taut = a + across * (0.5 * u);
                cast = cast + self.strokes[i].direction(cfg, u, j) * ds;
                let mut shape = mix(mix(resting, taut, idle_join), cast, t);
                let stroke = &self.strokes[i];
                if stroke.blend && stroke.age < 0.105 && cfg.style != Style::Flow {
                    shape = mix(a + stroke.reprise[j], shape, ease(stroke.age / 0.105));
                }
                if cfg.style.paired() {
                    shape = mix(shape, mix(taut, loop_points[i][j], wires_lead_t), join);
                }
                let mut p = mix(a, shape, out);
                let plane = w.planes[j];
                if wires_lead_t > 0.02
                    && plane.valid
                    && finite(plane.position)
                    && finite(plane.normal)
                    && out > 0.01
                {
                    let n = unit(plane.normal);
                    let delta = p - plane.position;
                    let depth = dot(delta, n);
                    if depth < 0.008 && length(delta - n * depth) < 0.65 {
                        p = p + n * ((0.008 - depth) * ease((wires_lead_t - 0.02) / 0.32));
                    }
                }
                // Bound the path even beside a wall. Do not retain old corrections on retraction.
                let seg = p - prev;
                if length(seg) > ds * out {
                    p = prev + unit(seg) * (ds * out);
                }
                w.velocity[j] = if h > 0.0001 {
                    (p - w.point[j] - carry) * (1. / h)
                } else {
                    ZERO
                };
                w.point[j] = p;
                prev = p;
            }
        }
    }
}
// The archive has disjoint index ranges bound to joints 0..11,12..28,29..45.
// Never span a break with a triangle or estimate a tangent across a gap.
#[derive(Clone, Copy)]
pub struct Strips {
    peak: [Vec3; COUNT],
    captured: bool,
    last: f32,
}
impl Strips {
    pub const NEW: Self = Self {
        peak: [ZERO; COUNT],
        captured: false,
        last: 0.,
    };
    pub fn render(
        &mut self,
        pair: &Pair,
        cfg: Settings,
        side: usize,
        enabled: bool,
        anchor: Vec3,
        pts: &mut [Vec3; COUNT],
    ) -> [f32; COUNT] {
        let mut gain = self.animate(pair, cfg, side, enabled, anchor, pts);
        let fractured = pair.effective(cfg.style) == Style::Fracture
            && enabled
            && pair
                .loop_driver
                .is_some_and(|i| (0.075..0.83).contains(&(pair.strokes[i].age / 0.62)));
        if !fractured {
            for j in [20, 37] {
                let p = mix(pts[j], pts[j + 1], 0.5);
                pts[j] = p;
                pts[j + 1] = p;
                gain[j + 1] = gain[j];
            }
        }
        gain
    }
    fn animate(
        &mut self,
        pair: &Pair,
        cfg: Settings,
        side: usize,
        enabled: bool,
        anchor: Vec3,
        pts: &mut [Vec3; COUNT],
    ) -> [f32; COUNT] {
        let mut gain = [1.; COUNT];
        let old = *pts;
        // Put both cut rings on the same position in continuous poses.
        for (lo, hi, a, b) in [(12, 28, 11., 28.), (29, 45, 28., 45.)] {
            for j in lo..=hi {
                let t = a + (b - a) * ((j - lo) as f32 / 16.);
                let k = (t as usize).min(44);
                pts[j] = mix(old[k], old[k + 1], t - k as f32);
            }
        }
        let style = pair.effective(cfg.style);
        let Some(lead) = pair
            .loop_driver
            .filter(|_| enabled && !pair.drawing && style.paired())
        else {
            self.captured = false;
            return gain;
        };
        let shot = pair.strokes[lead];
        let phase = (shot.age / 0.62).clamp(0., 1.);
        if phase < self.last {
            self.captured = false;
        }
        self.last = phase;
        let free = matches!(
            style,
            Style::Phantom | Style::Guillotine | Style::Afterimage | Style::Fracture
        );
        // Preserve the center of the X in the body frame even on a lateral hand sweep.
        if style == Style::Scissors && cfg.centered {
            let f = pair.facing;
            let right = v3(f.y, -f.x, 0.);
            let up = v3(0., 0., 1.);
            let hand = if side == 0 { -1. } else { 1. };
            let lunge = sin(core::f32::consts::PI * phase);
            let weight = envelope(phase);
            let center = pair.body + f * (0.6 + 2.55 * lunge);
            let extent = 0.46 + 1.06 * lunge;
            let low = center + right * (hand * extent) - up * (0.43 * extent) - f * 0.25;
            let high = center - right * (hand * extent) + up * (0.43 * extent) + f * 0.25;
            let tip = center + up * (0.86 * extent) + f * 0.6;
            for k in 5..COUNT {
                let target = if k <= 11 {
                    mix(anchor, low, (k - 5) as f32 / 6.)
                } else if k <= 28 {
                    mix(low, high, (k - 12) as f32 / 16.)
                } else {
                    let t = (k - 29) as f32 / 16.;
                    mix(high, tip, t) + up * (0.32 * sin(core::f32::consts::PI * t))
                };
                pts[k] = mix(mix(anchor, pair.mid, (k - 5) as f32 / 40.), target, weight);
            }
            pts[12] = pts[11];
            pts[29] = pts[28];
        }
        if !free && !cfg.vanish {
            return gain;
        }
        let connected = *pts;
        let f = unit(v3(shot.axis.x, shot.axis.y, 0.));
        let r = v3(f.y, -f.x, 0.);
        let z = v3(0., 0., 1.);
        let sign = if side == 0 { -1. } else { 1. };
        let travel = if length(shot.tangent) > 0.2 {
            shot.tangent
        } else {
            r * sign
        };
        let sweep = if dot(travel, r) < 0. { -1. } else { 1. };
        let adaptive = cfg.style == Style::Adaptive;
        let slant = if adaptive {
            pair.decision.vector[2].clamp(-0.75, 0.75)
        } else {
            0.
        };
        let mid = pair.mid;
        let origin = pair.launch;
        let pi = core::f32::consts::PI;
        if phase <= 0.51 || !self.captured {
            self.peak = *pts;
            self.captured = true;
        }
        if !free && phase <= 0.51 {
            return gain;
        }
        // Wind the distal shapes down in place, then relight a fresh span from each hand.
        let relight = ease((phase - 0.815) / 0.105);
        let draw = if free {
            ease(phase / 0.14)
        } else {
            ease((phase - 0.51) / 0.19)
        };
        let end = mid + (mid - anchor) * 0.024;
        for j in 5..12 {
            let u = (j - 5) as f32 / 6.;
            // Bend away from the fingers and fan towards the periphery, with a delayed tip.
            let roll = sin(pi * (phase - 0.18 * u));
            let wrist = anchor
                + travel * (0.48 * u * (1. - u) * roll)
                + r * (sign * (0.15 * u + 1.45 * u * u))
                + f * (0.6 * sin(pi * u) - 0.25 * u)
                - z * (0.22 * u + 0.36 * u * u);
            let base = if free { pts[j] } else { self.peak[j] };
            let whip = mix(base, wrist, draw);
            pts[j] = mix(
                whip,
                mix(anchor, end, u * relight),
                ease((phase - 0.53) / 0.115),
            );
            gain[j] = (1. - draw * (0.24 + 0.69 * ease((u - 0.24) / 0.76)))
                * (1. - ease((phase - 0.52) / 0.13))
                + relight
                + 1.05 * ease(1. - (relight - u).abs() * 3.) * sin(pi * relight);
            gain[j] = gain[j].clamp(0.045, 2.18);
        }
        for strip in 0..2 {
            let index = side + 2 * strip;
            let lo = 12 + 17 * strip;
            let n = index as f32;
            let delay = match style {
                Style::Guillotine => 0.064 * n,
                Style::Afterimage => 0.045 * n,
                Style::Phantom => 0.038 * n,
                _ => 0.018 * n,
            };
            let t = (phase - delay * cfg.tempo / 0.62).max(0.);
            let fade = if free {
                ease((t - 0.46) / 0.23).max(ease((phase - 0.54) / 0.105))
            } else {
                ease((phase - 0.515) / 0.125)
            };
            let appear = if free { ease((t - 0.075) / 0.125) } else { 1. };
            let alpha = appear * (1. - fade);
            let weight = match style {
                Style::Afterimage => [1., 0.84, 0.69, 0.55][index],
                Style::Phantom if strip == 1 => 0.78,
                _ => 1.,
            };
            let center = self.peak[lo + 8]
                + if style == Style::Scissors && cfg.centered {
                    pair.facing * (-1.55 * fade)
                } else {
                    (travel * 1.1 + f * 0.35) * ease((phase - 0.51) / 0.36)
                };
            for j in lo..lo + 17 {
                let u = (j - lo) as f32 / 16.;
                let v = u * 2. - 1.;
                let x = v * ease(alpha * 2.5);
                let bow = 1. - x * x;
                let off = match style {
                    Style::Phantom => {
                        let handed = if side == lead { 1. } else { -1. };
                        r * (4.65 * x)
                            + z * (handed * (0.78 * x + 0.76 * bow - 0.32)
                                + 0.13 * n
                                + slant * sweep * x * 1.65)
                            + f * (0.25 + 2.9 * bow + 0.14 * n)
                            + travel * ((t - 0.34) * 3.1)
                    }
                    Style::Guillotine => {
                        let fall = ease((t - 0.08) / 0.54);
                        let rise = cfg.style == Style::Adaptive && pair.decision.vector[2] > 0.;
                        let height = if rise {
                            0.10 + 3.35 * fall
                        } else {
                            3.45 - 3.35 * fall
                        };
                        r * (sweep * ((n - 1.25) * 0.93 + 0.39 * x) + 0.26 * bow)
                            + f * (0.54 + 0.17 * n + 2.05 * bow)
                            + z * (height + x * 2.85 - 0.65).max(-0.85)
                    }
                    Style::Afterimage => {
                        let a = (t - 0.36) * 2.45 + 1.68 * x;
                        r * (sweep * 3.48 * sin(a))
                            + f * (0.22 + 3.35 * cos(a).max(0.))
                            + z * (0.65 * bow + (if adaptive { slant * 2.35 } else { 0.64 }) * x
                                - 0.22
                                + slant * (t - 0.36) * 2.)
                    }
                    Style::Fracture => {
                        let second = j >= lo + 9;
                        let n = n + if second { 4. } else { 0. };
                        let x = if second {
                            (j - lo - 9) as f32 / 3.5 - 1.
                        } else {
                            (j - lo) as f32 / 4. - 1.
                        } * alpha;
                        let bow = 1. - x * x;
                        let angle = n * 2.39 + 0.88 * t;
                        let split = ease((t - 0.16) / 0.45);
                        r * (cos(angle) * (0.55 + split * 1.95) + x * 0.84 * sin(angle))
                            + z * (sin(angle) * (0.38 + 0.5 * split) + x * 0.83 * cos(angle) + 0.35)
                            + f * (1.65 + 0.24 * n + 0.46 * bow)
                            + travel * ((t - 0.35) * 1.95)
                    }
                    _ => ZERO,
                };
                let detached = if free {
                    origin + off
                } else {
                    center + (self.peak[j] - self.peak[lo + 8]) * (1. - fade)
                };
                let mut target = if free && phase < 0.075 {
                    mix(pts[j], pts[lo + 8], ease(phase / 0.075))
                } else {
                    detached
                };
                let mut g = if free && phase < 0.075 {
                    1. - ease(phase / 0.075)
                } else {
                    weight
                        * alpha
                        * if free && style != Style::Fracture {
                            0.09 + 0.91 * ease((1. - v.abs()) / 0.32)
                        } else {
                            1.
                        }
                };
                if phase >= 0.65 && cfg.vanish {
                    target = mix(anchor, end, relight);
                    g = ease((phase - 0.91) / 0.08);
                }
                pts[j] = target;
                gain[j] = g.max(0.045);
            }
        }
        if !cfg.vanish {
            let retract = ease((phase - 0.48) / 0.31);
            for j in 5..COUNT {
                pts[j] = mix(pts[j], connected[j], retract);
                gain[j] += retract * (1. - gain[j]);
            }
            return gain;
        }
        // Unroll the same straight span across all three strips before handing it back.
        if phase >= 0.93 {
            let blend = ease((phase - 0.93) / 0.07);
            for j in 5..COUNT {
                let k = j - if j >= 29 {
                    2
                } else if j >= 12 {
                    1
                } else {
                    0
                };
                pts[j] = mix(pts[j], mix(anchor, end, (k - 5) as f32 / 38.), blend);
            }
        }
        gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const F: Vec3 = v3(0., 1., 0.);
    const HANDS: [Vec3; 2] = [v3(-0.35, 0., 1.2), v3(0.35, 0., 1.2)];
    const STYLES: [Style; 9] = CUSTOM_STYLES;
    struct Sim {
        p: Pair,
        w: [Wire; 2],
        cfg: Settings,
        h: f32,
    }
    impl Sim {
        fn new(style: Style, hz: u32) -> Self {
            Self {
                p: Pair::NEW,
                w: [Wire::ZERO; 2],
                cfg: Settings {
                    style,
                    ..Settings::DEFAULT
                },
                h: 1. / hz as f32,
            }
        }
        fn step(&mut self, a: [Vec3; 2], held: [bool; 2], carry: Vec3) {
            let [l, r] = &mut self.w;
            self.p
                .advance([l, r], a, [F; 2], held, F, self.h, carry, 5., self.cfg);
            for (i, w) in self.w.iter().enumerate() {
                assert_eq!(w.point[0], a[i]);
                for seg in w.point.windows(2) {
                    assert!(finite(seg[1]) && length(seg[1] - seg[0]) <= 5. / 45. + 0.0001);
                }
            }
        }
        fn gap(&self) -> f32 {
            length(self.w[0].point[45] - self.w[1].point[45])
        }
    }
    #[test]
    fn wrist_rotation_and_jitter_do_not_cast() {
        for style in STYLES {
            let mut s = Sim::new(style, 90);
            for i in 0..180 {
                let sign = if i % 2 == 0 { 1. } else { -1. };
                let [l, r] = &mut s.w;
                s.p.tracked(
                    [l, r],
                    HANDS.map(|v| v + F * (sign * 0.08)),
                    [F * sign; 2],
                    [true; 2],
                    F,
                    s.h,
                    ZERO,
                    5.,
                    s.cfg,
                    HANDS.map(|v| v + F * (sign * 0.01)),
                );
                assert!(!s.p.casting(0, style) && !s.p.casting(1, style));
                if i > 40 {
                    assert!(s.p.settled() && s.gap() < 0.00001);
                }
            }
        }
    }
    #[test]
    fn contact_cannot_split_a_returned_span() {
        for style in STYLES {
            for sign in [-1., 1.] {
                let mut s = Sim::new(style, 90);
                let mut cast = false;
                let mut a = HANDS;
                for i in 0..220 {
                    a[1].x = HANDS[1].x + sign * 0.025 * (i as f32 - 36.).clamp(0., 12.);
                    for plane in &mut s.w[0].planes {
                        plane.position = HANDS[0] + F * 0.125;
                        plane.normal = F;
                        plane.valid = true;
                    }
                    s.step(a, [true; 2], ZERO);
                    cast |= s.p.casting(1, style);
                }
                assert!(cast && s.p.settled() && s.gap() < 0.00001);
                for side in 0..2 {
                    for (i, &pt) in s.w[side].point.iter().enumerate() {
                        assert!(
                            length(pt - (a[side] + (a[1 - side] - a[side]) * (i as f32 / 90.)))
                                < 0.0001
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn cross_folds_only_the_rendered_span() {
        assert_eq!(Settings::parse("style=cross").unwrap().style, Style::Cross);
        for hz in [45, 72, 90, 120, 144] {
            let mut s = Sim::new(Style::Cross, hz);
            let mut passes = 0;
            for k in 0..2 * hz {
                let mut a = HANDS;
                a[1].x += (k as f32 * s.h - 0.4).clamp(0., 0.16) * 2.5;
                s.step(a, [true; 2], ZERO);
                for side in 0..2 {
                    let before = s.w[side].point;
                    let mut shown = before;
                    s.p.fold(Style::Cross, side, &mut shown);
                    assert_eq!(shown[0], before[0]);
                    assert_eq!(shown[COUNT - 1], before[COUNT - 1]);
                    if s.p.settled() {
                        assert_eq!(shown, before);
                    }
                    let mut high = 0;
                    let mut count = 0;
                    for v in shown {
                        let z = v.z - 1.2;
                        if z.abs() > 0.45 {
                            let next = if z > 0. { 1 } else { -1 };
                            if high != next {
                                count += 1;
                            }
                            high = next;
                        }
                    }
                    passes = passes.max(count);
                }
            }
            assert!(passes == 2 && s.p.settled());
        }
    }
    #[test]
    fn adaptive_ordinary_swings_cover_the_pool() {
        assert_eq!(
            Settings::parse("style=adaptive").unwrap().style,
            Style::Adaptive
        );
        for (dir, family, expected) in [
            (v3(1., 0., 0.), "horizontal", Style::Horizontal),
            (v3(-0.7, 0., 0.7), "diagonal", Style::Diagonal),
            (v3(0., 0., -1.), "down", Style::Guillotine),
            (F, "forward", Style::Scissors),
        ] {
            let mut p = Pair::NEW;
            let mut count = [0; 9];
            for _ in 0..4000 {
                let last = p.selected;
                p.adapt(1, [ZERO, dir * 1.6], 12.);
                let d = p.decision;
                assert_eq!(family, d.family);
                assert_ne!(last, p.selected);
                let mut edge = 0u32;
                let i = d
                    .weights
                    .iter()
                    .position(|&w| {
                        edge += w as u32;
                        d.roll < edge
                    })
                    .unwrap();
                assert_eq!(CUSTOM_STYLES[i], p.selected);
                count[i] += 1;
            }
            println!("{family} {count:?}");
            for (i, n) in count.iter().enumerate() {
                assert_eq!(*n == 0, CUSTOM_STYLES[i] == Style::Fracture);
            }
            assert_eq!(
                CUSTOM_STYLES[count.iter().enumerate().max_by_key(|(_, n)| *n).unwrap().0],
                expected
            );
        }
    }

    #[test]
    fn adaptive_waits_for_cast_then_latches() {
        for hz in [45, 72, 90, 120, 144] {
            for lead in 0..2 {
                let mut sim = Sim::new(Style::Adaptive, hz);
                let mut choice = None;
                for k in 0..2 * hz {
                    let mut a = HANDS;
                    a[lead].x += (sim.h * k as f32 - 0.4).clamp(0., 0.16) * 2.5;
                    sim.step(a, [true; 2], ZERO);
                    if sim.p.decision.id != 0 {
                        assert_eq!(sim.p.decision.id, 1);
                        assert_eq!(sim.p.decision.lead, lead);
                        assert_eq!(sim.p.decision.family, "horizontal");
                        let current = sim.p.effective(sim.cfg.style);
                        assert_eq!(current, *choice.get_or_insert(current));
                    }
                }
                assert!(choice.is_some() && sim.p.settled());
            }
            let mut sim = Sim::new(Style::Adaptive, hz);
            for k in 0..2 * hz {
                let dx = (sim.h * k as f32 - 0.4).clamp(0., 0.16) * 2.;
                sim.step(
                    [HANDS[0] - v3(dx, 0., 0.), HANDS[1] + v3(dx, 0., 0.)],
                    [true; 2],
                    ZERO,
                );
                assert_eq!(sim.p.decision.id, 0);
            }
        }
    }

    #[test]
    fn shuffle_is_custom_only_and_stable() {
        let mut s = Sim::new(Style::Shuffle, 90);
        s.p.seed_once(48529);
        let mut last = Style::Original;
        for _ in 0..6 {
            let mut seen = [false; 9];
            for _ in 0..9 {
                for _ in 0..150 {
                    s.step(HANDS, [true; 2], ZERO);
                }
                let picked = s.p.effective(Style::Shuffle);
                assert_ne!(picked, last);
                last = picked;
                let k = STYLES.iter().position(|&x| x == picked).unwrap();
                assert!(!seen[k]);
                seen[k] = true;
                let mut fired = false;
                for i in 0..48 {
                    let mut a = HANDS;
                    a[1].x += 0.025 * (i as f32).min(12.);
                    s.step(a, [true; 2], ZERO);
                    assert_eq!(s.p.effective(Style::Shuffle), picked);
                    fired |= s.p.casting(1, Style::Shuffle);
                }
                assert!(fired);
                for _ in 0..14 {
                    s.step(HANDS, [false; 2], ZERO);
                }
            }
        }
    }
    #[test]
    fn left_slot_capture_draw_and_release() {
        assert!(Settings::parse("style=cascade\ndraw=pull").unwrap().pull);
        for hz in [45, 72, 90, 120, 144] {
            let mut pickup = Pickup::NEW;
            let mut sim = Sim::new(Style::Shuffle, hz);
            pickup.update(true, 0.6, 0.65, sim.h);
            assert!(!pickup.latched);
            pickup.update(true, 0.12, 0.16, sim.h);
            assert!(pickup.latched && !pickup.ready);
            assert_eq!(pickup.start(ZERO, F), ZERO);
            for k in 0..hz {
                let x = 0.16 + (k as f32 * sim.h * 2.8).min(0.5);
                pickup.update(true, x, x, sim.h);
                sim.p.drawing = !pickup.ready;
                sim.step([ZERO, v3(x, 0., 0.)], [true; 2], ZERO);
                assert!(sim.gap() < 0.0001 && !sim.p.consumed);
            }
            assert!(pickup.ready && pickup.start(ZERO, F) == F);
            for k in 0..hz / 5 {
                sim.step(
                    [ZERO, v3(0.66, k as f32 * sim.h * 2.6, 0.)],
                    [true; 2],
                    ZERO,
                );
            }
            assert!(sim.p.consumed);
            pickup.update(false, 0.5, 0.6, sim.h);
            assert!(!pickup.latched && !pickup.ready);
        }
    }
    #[test]
    fn three_distinct_shapes_keep_both_endpoints() {
        let mut shapes = [[ZERO; COUNT]; 3];
        for (i, style) in [Style::Scissors, Style::Crescent, Style::Cascade]
            .into_iter()
            .enumerate()
        {
            let mut sim = Sim::new(style, 90);
            for k in 0..180 {
                let mut a = HANDS;
                a[1].x += (k as f32 * sim.h - 0.4).clamp(0., 0.16) * 2.5;
                sim.step(a, [true; 2], ZERO);
                for side in 0..2 {
                    let before = sim.w[side].point;
                    let mut shown = before;
                    sim.p.fold(style, side, &mut shown);
                    assert!(shown.iter().all(|&p| finite(p)));
                    assert_eq!(shown[0], before[0]);
                    assert_eq!(shown[COUNT - 1], before[COUNT - 1]);
                    if sim.p.settled() {
                        assert_eq!(before, shown);
                    }
                    if k == 78 && side == 1 {
                        shapes[i] = shown;
                    }
                }
            }
        }
        for i in 0..3 {
            assert!(length(shapes[i][12] - shapes[(i + 1) % 3][12]) > 0.3);
        }
    }
    #[test]
    fn core_preserves_apparent_diameter() {
        for d in [1.4, 2., 3., 4., 5., 6.] {
            assert!((width(d, 6.4) * 0.0026 / d - 0.00416).abs() < 0.00001);
        }
        assert_eq!(width(0.95, 6.4), 1.);
        assert_eq!(width(15., 6.4), width(6., 6.4));
        assert!(
            !Settings::parse("style=adaptive\nscissors=sweep")
                .unwrap()
                .centered
        );
        assert!(
            Settings::parse("style=adaptive\nscissors=lunge")
                .unwrap()
                .centered
        );
    }
    #[test]
    fn width_is_radial_and_near_field_is_untouched() {
        assert_eq!(width(0.94, 2.2), 1.);
        assert_eq!(width(5., 2.2), 2.2);
        assert_eq!(width(5., 1.), 1.);
        let mut last = 1.;
        for i in 0..501 {
            let w = width(i as f32 * 0.01, 2.2);
            assert!(w >= last && w - last < 0.015);
            assert_eq!(radial(w, F), [w, 1., w]);
            last = w;
        }
    }
    #[test]
    fn retired_and_reference_styles_cannot_be_selected() {
        for name in ["loop", "arc", "snap", "crescent", "orbit", "flow"] {
            assert!(Settings::parse(&format!("style={name}")).is_none());
        }
    }
    #[test]
    fn recovery_finishes_without_a_last_frame_jump() {
        for style in STYLES {
            for hz in [45, 72, 90, 120, 144] {
                let mut s = Sim::new(style, hz);
                let mut last = [ZERO; COUNT];
                let mut returning = false;
                let mut done = false;
                for k in 0..hz * 2 {
                    let mut a = HANDS;
                    a[1].x += (k as f32 * s.h - 0.4).clamp(0., 0.16) * 2.5;
                    s.step(a, [true; 2], ZERO);
                    let mut shown = s.w[1].point;
                    s.p.fold(style, 1, &mut shown);
                    if !s.p.settled() && k as f32 * s.h > 0.63 {
                        returning = true;
                    }
                    if returning && s.p.settled() {
                        let jump = (0..COUNT)
                            .map(|j| length(shown[j] - last[j]))
                            .fold(0f32, f32::max);
                        assert!(jump < 0.08, "{style:?} {hz}Hz {jump}m");
                        done = true;
                        break;
                    }
                    last = shown;
                }
                assert!(done);
            }
        }
    }
    #[test]
    fn disconnected_strips_and_recovery() {
        assert!(!CUSTOM_STYLES.contains(&Style::Cross));
        assert!(!CUSTOM_STYLES.contains(&Style::Original));
        for style in CUSTOM_STYLES {
            for hz in [45, 72, 90, 120, 144] {
                for vanish in [false, true] {
                    let mut sim = Sim::new(style, hz);
                    sim.cfg.vanish = vanish;
                    let mut sections = [Strips::NEW; 2];
                    let mut separated = false;
                    let mut dimmed = false;
                    for k in 0..hz * 2 {
                        let mut a = HANDS;
                        a[1].x += (k as f32 * sim.h - 0.4).clamp(0., 0.16) * 2.5;
                        sim.step(a, [true; 2], ZERO);
                        for side in 0..2 {
                            let mut shown = sim.w[side].point;
                            sim.p.fold(style, side, &mut shown);
                            let g = sections[side]
                                .render(&sim.p, sim.cfg, side, true, a[side], &mut shown);
                            assert!(shown.iter().all(|&x| finite(x)));
                            assert!(g.iter().all(|v| v.is_finite() && *v > 0. && *v < 2.3));
                            let gap = length(shown[12] - shown[11]);
                            if gap > 0.5 && g[16] > 0.3 {
                                separated = true;
                            }
                            if g[30] < 0.15 {
                                dimmed = true;
                            }
                            if sim.p.settled() || k == 2 * hz - 1 {
                                assert!(gap < 0.0001 && length(shown[29] - shown[28]) < 0.0001);
                                assert_eq!(g, [1.; COUNT]);
                            }
                        }
                    }
                    if matches!(
                        style,
                        Style::Phantom | Style::Guillotine | Style::Afterimage | Style::Fracture
                    ) {
                        assert!(separated && dimmed, "{style:?}");
                    } else if style.paired() {
                        assert_eq!(dimmed, vanish);
                    }
                }
            }
        }
    }
    #[test]
    fn lunge_fragments_and_blackout() {
        for style in [Style::Rift, Style::Fracture, Style::Scissors] {
            let mut s = Sim::new(style, 90);
            s.cfg.centered = true;
            let mut strips = [Strips::NEW; 2];
            let mut dark = 0;
            let mut peak = false;
            for k in 0..165 {
                let mut a = HANDS;
                a[1].x += (k as f32 * s.h - 0.4).clamp(0., 0.16) * 2.5;
                s.step(a, [true; 2], ZERO);
                s.p.body = v3(0., 0., 1.2);
                for i in 0..2 {
                    let mut shown = s.w[i].point;
                    s.p.fold(style, i, &mut shown);
                    let gain = strips[i].render(&s.p, s.cfg, i, true, a[i], &mut shown);
                    let phase = s.p.strokes[1].age / 0.62;
                    if phase > 0.3 && phase < 0.49 {
                        peak = true;
                        if style == Style::Scissors {
                            assert!(shown[20].x.abs() < 0.12 && shown[20].y > 2.5);
                        }
                        if style == Style::Fracture {
                            assert!(
                                length(shown[20] - shown[21]) > 0.4
                                    && length(shown[37] - shown[38]) > 0.4
                            );
                        }
                    }
                    if phase > 0.66 && phase < 0.81 {
                        assert!(gain[5..].iter().all(|&x| x < 0.06));
                        dark += 1;
                    }
                }
            }
            assert!(peak && dark >= 14);
        }
    }
    #[test]
    fn config() {
        assert_eq!(
            Settings::parse("style=cross\r\n").unwrap(),
            Settings::DEFAULT
        );
        assert!(Settings::parse("style=oops").is_none());
        assert!(Settings::parse("style=flow\nreach=NaN").is_none());
        let c = Settings::parse("style=cross\nreach=7\ngrips=independent\ntempo=0.1").unwrap();
        assert_eq!((c.both, c.reach, c.tempo), (false, 1., 0.65));
    }
    #[test]
    fn grips() {
        for bits in 0u32..16 {
            let raw = (0..4).fold(0u32, |v, i| v | (((bits >> i) & 1) * 255 << (8 * i)));
            let t = [bits & 4 != 0, bits & 8 != 0];
            assert_eq!(buttons(true, true, true, raw), [t[0] && t[1]; 2]);
            assert_eq!(buttons(false, false, true, raw), [false; 2]);
            assert_eq!(buttons(true, false, true, raw), t);
            assert_eq!(
                buttons(true, false, false, raw),
                [bits & 1 != 0, bits & 2 != 0]
            );
        }
        assert_eq!(buttons(true, true, true, 0x807fffff), [false; 2]);
        assert_eq!(buttons(true, true, true, 0x80800000), [true; 2]);
        assert!(
            !Settings::parse("style=cross\ndeploy=grips")
                .unwrap()
                .triggers
        );
        for style in STYLES {
            let mut s = Sim::new(style, 90);
            for _ in 0..30 {
                s.step(HANDS, [true, false], ZERO);
            }
            assert_eq!(s.w[0].deployed, 0.);
            for _ in 0..30 {
                s.step(HANDS, [true, true], ZERO);
            }
            assert!(s.gap() < 0.0001);
            for _ in 0..12 {
                s.step(HANDS, [false, true], ZERO);
            }
            assert_eq!((s.w[0].deployed, s.w[1].deployed), (0., 0.));
            s.cfg.both = false;
            for _ in 0..30 {
                s.step(HANDS, [true, false], ZERO);
            }
            assert_eq!((s.w[0].deployed, s.w[1].deployed), (1., 0.));
        }
    }
    #[test]
    fn spread_is_a_hold() {
        for style in STYLES {
            let mut s = Sim::new(style, 90);
            for i in 0..90 {
                let x = 0.15 + 0.02 * (i as f32 - 25.).clamp(0., 18.);
                s.step([v3(-x, 0., 1.), v3(x, 0., 1.)], [true, true], ZERO);
                assert!(!s.p.casting(0, style) && !s.p.casting(1, style));
                if i > 20 {
                    assert!(s.gap() < 0.001);
                }
            }
        }
    }
    #[test]
    fn sweeps() {
        for style in STYLES {
            for hz in [45, 60, 72, 80, 90, 120, 144] {
                let mut s = Sim::new(style, hz);
                let mut peak = 0f32;
                let mut after = 0f32;
                let mut last = ZERO;
                let mut arc_width = [0f32; 2];
                let mut active = false;
                for i in 0..hz * 2 {
                    let t = i as f32 * s.h;
                    let mut a = HANDS;
                    a[1].x += (t - 0.4).clamp(0., 0.16) * 2.5;
                    s.step(a, [true, true], ZERO);
                    let tip = s.w[1].point[45];
                    peak = peak.max(length(tip - a[1]));
                    if t > 0.59 && t < 0.73 {
                        after += length(tip - last);
                    }
                    if t > 0.3 {
                        if style.paired() {
                            assert!(s.gap() < 0.0002, "{}", s.gap());
                        }
                        arc_width[0] = arc_width[0].min(tip.x);
                        arc_width[1] = arc_width[1].max(tip.x);
                    }
                    if s.p.casting(1, style) {
                        active = true;
                    }
                    assert!(!s.p.casting(0, style));
                    last = tip;
                }
                println!("{style:?} {hz}Hz peak {peak:.2} m, follow {after:.2} m, x {arc_width:?}");
                assert!(peak > 2.65 && peak <= 5.001 && active && after > 0.12);
                assert!(s.gap() < 0.001 && !s.p.casting(1, style));
            }
        }
    }
    #[test]
    fn carry_and_tracking_reset() {
        for style in STYLES {
            let mut s = Sim::new(style, 72);
            let delta = v3(0.06, 0.04, 0.);
            for i in 0..100 {
                s.step(HANDS.map(|v| v + delta * i as f32), [true, true], delta);
                assert!(!s.p.casting(0, style) && !s.p.casting(1, style));
            }
            s.step(HANDS, [true, true], ZERO);
            assert!(!s.p.casting(0, style));
            s.h = 0.3;
            s.step(HANDS, [true, true], ZERO);
            assert!(!s.p.casting(1, style));
            let [l, r] = &mut s.w;
            s.p.advance(
                [l, r],
                HANDS,
                [F; 2],
                [true, true],
                F,
                f32::NAN,
                ZERO,
                5.,
                s.cfg,
            );
            assert!(!s.w[0].valid && !s.w[1].valid);
        }
    }
}
