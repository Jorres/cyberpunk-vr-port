//! [local patch 21] World UI (street name signs, device screens) sharp at VR distances.
//!
//! In-world UI is rendered into a shared atlas; each texture gets a square slot of 1/64, 1/32, 1/16, 1/8, 1/4 or the
//! whole atlas, picked from its "coverage": visible projected area / (view width * view height). In VR the view the
//! engine measures against is the port's combined 6128x3080 view at ~111 degrees vertical, so the same sign at the same
//! distance gets ~10x less coverage than in flat (51 degrees, 16:9) and sits in a 1/64 slot (a few dozen pixels for a
//! whole sign) until the player is almost under it. Measured live 2026-12-13 (Tools\wuiprobe\WuiWalk.py).
//!
//! Two coverage routines (exe 2.5 / 3.0.5813403):
//! - street signs, exe+0x608508: `divss xmm1,xmm0; movss [rbx+58h],xmm1` at +0x6085F9 (no screenAreaMultiplier at all,
//!   which is why scaling that field from script changed nothing);
//! - generic world widgets, exe+0x606DBC: `mulss xmm4,xmm6 (screenAreaMultiplier); comiss xmm4,xmm3` at +0x606EBE,
//!   followed by the engine's own clamp to [0, 1].
//! Both get the result multiplied by SCALE. SCALE = 1 is the engine's behaviour. Live: config\world_ui_sharp.ini,
//! `scale=<number>`, re-read every second.
use core::sync::atomic::{AtomicBool, Ordering};
use cvr_engine::code::{image_base, read_bytes};
use cvr_engine::trampoline::{allocate, patch_jump, Code};

/// The multiplier the stubs read (address baked into them at install: never move or copy it).
#[no_mangle]
pub static mut CVR_WorldUiCoverageScale: f32 = 10.0;
const DEFAULT_SCALE: f32 = 10.0;
/// [patch 21c] Tapered scale: coverage = min(coverage * SCALE, max(coverage, CAP)). CAP is a fraction of the view
/// (the ini takes percent, like the atlas thresholds 50.57 / 12.64 / 3.1605 / 0.79 / ...). Far signs get the full
/// boost; the boost alone never lifts a widget past CAP, so the few big slots stay for widgets that really fill the
/// view. f32::MAX = off (min/max then reduce to coverage * SCALE).
#[no_mangle]
pub static mut CVR_WorldUiCoverageCap: f32 = f32::MAX;
/// [patch 21d] Device screens (computers, terminals, vending machines: the generic routine) get their own scale and
/// cap, so they can have priority over street signs. You read them up close; a capped computer at arm's length was mush.
#[no_mangle]
pub static mut CVR_WorldUiScreenScale: f32 = 20.0;
const DEFAULT_SCREEN_SCALE: f32 = 20.0;
#[no_mangle]
pub static mut CVR_WorldUiScreenCap: f32 = f32::MAX;
static STARTED: AtomicBool = AtomicBool::new(false);

struct Site {
    name: &'static str,
    /// where the jump goes
    rva: usize,
    /// bytes checked from `check_rva` (the patched ones and the context before them)
    check_rva: usize,
    check: &'static [u8],
    /// bytes replaced at `rva`
    replace: usize,
}

const STREET: Site = Site {
    name: "street signs",
    rva: 0x6085F9,
    check_rva: 0x6085EF,
    // movss xmm0,[rdi+10h]; mulss xmm0,[rdi+14h]; divss xmm1,xmm0; movss [rbx+58h],xmm1
    check: b"\xF3\x0F\x10\x47\x10\xF3\x0F\x59\x47\x14\xF3\x0F\x5E\xC8\xF3\x0F\x11\x4B\x58",
    replace: 9,
};
const GENERIC: Site = Site {
    name: "world widgets",
    rva: 0x606EBE,
    check_rva: 0x606EB0,
    // movss xmm0,[rdi+14h]; mulss xmm0,[rdi+10h]; divss xmm4,xmm0; mulss xmm4,xmm6; comiss xmm4,xmm3
    check: b"\xF3\x0F\x10\x47\x14\xF3\x0F\x59\x47\x10\xF3\x0F\x5E\xE0\xF3\x0F\x59\xE6\x0F\x2F\xE3",
    replace: 7,
};

fn matches(site: &Site) -> bool {
    let mut got = vec![0u8; site.check.len()];
    read_bytes(image_base() + site.check_rva, &mut got) && got == site.check
}

/// xmmN = min(xmmN * SCALE, max(xmmN, CAP)), with xmm2 as scratch saved on the stack. No flags touched (lea, not
/// sub/add, for rsp), no other register changed. `n` = 1 (street signs) or 4 (world widgets).
fn emit_scale(c: &mut Code, n: u8, scale: *const f32, cap: *const f32) {
    c.bytes(&[0x50]); // push rax
    c.bytes(&[0x48, 0x8D, 0x64, 0x24, 0xF0]); // lea rsp,[rsp-10h]
    c.bytes(&[0xF3, 0x0F, 0x7F, 0x14, 0x24]); // movdqu [rsp],xmm2
    c.mov_rax(cap as u64);
    c.bytes(&[0xF3, 0x0F, 0x10, 0x10]); // movss xmm2,[rax]          cap
    c.bytes(&[0xF3, 0x0F, 0x5F, 0xD0 | n]); // maxss xmm2,xmmN       max(cap, coverage)
    c.mov_rax(scale as u64);
    c.bytes(&[0xF3, 0x0F, 0x59, n << 3]); // mulss xmmN,[rax]       coverage * scale
    c.bytes(&[0xF3, 0x0F, 0x5D, 0xC2 | (n << 3)]); // minss xmmN,xmm2
    c.bytes(&[0xF3, 0x0F, 0x6F, 0x14, 0x24]); // movdqu xmm2,[rsp]
    c.bytes(&[0x48, 0x8D, 0x64, 0x24, 0x10]); // lea rsp,[rsp+10h]
    c.bytes(&[0x58]); // pop rax
}

unsafe fn install_site(site: &Site) -> bool {
    if !matches(site) {
        super::env::log(&format!("WorldUiSharp: {} site does not match (different game build?); not patched\n", site.name));
        return false;
    }
    let at = image_base() + site.rva;
    let Some(stub) = allocate(at, 128) else {
        super::env::log("WorldUiSharp: no trampoline memory\n");
        return false;
    };
    let mut c = Code::new(stub);
    if site.rva == STREET.rva {
        c.bytes(&[0xF3, 0x0F, 0x5E, 0xC8]); // divss xmm1,xmm0
        emit_scale(&mut c, 1, &raw const CVR_WorldUiCoverageScale, &raw const CVR_WorldUiCoverageCap); // xmm1
        c.bytes(&[0xF3, 0x0F, 0x11, 0x4B, 0x58]); // movss [rbx+58h],xmm1
    } else {
        c.bytes(&[0xF3, 0x0F, 0x59, 0xE6]); // mulss xmm4,xmm6
        emit_scale(&mut c, 4, &raw const CVR_WorldUiScreenScale, &raw const CVR_WorldUiScreenCap); // xmm4
        c.bytes(&[0x0F, 0x2F, 0xE3]); // comiss xmm4,xmm3 (the flags the native jb reads)
    }
    c.jmp(at + site.replace);
    // SAFETY: fresh arena memory; the site matched byte for byte and the stub reproduces the replaced instructions.
    unsafe {
        c.commit();
        patch_jump(at, site.replace, stub);
    }
    true
}

fn config_path() -> std::path::PathBuf {
    cvr_host::paths::file(cvr_host::paths::Folder::Config, "world_ui_sharp.ini")
}

fn read_key(key: &str) -> Option<f32> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix(key).map(|r| r.trim_start()).and_then(|r| r.strip_prefix('=')) {
            if let Ok(x) = v.trim().parse::<f32>() {
                if x.is_finite() {
                    return Some(x);
                }
            }
        }
    }
    None
}
/// percent in the ini; 0 or missing = off
fn read_cap(key: &str) -> f32 {
    match read_key(key) {
        Some(x) if x > 0.0 => (x / 100.0).clamp(1e-6, 1e6),
        _ => f32::MAX,
    }
}
/// SAFETY: `p` is one of the CVR_WorldUi* statics; a plain aligned f32 store the stubs read with one instruction.
unsafe fn store(p: *mut f32, x: f32) {
    unsafe { core::ptr::write_volatile(p, x) };
}
/// One live setting: ini key, the static the stubs read, how to parse it, how to log it.
struct Setting {
    key: &'static str,
    at: *mut f32,
    read: fn(&'static str) -> f32,
    last: f32,
}
fn read_scale_key(key: &'static str) -> f32 {
    let d = if key == "scale" { DEFAULT_SCALE } else { DEFAULT_SCREEN_SCALE };
    read_key(key).map_or(d, |x| x.clamp(0.1, 1000.0))
}
fn settings() -> [Setting; 4] {
    [
        Setting { key: "scale", at: &raw mut CVR_WorldUiCoverageScale, read: read_scale_key, last: f32::NAN },
        Setting { key: "cap", at: &raw mut CVR_WorldUiCoverageCap, read: read_cap, last: f32::NAN },
        Setting { key: "screen_scale", at: &raw mut CVR_WorldUiScreenScale, read: read_scale_key, last: f32::NAN },
        Setting { key: "screen_cap", at: &raw mut CVR_WorldUiScreenCap, read: read_cap, last: f32::NAN },
    ]
}
fn apply(all: &mut [Setting], log: bool) {
    for s in all.iter_mut() {
        let v = (s.read)(s.key);
        if v != s.last {
            // SAFETY: s.at is one of the statics above.
            unsafe { store(s.at, v) };
            if log {
                let shown = if v == f32::MAX {
                    "off".to_string()
                } else if s.key.ends_with("cap") {
                    format!("{}%", v * 100.0)
                } else {
                    v.to_string()
                };
                super::env::log(&format!("WorldUiSharp: {} = {shown}\n", s.key));
            }
            s.last = v;
        }
    }
}

fn watch_config() {
    let path = config_path();
    if !path.exists() {
        let _ = std::fs::write(
            &path,
            format!(
                "; [local patch 21] World UI sharpness in VR (street signs, device screens).\n\
                 ; Multiplies the on-screen coverage the engine uses to size their texture. 1 = engine default,\n\
                 ; ~10 = about what flat shows at the same distance (FOV 80). Read live, every second.\n\
                 scale={DEFAULT_SCALE}\n\
                 ; Tapered scale (patch 21c), percent of the view: the boost alone never lifts a widget past this.\n\
                 ; 3.16 = just under the 3rd-biggest slot size, so the 7 biggest slots go only to widgets that\n\
                 ; really cover that much. 0 = off (plain scale).\n\
                 cap=3.16\n\
                 ; Device screens (computers, terminals, vending machines) have their own pair (patch 21d):\n\
                 screen_scale={DEFAULT_SCREEN_SCALE}\n\
                 screen_cap=0\n"
            ),
        );
    }
    let mut all = settings();
    loop {
        apply(&mut all, true);
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[no_mangle]
pub unsafe extern "C" fn cvr_hook_world_ui_sharp_install() -> bool {
    if STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    apply(&mut settings(), false);
    // SAFETY: boot stage, before the world UI runs; each site is verified before it is touched.
    let a = unsafe { install_site(&STREET) };
    let b = unsafe { install_site(&GENERIC) };
    let yn = |x: bool| if x { "patched" } else { "NOT patched" };
    super::env::log(&format!("WorldUiSharp: street signs {}, world widgets {}\n", yn(a), yn(b)));
    let _ = std::thread::Builder::new().name("cvr-world-ui-sharp".into()).spawn(watch_config);
    a || b
}
