//! The loading screen the capture brings up and records (formerly src/Runtimes/OpenXRCapture.cpp's services over
//! OpenXRManager's cvr::loading::Screen): the screen itself is cvr-gpu's (loading_screen.rs), owned here; begun at the
//! boot notice's placement -- its caption and the intro's free-look heading -- or the loading screen's, held when asked,
//! recorded into the capture's list, ended and shut down. The C++ face's state is the heading's: set by the begin that
//! brings the screen up (the placement's heading, none for the loading screen's), kept up by each begin's head.
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

use cvr_gpu::caption::CaptionLine;
use cvr_gpu::loading_screen::{
    cvr_loading_screen_begin, cvr_loading_screen_end, cvr_loading_screen_hold, cvr_loading_screen_new,
    cvr_loading_screen_record, cvr_loading_screen_shutdown, cvr_loading_screen_up, CaptionText, Placement, Screen,
};
use openxr_sys as xr;
use windows::Win32::Foundation::RECT;

/// The screen (made on first use, as the C++ member was made with OpenXRManager).
static SCREEN: AtomicUsize = AtomicUsize::new(0);
/// The screen came up at a placement with a heading (the boot notice's: the intro's free-look heading).
static HEADING: AtomicBool = AtomicBool::new(false);

fn screen() -> *mut Screen {
    let mut s = SCREEN.load(Relaxed);
    if s == 0 {
        let made = cvr_loading_screen_new() as usize;
        s = match SCREEN.compare_exchange(0, made, Relaxed, Relaxed) {
            Ok(_) => made,
            Err(existing) => {
                // SAFETY: the screen just made, not shared.
                unsafe { cvr_gpu::loading_screen::cvr_loading_screen_free(made as *mut Screen) };
                existing
            }
        };
    }
    s as *mut Screen
}

/// The boot notice's caption (cvr::lobby::notice::Word, taken once as the C++ static was): its lines, NUL-terminated.
struct Notice {
    lines: [Vec<u16>; 2],
    rows: [f32; 2],
    size: f32,
    light: f32,
    locale: Vec<u16>,
    right_to_left: bool,
}
// SAFETY: owned text, read only.
unsafe impl Sync for Notice {}
unsafe impl Send for Notice {}

fn notice() -> &'static Notice {
    static NOTICE: OnceLock<Notice> = OnceLock::new();
    NOTICE.get_or_init(|| {
        let mut w = core::mem::MaybeUninit::<crate::notice::Word>::zeroed();
        // SAFETY: the word filled whole; its texts live for the process (notice.rs's own copies).
        unsafe {
            crate::notice::cvr_notice_word(w.as_mut_ptr());
            let w = w.assume_init();
            let text = |p: *const u16, n: u32| -> Vec<u16> {
                let mut v = if p.is_null() { Vec::new() } else { core::slice::from_raw_parts(p, n as usize).to_vec() };
                v.push(0);
                v
            };
            Notice {
                lines: [text(w.lines[0], w.lengths[0]), text(w.lines[1], w.lengths[1])],
                rows: w.rows,
                size: w.size,
                light: w.light,
                locale: text(w.locale, w.locale_length),
                right_to_left: w.right_to_left,
            }
        }
    })
}

/// LOCAL PATCH 30 (game folder _vr_patches\30-loading-cluster-only): what the loading screens show, from
/// config\loading-cluster.ini (missing file or key: the defaults below; enabled = 0: the whole window, as before).
struct ClusterSettings {
    cluster: Option<cvr_gpu::loading_screen::Cluster>,
    distance: f32,
}

/// LOCAL PATCH 32: the port's spinner's colour (linear) and turns a second, from the same file.
static SPINNER_LOOK: std::sync::Mutex<([f32; 3], f32, Option<[f32; 3]>)> = std::sync::Mutex::new(([1.0, 0.13, 0.1], 0.9, None));
/// LOCAL PATCH 39: the port's bar: its border's width and its fill's inset, layout units; and whether this load's
/// settings have it (the spinner on, a bar rectangle given).
static BAR_LOOK: std::sync::Mutex<(f32, f32)> = std::sync::Mutex::new((3.0, 6.0));
static PORT_BAR: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn linear(srgb: f32) -> f32 {
    let c = (srgb / 255.0).clamp(0.0, 1.0);
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// The game's loading layouts (base\gameplay\gui\fullscreen\loading\loading_screen.inkwidget and
/// loading_screens\default_loading) keep the spinner and the bar in `loading_progress`, a 1280x280 canvas 100 px from
/// the right and 60 px from the top of 3840x2160: spinner about x 3628-3728 / y 149-249, bar x 2790-3590 / y 230-250.
const DEFAULT_CROP: [f32; 4] = [2700.0, 100.0, 3780.0, 300.0];
/// LOCAL PATCH 32: the port's spinner where the game's was (its centre, a little larger than its 100 px ring).
const DEFAULT_SPINNER: [f32; 3] = [3678.0, 199.0, 110.0];
/// LOCAL PATCH 39: 800 x 20 bar centred on the default spinner.
const DEFAULT_BAR: [f32; 4] = [2790.0, 189.0, 3590.0, 209.0];

/// The distance of the loading screen being shown (its settings read): None until one begins, again after it ends.
static CLUSTER: std::sync::Mutex<Option<f32>> = std::sync::Mutex::new(None);

fn cluster_settings() -> ClusterSettings {
    let mut enabled = true;
    let mut cluster = cvr_gpu::loading_screen::Cluster {
        crop: DEFAULT_CROP,
        width: 0.9,
        drop: 0.12,
        black_point: 0.06,
        spinner: DEFAULT_SPINNER,
        bar: DEFAULT_BAR,
    };
    let (mut bar_border, mut bar_inset) = (3.0f32, 6.0f32);
    let mut colour = [linear(255.0), linear(97.0), linear(89.0)];
    let mut speed = 0.9f32;
    let mut orbit = false;
    let mut accent = [linear(84.0), linear(235.0), linear(255.0)];
    let mut distance = 3.0f32;
    let path = cvr_host::paths::file(cvr_host::paths::Folder::Config, "loading-cluster.ini");
    if let Ok(text) = std::fs::read_to_string(&path) {
        for line in text.lines() {
            let line = line.split([';', '#']).next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once('=') else { continue };
            let numbers: Vec<f32> =
                value.split([' ', ',', '\t']).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
            let first = numbers.first().copied();
            match (key.trim(), first) {
                ("enabled", Some(v)) => enabled = v != 0.0,
                ("crop", Some(_)) if numbers.len() == 4 && numbers[2] > numbers[0] && numbers[3] > numbers[1] => {
                    cluster.crop = [numbers[0], numbers[1], numbers[2], numbers[3]];
                }
                ("width", Some(v)) if v > 0.0 => cluster.width = v,
                ("drop", Some(v)) => cluster.drop = v,
                ("black_point", Some(v)) => cluster.black_point = v,
                ("distance", Some(v)) if v > 0.1 => distance = v,
                // LOCAL PATCH 32: the port's spinner: centre x y and side in layout units (side 0 = the game's own),
                // its colour 0-255, its turns a second.
                ("spinner", Some(v)) if numbers.len() == 3 => cluster.spinner = [v, numbers[1], numbers[2].max(0.0)],
                ("spinner", Some(v)) if numbers.len() == 1 && v == 0.0 => cluster.spinner[2] = 0.0,
                ("spinner_colour" | "spinner_color", Some(v)) if numbers.len() == 3 => {
                    colour = [linear(v), linear(numbers[1]), linear(numbers[2])];
                }
                ("orbit", Some(v)) => orbit = v == 1.0,
                ("orbit_colour" | "orbit_color", Some(v)) if numbers.len() == 3 && numbers.iter().all(|n| n.is_finite()) => {
                    accent = [linear(v), linear(numbers[1]), linear(numbers[2])];
                }
                ("spinner_speed", Some(v)) => speed = v,
                // LOCAL PATCH 39: the port's bar: its rectangle in layout units (bar = 0: the game's painted bar),
                // its border's width and its fill's inset, layout units.
                ("bar", Some(v)) if numbers.len() == 4 && numbers[2] > v && numbers[3] > numbers[1] => {
                    cluster.bar = [v, numbers[1], numbers[2], numbers[3]];
                }
                ("bar", Some(v)) if numbers.len() == 1 && v == 0.0 => cluster.bar = [0.0; 4],
                ("bar_border", Some(v)) if v >= 0.0 => bar_border = v,
                ("bar_inset", Some(v)) if v >= 0.0 => bar_inset = v,
                _ => {}
            }
        }
    }
    cvr_host::log!(
        "[loading-screen] patch 30: {} crop ({:.0}, {:.0})-({:.0}, {:.0}), {:.2} m wide at {:.2} m, {:.2} m low, black point {:.2}\n",
        if enabled { "spinner and bar only," } else { "off (whole window)," },
        cluster.crop[0] as f64,
        cluster.crop[1] as f64,
        cluster.crop[2] as f64,
        cluster.crop[3] as f64,
        cluster.width as f64,
        distance as f64,
        cluster.drop as f64,
        cluster.black_point as f64
    );
    cvr_host::log!(
        "[loading-screen] patch 32: {}\n",
        if enabled && cluster.spinner[2] > 0.0 {
            format!(
                "the port's spinner at ({:.0}, {:.0}), side {:.0}, {:.2} turns/s",
                cluster.spinner[0], cluster.spinner[1], cluster.spinner[2], speed
            )
        } else {
            "the game's own spinner".to_string()
        }
    );
    let orbit = orbit && enabled && cluster.spinner[2] > 0.0 && cluster.bar[2] > cluster.bar[0];
    if orbit {
        cluster.spinner[0] = (cluster.crop[0] + cluster.crop[2]) * 0.5;
        cluster.spinner[1] = (cluster.crop[1] + cluster.crop[3]) * 0.5;
    }
    *SPINNER_LOOK.lock().unwrap_or_else(|e| e.into_inner()) = (colour, speed, orbit.then_some(accent));
    *BAR_LOOK.lock().unwrap_or_else(|e| e.into_inner()) = (bar_border, bar_inset);
    let port_bar = enabled && cluster.spinner[2] > 0.0 && cluster.bar[2] > cluster.bar[0];
    PORT_BAR.store(port_bar, core::sync::atomic::Ordering::Relaxed);
    cvr_host::log!(
        "[loading-screen] patch 39: {}\n",
        if orbit {
            "Orbit: centred spinner and progress arc".to_string()
        } else if port_bar {
            format!(
                "the port's bar at ({:.0}, {:.0})-({:.0}, {:.0}), border {:.1}, inset {:.1}, from the first frame",
                cluster.bar[0], cluster.bar[1], cluster.bar[2], cluster.bar[3], bar_border, bar_inset
            )
        } else {
            "the game's painted bar".to_string()
        }
    );
    ClusterSettings { cluster: enabled.then_some(cluster), distance: if enabled { distance } else { 3.0 } }
}

/// The screen ended (the capture no longer shows it).
pub(crate) fn end() {
    // LOCAL PATCH 30: the next loading screen reads its settings again.
    *CLUSTER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // LOCAL PATCH 32: the port's spinner goes with it.
    cvr_xr::loading_spinner::set_target(None);
    // LOCAL PATCH 39: and this load's progress.
    cvr_xr::loading_spinner::clear_progress();
    // SAFETY: the screen of ours.
    unsafe { cvr_loading_screen_end(screen()) };
}

/// The screen begun at the boot notice's placement (`notice`, at the notice's `opacity`) or the loading screen's (fully
/// shown), and held when asked.
///
/// # Safety
/// `head` is the capture's head pose.
pub(crate) unsafe fn begin(notice_shown: bool, opacity: f32, hold: bool, head: *const xr::Posef) {
    let s = screen();
    // SAFETY: the screen of ours; the caller's pose.
    unsafe {
        let state = if notice_shown {
            // cvr::lobby::intro: kNoticeDistance 3.4 m, kNoticeWidth 2.3 m * 2580 / 1980; up over 0.8 s.
            let at = Placement {
                distance: 3.4,
                height: 0.0,
                width: 2.3f32 * 2580.0f32 / 1980.0f32,
                fade_in: 0.8,
                has_caption: true,
                has_heading: true,
            };
            // The caption's text is offered only while the screen is not up.
            if cvr_loading_screen_up(s) {
                cvr_loading_screen_begin(s, head.cast(), &at, core::ptr::null(), opacity)
            } else {
                let n = notice();
                let lines = [
                    CaptionLine { text: n.lines[0].as_ptr(), length: (n.lines[0].len() - 1) as u32, row: n.rows[0] },
                    CaptionLine { text: n.lines[1].as_ptr(), length: (n.lines[1].len() - 1) as u32, row: n.rows[1] },
                ];
                let caption = CaptionText {
                    lines: lines.as_ptr(),
                    count: 2,
                    size: n.size,
                    light: n.light,
                    locale: n.locale.as_ptr(),
                    right_to_left: n.right_to_left,
                };
                cvr_loading_screen_begin(s, head.cast(), &at, &caption, opacity)
            }
        } else {
            // LOCAL PATCH 30: the cluster settings read again as each loading screen comes up (edit, then load).
            let distance = {
                let mut current = CLUSTER.lock().unwrap_or_else(|e| e.into_inner());
                if current.is_none() {
                    let c = cluster_settings();
                    (*s).set_cluster(c.cluster);
                    *current = Some(c.distance);
                }
                current.unwrap_or(3.0)
            };
            // cvr::loading::kLoadingScreen: 3 m out, 1.8 m tall, up over 0.4 s; no caption, no heading. Fully shown, as
            // Screen::Begin's default had it: `opacity` is the boot notice's fade, 0 whenever the notice is not up -- given
            // to the loading screen it drew the held picture at nothing, and a save's load was black in the headset.
            let at = Placement { distance, height: 1.8, width: 0.0, fade_in: 0.4, has_caption: false, has_heading: false };
            cvr_loading_screen_begin(s, head.cast(), &at, core::ptr::null(), 1.0)
        };
        if state & 2 != 0 {
            HEADING.store(notice_shown, Relaxed);
        }
        if state & 1 != 0 && HEADING.load(Relaxed) {
            crate::lobby_intro::cvr_intro_heading_update(head);
        }
        if hold {
            cvr_loading_screen_hold(s);
        }
    }
}

/// The screen recorded into the capture's list over `target` (its view and rectangle) at the eye's pose and field of
/// view, from the window texture's `uv` at `aspect`; at the heading's orientation when the screen keeps one.
///
/// # Safety
/// The capture's list, resources and descriptions.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn record(
    list: *mut c_void,
    target: *mut c_void,
    view: i32,
    rect: *const RECT,
    pose: *const xr::Posef,
    fov: *const xr::Fovf,
    window: *mut c_void,
    window_view: i32,
    uv: *const f32,
    aspect: f32,
) -> bool {
    let heading = HEADING.load(Relaxed);
    let mut orientation = xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };
    // SAFETY: the intro's heading (Rust's), read into a local.
    let valid = heading && unsafe { crate::lobby_intro::cvr_intro_heading(core::ptr::null_mut()) };
    if valid {
        // SAFETY: as above.
        unsafe { crate::lobby_intro::cvr_intro_heading(&mut orientation) };
    }
    // SAFETY: the submit state's device (InitGraphics'); the caller's arguments.
    unsafe {
        let device = *(*cvr_xr::submit_state::cvr_xr_submit_shared()).device.get();
        // Patch 45: choose one renderer for the whole load, including the first frame.
        let port_bar = PORT_BAR.load(core::sync::atomic::Ordering::Relaxed);
        (*screen()).set_hide_picture(port_bar);
        let drawn = cvr_loading_screen_record(
            screen(),
            device,
            list,
            target,
            view,
            rect.cast(),
            pose.cast(),
            fov.cast(),
            window,
            window_view,
            uv.cast(),
            aspect,
            if heading { (&raw const orientation).cast() } else { core::ptr::null() },
            valid,
        );
        // LOCAL PATCH 32: where the port's spinner hangs now, for the XR thread to turn it there.
        let xr_pose = |at: &cvr_gpu::space_quad::Pose| xr::Posef {
            orientation: xr::Quaternionf { x: at.orientation.x, y: at.orientation.y, z: at.orientation.z, w: at.orientation.w },
            position: xr::Vector3f { x: at.position.x, y: at.position.y, z: at.position.z },
        };
        let bar = if port_bar {
            (*screen()).bar_at().map(|(at, width, height, metres)| {
                let (border, inset) = *BAR_LOOK.lock().unwrap_or_else(|e| e.into_inner());
                cvr_xr::loading_spinner::Bar { pose: xr_pose(&at), width, height, inset: inset * metres, border: border * metres }
            })
        } else {
            None
        };
        let target = (*screen()).spinner_at().map(|(at, side)| {
            let (colour, speed, orbit) = *SPINNER_LOOK.lock().unwrap_or_else(|e| e.into_inner());
            cvr_xr::loading_spinner::Target { pose: xr_pose(&at), size: side, colour, speed, orbit, bar }
        });
        cvr_xr::loading_spinner::set_target(target);
        drawn
    }
}

/// The screen's GPU objects released (OpenXRManager::Shutdown).
pub(crate) fn shutdown() {
    // SAFETY: the screen of ours.
    unsafe { cvr_loading_screen_shutdown(screen()) };
    cvr_xr::loading_spinner::set_target(None);
}
