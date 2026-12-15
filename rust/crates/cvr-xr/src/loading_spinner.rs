//! LOCAL PATCH 32 (game folder _vr_patches\32-loading-spinner-smooth): THE LOADING SCREEN'S SPINNER, TURNED BY THE XR
//! THREAD. The game animates its own loading spinner in ink, so it moves only when the stalled game presents a frame,
//! and the headset sees it jump. Here the spinner is a quad layer of its own: a ring drawn once (CPU, uploaded into a
//! swapchain of its own), placed where the loading screen's cluster (patch 30, cvr-gpu loading_screen.rs) says, and
//! turned about its own normal at every display cycle -- the frames the game presented (xr_cycle_end) and the held
//! frames sent again while it stalls (resubmit.rs) alike. Turning a quad is only its pose: no drawing per cycle.
//!
//! LOCAL PATCH 39 (_vr_patches\39-loading-bar-locked): the progress bar too. Painted into the eye images it was
//! reprojected with the held frame while the ring was placed by the compositor, so the two slid apart when the head
//! moved during a stall. Now the bar is quads of this module as well -- a fill and four border edges cut from solid
//! blocks of the same swapchain -- placed in the same frame, its fill from the game's own progress (the script's
//! LoadingScreenProgressBarController.SetProgress -> VRLoadingProgress -> set_progress), eased between the game's
//! steps. The outline appears with the ring even before the first script callback.
//!
//! Threads: the capture thread sets the target (where, how big, which colour, how fast) or clears it when the loading
//! screen ends; the XR frame thread owns the swapchain and the layer (the layer is static: the held frame's record
//! keeps a pointer to it).
#![cfg_attr(test, allow(dead_code, unused_imports))]
use core::ffi::c_void;
use std::sync::Mutex;

use cvr_host::log;
use openxr_sys as xr;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_UPLOAD, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RANGE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_SUBRESOURCE_FOOTPRINT,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use xr::Handle as _;

use crate::swapchains::transition;

#[cfg(not(test))]
extern "system" {
    fn xrEnumerateSwapchainFormats(session: xr::Session, capacity: u32, count: *mut u32, formats: *mut i64) -> xr::Result;
    fn xrCreateSwapchain(session: xr::Session, info: *const xr::SwapchainCreateInfo, swapchain: *mut xr::Swapchain) -> xr::Result;
    fn xrEnumerateSwapchainImages(
        swapchain: xr::Swapchain,
        capacity: u32,
        count: *mut u32,
        images: *mut xr::SwapchainImageBaseHeader,
    ) -> xr::Result;
    fn xrAcquireSwapchainImage(swapchain: xr::Swapchain, info: *const xr::SwapchainImageAcquireInfo, index: *mut u32) -> xr::Result;
    fn xrWaitSwapchainImage(swapchain: xr::Swapchain, info: *const xr::SwapchainImageWaitInfo) -> xr::Result;
    fn xrReleaseSwapchainImage(swapchain: xr::Swapchain, info: *const xr::SwapchainImageReleaseInfo) -> xr::Result;
}

const R8G8B8A8_UNORM_SRGB: i64 = 29;
/// The ring's picture, square.
const SIZE: u32 = 256;
/// LOCAL PATCH 39: the swapchain: the ring at the left, the bar's solid blocks to its right.
// Six cells at the top left hold the comet and legacy bar. The rest store
// progress at 1% intervals so even a held frame needs only a new sub-image.
const CELL: u32 = 128;
const COLS: u32 = 10;
const ATLAS_W: u32 = CELL * COLS;
const ATLAS_H: u32 = CELL * 12;

fn orbit_rect(percent: u32) -> xr::Rect2Di {
    let slot = 13 + percent.min(WAITING);
    xr::Rect2Di {
        offset: xr::Offset2Di {
            x: ((slot % COLS) * CELL) as i32,
            y: ((slot / COLS) * CELL) as i32,
        },
        extent: xr::Extent2Di { width: CELL as i32, height: CELL as i32 },
    }
}
/// The blocks the bar's quads sample (well inside each block, so filtering never reaches its edge): the fill and the
/// border, each as (x, y) of a 16 x 16 rect in a 32 x 32 block of one premultiplied colour.
const FILL_RECT: (i32, i32) = (280, 24);
const BORDER_RECT: (i32, i32) = (328, 24);
const FILL_ALPHA: f32 = 0.8;
const BORDER_ALPHA: f32 = 0.6;

/// Where the spinner hangs and how it looks (set by the capture thread).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    /// Its centre and the loading screen's orientation (facing the player), in the local space.
    pub pose: xr::Posef,
    /// Its side, metres.
    pub size: f32,
    /// Linear 0..1 colour.
    pub colour: [f32; 3],
    /// Turns a second (clockwise as seen).
    pub speed: f32,
    /// Linear RGB of the outer progress arc. None preserves the horizontal bar.
    pub orbit: Option<[f32; 3]>,
    /// LOCAL PATCH 39: the progress bar, when the port draws it.
    pub bar: Option<Bar>,
}

/// LOCAL PATCH 39: the progress bar's frame: its centre and orientation (the loading screen's), its outer size, the
/// fill's inset and the border's width, metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub pose: xr::Posef,
    pub width: f32,
    pub height: f32,
    pub inset: f32,
    pub border: f32,
}

/// LOCAL PATCH 39: the loading screen's progress, 0..1, as the game's script last set it (bits of an f32; negative:
/// none yet in this load).
static PROGRESS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0xBF80_0000); // -1.0

/// The game's script (any thread): the loading screen's progress.
pub fn set_progress(progress: f32) {
    let p = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
    let old = PROGRESS.swap(p.to_bits(), core::sync::atomic::Ordering::Relaxed);
    if f32::from_bits(old) < 0.0 {
        log!("[loading-spinner] the game's progress arrives ({:.2})\n", p as f64);
    }
}

/// The loading screen ended: the next one starts with no progress (empty outline).
pub fn clear_progress() {
    PROGRESS.store((-1.0f32).to_bits(), core::sync::atomic::Ordering::Relaxed);
}

/// The progress the game gave in this load, if any.
pub fn progress() -> Option<f32> {
    let p = f32::from_bits(PROGRESS.load(core::sync::atomic::Ordering::Relaxed));
    (p >= 0.0).then_some(p)
}

static TARGET: Mutex<Option<Target>> = Mutex::new(None);

/// The capture thread: the spinner to show (None: none; the next cycles drop it).
pub fn set_target(target: Option<Target>) {
    let mut t = TARGET.lock().unwrap_or_else(|e| e.into_inner());
    if t.is_none() != target.is_none() {
        log!("[loading-spinner] {}\n", if target.is_some() { "shown (patch 32)" } else { "hidden" });
    }
    *t = target;
}

fn target() -> Option<Target> {
    *TARGET.lock().unwrap_or_else(|e| e.into_inner())
}

/// The XR thread's swapchain and copy objects.
struct Ring {
    session: xr::Session,
    swapchain: xr::Swapchain,
    colour: [f32; 3],
    orbit: Option<[f32; 3]>,
    published: bool,
    failed: bool,
    /// An image acquired and not yet released (its wait timed out): the next try waits for it again.
    acquired: Option<u32>,
    // Kept alive until the copy has run (a second at most: the ring is drawn once per colour).
    allocator: Option<ID3D12CommandAllocator>,
    list: Option<ID3D12GraphicsCommandList>,
    upload: Option<ID3D12Resource>,
    fence: Option<ID3D12Fence>,
    fence_value: u64,
}
// SAFETY: touched by the XR frame thread only (under the mutex).
unsafe impl Send for Ring {}

static RING: Mutex<Ring> = Mutex::new(Ring {
    session: xr::Session::NULL,
    swapchain: xr::Swapchain::NULL,
    colour: [-1.0; 3],
    orbit: None,
    published: false,
    failed: false,
    acquired: None,
    allocator: None,
    list: None,
    upload: None,
    fence: None,
    fence_value: 0,
});

/// The quads the frames name: static, so a held frame's record can point at them and see each cycle's update.
/// 0 the ring, 1 the bar's fill, 2-5 its border (top, bottom, left, right). XR frame thread only.
const QUADS: usize = 6;
const EMPTY_QUAD: xr::CompositionLayerQuad = xr::CompositionLayerQuad {
    ty: xr::StructureType::COMPOSITION_LAYER_QUAD,
    next: core::ptr::null(),
    layer_flags: xr::CompositionLayerFlags::EMPTY,
    space: xr::Space::NULL,
    eye_visibility: xr::EyeVisibility::BOTH,
    sub_image: xr::SwapchainSubImage {
        swapchain: xr::Swapchain::NULL,
        image_rect: xr::Rect2Di { offset: xr::Offset2Di { x: 0, y: 0 }, extent: xr::Extent2Di { width: 0, height: 0 } },
        image_array_index: 0,
    },
    pose: xr::Posef {
        orientation: xr::Quaternionf { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
        position: xr::Vector3f { x: 0.0, y: 0.0, z: 0.0 },
    },
    size: xr::Extent2Df { width: 0.0, height: 0.0 },
};
static mut LAYERS: [xr::CompositionLayerQuad; QUADS] = [EMPTY_QUAD; QUADS];
/// Which of LAYERS this cycle shows.
static mut ACTIVE: [bool; QUADS] = [false; QUADS];
/// The fill as shown (eased towards the game's progress) and the display time it was last stepped at.
static mut SHOWN: f32 = 0.0;
static mut SHOWN_AT: i64 = 0;

fn quad_ptr(i: usize) -> *const xr::CompositionLayerBaseHeader {
    // SAFETY: only the address is taken.
    unsafe { (&raw const LAYERS[i]).cast() }
}

fn ours(layer: *const xr::CompositionLayerBaseHeader) -> bool {
    (0..QUADS).any(|i| quad_ptr(i) == layer)
}

fn srgb(linear: f32) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0 + 0.5) as u8
}

/// The ring: a comet arc -- a bright head at the top fading round the circle behind it (counter-clockwise, so a
/// clockwise turn leads with the head) -- with a soft glow, premultiplied, sRGB-encoded RGBA.
pub fn draw_ring(colour: [f32; 3]) -> Vec<u32> {
    let n = SIZE as usize;
    let mut pixels = vec![0u32; n * n];
    let centre = (SIZE as f32 - 1.0) * 0.5;
    let radius = SIZE as f32 * 0.38;
    let half_width = SIZE as f32 * 0.035;
    let glow = SIZE as f32 * 0.07;
    const TAU: f32 = core::f32::consts::TAU;
    const ARC: f32 = 0.78; // of the circle the tail covers
    for y in 0..n {
        for x in 0..n {
            let dx = x as f32 - centre;
            let dy = centre - y as f32;
            let r = (dx * dx + dy * dy).sqrt();
            // Angle from the top, clockwise positive; the tail lies at negative angles (behind a clockwise head).
            let a = dx.atan2(dy); // 0 at the top, +pi/2 at the right
            let behind = (-a).rem_euclid(TAU) / TAU; // 0 at the head, growing counter-clockwise
            let tail = if behind <= ARC { 1.0 - behind / ARC } else { 0.0 };
            let along = tail * tail; // fades faster near the end
            let d = (r - radius).abs();
            let core = (half_width + 0.75 - d).clamp(0.0, 1.0);
            let halo = (1.0 - d / glow).clamp(0.0, 1.0);
            let mut alpha = (core + 0.35 * halo * halo) * along;
            // The head: a round cap a little brighter.
            let hx = dx;
            let hy = dy - radius;
            let head = (half_width * 1.4 + 0.75 - (hx * hx + hy * hy).sqrt()).clamp(0.0, 1.0);
            alpha = alpha.max(head);
            let alpha = alpha.clamp(0.0, 1.0);
            let white = 0.35 * head; // the head runs hotter
            let rgb = [
                (colour[0] + white) * alpha,
                (colour[1] + white) * alpha,
                (colour[2] + white) * alpha,
            ];
            let a8 = (alpha * 255.0 + 0.5) as u32;
            pixels[y * n + x] = srgb(rgb[0]) as u32 | (srgb(rgb[1]) as u32) << 8 | (srgb(rgb[2]) as u32) << 16 | a8 << 24;
        }
    }
    pixels
}

/// LOCAL PATCH 39: the swapchain's picture: the ring, and the bar's two solid blocks to its right.
fn draw_atlas(colour: [f32; 3], orbit: Option<[f32; 3]>) -> Vec<u32> {
    let ring = draw_ring(colour);
    let (w, h) = (ATLAS_W as usize, SIZE as usize);
    let mut pixels = vec![0u32; w * ATLAS_H as usize];
    for y in 0..h {
        pixels[y * w..y * w + SIZE as usize].copy_from_slice(&ring[y * SIZE as usize..(y + 1) * SIZE as usize]);
    }
    if let Some(accent) = orbit {
        draw_orbit(&mut pixels, accent);
    }
    let block = |alpha: f32| -> u32 {
        srgb(colour[0] * alpha) as u32
            | (srgb(colour[1] * alpha) as u32) << 8
            | (srgb(colour[2] * alpha) as u32) << 16
            | ((alpha * 255.0 + 0.5) as u32) << 24
    };
    for (rect, alpha) in [(FILL_RECT, FILL_ALPHA), (BORDER_RECT, BORDER_ALPHA)] {
        let v = block(alpha);
        for y in (rect.1 - 8) as usize..(rect.1 + 24) as usize {
            for x in (rect.0 - 8) as usize..(rect.0 + 24) as usize {
                pixels[y * w + x] = v;
            }
        }
    }
    pixels
}

// Original condensed numerals in a 10 by 16 em box, followed by percent and dash.
// Each contour closes implicitly. Even-odd fill cuts counters out of the digits.
const GLYPHS: &[&[&[f32]]] = &[
    &[&[2.0, 0.0, 8.0, 0.0, 10.0, 2.0, 10.0, 14.0, 8.0, 16.0, 2.0, 16.0, 0.0, 14.0, 0.0, 2.0], &[3.0, 2.0, 2.4, 2.6, 2.4, 13.4, 3.0, 14.0, 7.0, 14.0, 7.6, 13.4, 7.6, 2.6, 7.0, 2.0]],
    &[&[1.0, 3.0, 5.0, 0.0, 7.0, 0.0, 7.0, 16.0, 4.5, 16.0, 4.5, 3.0, 1.0, 5.4]],
    &[&[0.0, 2.0, 2.0, 0.0, 8.0, 0.0, 10.0, 2.0, 10.0, 7.0, 2.4, 12.4, 2.4, 13.8, 10.0, 13.8, 10.0, 16.0, 0.0, 16.0, 0.0, 11.2, 7.6, 5.9, 7.6, 2.7, 7.0, 2.1, 3.0, 2.1, 2.4, 2.7, 2.4, 4.5, 0.0, 4.5]],
    &[&[0.0, 0.0, 8.0, 0.0, 10.0, 2.0, 10.0, 6.4, 8.4, 8.0, 10.0, 9.6, 10.0, 14.0, 8.0, 16.0, 0.0, 16.0, 0.0, 13.9, 7.0, 13.9, 7.6, 13.3, 7.6, 9.9, 6.7, 9.0, 2.0, 9.0, 2.0, 7.0, 6.7, 7.0, 7.6, 6.1, 7.6, 2.7, 7.0, 2.1, 0.0, 2.1]],
    &[&[5.0, 0.0, 7.6, 0.0, 2.4, 10.0, 6.4, 10.0, 6.4, 5.8, 8.8, 5.8, 8.8, 10.0, 10.5, 10.0, 10.5, 12.1, 8.8, 12.1, 8.8, 16.0, 6.4, 16.0, 6.4, 12.1, 0.0, 12.1, 0.0, 9.6]],
    &[&[0.0, 0.0, 10.0, 0.0, 10.0, 2.2, 2.4, 2.2, 2.4, 6.6, 8.0, 6.6, 10.0, 8.6, 10.0, 14.0, 8.0, 16.0, 0.0, 16.0, 0.0, 13.9, 7.0, 13.9, 7.6, 13.3, 7.6, 9.4, 6.9, 8.7, 0.0, 8.7]],
    &[&[2.0, 0.0, 9.5, 0.0, 9.5, 2.1, 3.1, 2.1, 2.4, 2.8, 2.4, 6.5, 8.0, 6.5, 10.0, 8.5, 10.0, 14.0, 8.0, 16.0, 2.0, 16.0, 0.0, 14.0, 0.0, 2.0], &[2.4, 8.5, 2.4, 13.3, 3.1, 14.0, 6.9, 14.0, 7.6, 13.3, 7.6, 9.2, 6.9, 8.5]],
    &[&[0.0, 0.0, 10.0, 0.0, 10.0, 2.6, 4.7, 16.0, 2.0, 16.0, 7.5, 2.2, 0.0, 2.2]],
    &[&[2.0, 0.0, 8.0, 0.0, 10.0, 2.0, 10.0, 6.4, 8.4, 8.0, 10.0, 9.6, 10.0, 14.0, 8.0, 16.0, 2.0, 16.0, 0.0, 14.0, 0.0, 9.6, 1.6, 8.0, 0.0, 6.4, 0.0, 2.0], &[3.0, 2.0, 2.4, 2.6, 2.4, 6.2, 3.2, 7.0, 6.8, 7.0, 7.6, 6.2, 7.6, 2.6, 7.0, 2.0], &[3.2, 9.0, 2.4, 9.8, 2.4, 13.4, 3.0, 14.0, 7.0, 14.0, 7.6, 13.4, 7.6, 9.8, 6.8, 9.0]],
    &[&[2.0, 0.0, 8.0, 0.0, 10.0, 2.0, 10.0, 14.0, 8.0, 16.0, 0.5, 16.0, 0.5, 13.9, 6.9, 13.9, 7.6, 13.2, 7.6, 9.5, 2.0, 9.5, 0.0, 7.5, 0.0, 2.0], &[3.0, 2.0, 2.4, 2.6, 2.4, 6.8, 3.1, 7.5, 7.6, 7.5, 7.6, 2.6, 7.0, 2.0]],
    &[&[0.0, 16.0, 8.8, 0.0, 11.0, 0.0, 2.2, 16.0], &[0.0, 1.0, 1.0, 0.0, 4.0, 0.0, 5.0, 1.0, 5.0, 5.0, 4.0, 6.0, 1.0, 6.0, 0.0, 5.0], &[1.7, 1.6, 3.3, 1.6, 3.3, 4.4, 1.7, 4.4], &[6.0, 11.0, 7.0, 10.0, 10.0, 10.0, 11.0, 11.0, 11.0, 15.0, 10.0, 16.0, 7.0, 16.0, 6.0, 15.0], &[7.7, 11.6, 9.3, 11.6, 9.3, 14.4, 7.7, 14.4]],
    &[&[1.0, 7.0, 9.0, 7.0, 9.0, 9.0, 1.0, 9.0]],
];
const WAITING: u32 = 101;

// Cache coverage for the twelve glyphs once per atlas. Supersample at 4x4.
fn glyph_masks() -> [[[u8; 11]; 16]; 12] {
    let mut masks = [[[0; 11]; 16]; 12];
    for (mask, contours) in masks.iter_mut().zip(GLYPHS) {
        for sy in 0..64 {
            let y = (sy as f32 + 0.5) * 0.25;
            for sx in 0..44 {
                let x = (sx as f32 + 0.5) * 0.25;
                let mut inside = false;
                for path in *contours {
                    let mut a = &path[path.len() - 2..];
                    for b in path.chunks_exact(2) {
                        if (a[1] > y) != (b[1] > y) && x < a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) {
                            inside = !inside;
                        }
                        a = b;
                    }
                }
                mask[sy / 4][sx / 4] += inside as u8;
            }
        }
    }
    masks
}

fn draw_labels(pixels: &mut [u32], ink: [u32; 17]) {
    let masks = glyph_masks();
    for frame in 0..=WAITING {
        let n = frame as usize;
        let label: &[usize] = match frame {
            WAITING => &[11, 11, 10],
            100 => &[1, 0, 0, 10],
            0..=9 => &[n, 10],
            _ => &[n / 10, n % 10, 10],
        };
        let pos = orbit_rect(frame).offset;
        let x = pos.x as usize + (CELL as usize - (13 * label.len() - 2)) / 2;
        let y = pos.y as usize + 104;
        for (i, &glyph) in label.iter().enumerate() {
            for (row, samples) in masks[glyph].iter().enumerate() {
                let at = (y + row) * ATLAS_W as usize + x + i * 13;
                for (col, &coverage) in samples.iter().enumerate() {
                    pixels[at + col] = ink[coverage as usize];
                }
            }
        }
    }
}

fn draw_orbit(pixels: &mut [u32], accent: [f32; 3]) {
    let pack = |alpha: f32| {
        let c = accent.map(|v| srgb(v * alpha) as u32);
        c[0] | c[1] << 8 | c[2] << 16 | ((alpha * 255.0 + 0.5) as u32) << 24
    };
    let centre = (CELL as f32 - 1.0) * 0.5;
    let stride = ATLAS_W as usize;
    for y in 0..CELL {
        for x in 0..CELL {
            let dx = x as f32 - centre;
            let dy = centre - y as f32;
            let radius = (dx * dx + dy * dy).sqrt();
            let d = (radius - 51.0).abs();
            if d >= 3.5 { continue; }
            // 84-degree opening around six o'clock. Start at the lower left.
            let angle = (dx.atan2(dy).to_degrees() + 138.0).rem_euclid(360.0);
            if angle >= 276.0 { continue; }
            let dim = pack((3.0 - d).clamp(0.0, 1.0) * 0.055);
            let lit = pack((3.5 - d).clamp(0.0, 1.0) * 0.92);
            for frame in 0..=WAITING {
                let pos = orbit_rect(frame).offset;
                let at = (pos.y as usize + y as usize) * stride + pos.x as usize + x as usize;
                pixels[at] = if frame != WAITING && angle < frame as f32 * 2.76 { lit } else { dim };
            }
        }
    }
    draw_labels(pixels, core::array::from_fn(|i| pack(i as f32 / 16.0)));
}

impl Ring {
    fn copy_done(&self) -> bool {
        // SAFETY: a fence of ours.
        self.fence.as_ref().is_none_or(|f| unsafe { f.GetCompletedValue() } >= self.fence_value)
    }

    /// The swapchain for `session` (a new session gets a new one: the old one went with its session).
    #[cfg(not(test))]
    unsafe fn ensure(&mut self, session: xr::Session) -> bool {
        if self.swapchain != xr::Swapchain::NULL && self.session == session {
            return true;
        }
        if self.failed && self.session == session {
            return false;
        }
        self.session = session;
        self.swapchain = xr::Swapchain::NULL;
        self.published = false;
        self.colour = [-1.0; 3];
        self.acquired = None;
        self.failed = true;
        // SAFETY: the caller's live session.
        unsafe {
            let mut count = 0u32;
            if xrEnumerateSwapchainFormats(session, 0, &mut count, core::ptr::null_mut()).into_raw() < 0 {
                return false;
            }
            let mut formats = vec![0i64; count as usize];
            if xrEnumerateSwapchainFormats(session, count, &mut count, formats.as_mut_ptr()).into_raw() < 0
                || !formats.contains(&R8G8B8A8_UNORM_SRGB)
            {
                log!("[loading-spinner] no sRGB RGBA swapchain format: no spinner\n");
                return false;
            }
            let info = xr::SwapchainCreateInfo {
                ty: xr::StructureType::SWAPCHAIN_CREATE_INFO,
                next: core::ptr::null(),
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::TRANSFER_DST
                    | xr::SwapchainUsageFlags::SAMPLED
                    | xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                format: R8G8B8A8_UNORM_SRGB,
                sample_count: 1,
                width: ATLAS_W,
                height: ATLAS_H,
                face_count: 1,
                array_size: 1,
                mip_count: 1,
            };
            let res = xrCreateSwapchain(session, &info, &mut self.swapchain);
            if res.into_raw() < 0 {
                self.swapchain = xr::Swapchain::NULL;
                log!("[loading-spinner] swapchain not made (res={})\n", res.into_raw());
                return false;
            }
        }
        self.failed = false;
        true
    }

    /// The ring in `colour` copied into the swapchain (once per colour).
    #[cfg(not(test))]
    unsafe fn publish(&mut self, device: &ID3D12Device, queue: &ID3D12CommandQueue, colour: [f32; 3], orbit: Option<[f32; 3]>) -> bool {
        if self.published && self.colour == colour && self.orbit == orbit {
            return true;
        }
        if !self.copy_done() {
            return self.published;
        }
        // SAFETY (whole body): our swapchain and the caller's device and queue.
        unsafe {
            let mut count = 0u32;
            if xrEnumerateSwapchainImages(self.swapchain, 0, &mut count, core::ptr::null_mut()).into_raw() < 0 || count == 0 {
                return false;
            }
            let mut images = vec![
                xr::SwapchainImageD3D12KHR {
                    ty: xr::StructureType::SWAPCHAIN_IMAGE_D3D12_KHR,
                    next: core::ptr::null_mut(),
                    texture: core::ptr::null_mut(),
                };
                count as usize
            ];
            if xrEnumerateSwapchainImages(self.swapchain, count, &mut count, images.as_mut_ptr().cast()).into_raw() < 0 {
                return false;
            }
            let row_pitch = (ATLAS_W * 4 + 255) & !255;
            if self.upload.is_none() {
                let made = (|| -> windows::core::Result<()> {
                    let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                    list.Close()?;
                    let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: (row_pitch * ATLAS_H) as u64,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        Format: DXGI_FORMAT_UNKNOWN,
                        ..Default::default()
                    };
                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
                    let mut upload: Option<ID3D12Resource> = None;
                    device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut upload)?;
                    self.allocator = Some(allocator);
                    self.list = Some(list);
                    self.fence = Some(fence);
                    self.upload = upload;
                    Ok(())
                })();
                if made.is_err() || self.upload.is_none() {
                    log!("[loading-spinner] copy objects not made\n");
                    self.upload = None;
                    return false;
                }
            }
            let (Some(upload), Some(allocator), Some(list), Some(fence)) = (&self.upload, &self.allocator, &self.list, &self.fence)
            else {
                return false;
            };
            let index = match self.acquired {
                Some(index) => index,
                None => {
                    let mut index = 0u32;
                    let acquire =
                        xr::SwapchainImageAcquireInfo { ty: xr::StructureType::SWAPCHAIN_IMAGE_ACQUIRE_INFO, next: core::ptr::null() };
                    if xrAcquireSwapchainImage(self.swapchain, &acquire, &mut index).into_raw() < 0 {
                        return false;
                    }
                    self.acquired = Some(index);
                    index
                }
            };
            if index as usize >= images.len() {
                return false;
            }
            let wait = xr::SwapchainImageWaitInfo {
                ty: xr::StructureType::SWAPCHAIN_IMAGE_WAIT_INFO,
                next: core::ptr::null(),
                timeout: xr::Duration::from_nanos(100_000_000),
            };
            let release = xr::SwapchainImageReleaseInfo { ty: xr::StructureType::SWAPCHAIN_IMAGE_RELEASE_INFO, next: core::ptr::null() };
            if xrWaitSwapchainImage(self.swapchain, &wait) != xr::Result::SUCCESS {
                // Still acquired: waited for again next cycle.
                return false;
            }
            let pixels = draw_atlas(colour, orbit);
            let mut data: *mut c_void = core::ptr::null_mut();
            let none = D3D12_RANGE { Begin: 0, End: 0 };
            let mut ok = false;
            if upload.Map(0, Some(&none), Some(&mut data)).is_ok() {
                for row in 0..ATLAS_H as usize {
                    core::ptr::copy_nonoverlapping(
                        pixels.as_ptr().add(row * ATLAS_W as usize),
                        (data as *mut u8).add(row * row_pitch as usize) as *mut u32,
                        ATLAS_W as usize,
                    );
                }
                upload.Unmap(0, None);
                let target_raw = images[index as usize].texture;
                if let (Ok(()), Ok(()), Some(target)) = (
                    allocator.Reset(),
                    list.Reset(allocator, None),
                    ID3D12Resource::from_raw_borrowed(&(target_raw as *mut c_void)),
                ) {
                    list.ResourceBarrier(&[transition(target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: core::mem::transmute_copy(upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: target.GetDesc().Format,
                                    Width: ATLAS_W,
                                    Height: ATLAS_H,
                                    Depth: 1,
                                    RowPitch: row_pitch,
                                },
                            },
                        },
                    };
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: core::mem::transmute_copy(target),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                    list.ResourceBarrier(&[transition(target, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    if list.Close().is_ok() {
                        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().expect("a command list"))]);
                        self.fence_value += 1;
                        let _ = queue.Signal(fence, self.fence_value);
                        ok = true;
                    }
                }
            }
            if xrReleaseSwapchainImage(self.swapchain, &release).into_raw() < 0 {
                ok = false;
            }
            self.acquired = None;
            if ok {
                self.published = true;
                self.colour = colour;
                self.orbit = orbit;
                log!("[loading-spinner] ring and bar blocks drawn ({}x{}, {} swapchain images)\n", ATLAS_W, ATLAS_H, count);
            }
            self.published
        }
    }
}

/// Quaternion product a*b.
fn mul(a: &xr::Quaternionf, b: &xr::Quaternionf) -> xr::Quaternionf {
    xr::Quaternionf {
        x: a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
        y: a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
        z: a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
        w: a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
    }
}

/// `pose`'s point `dx` right and `dy` up in its own plane.
fn offset(pose: &xr::Posef, dx: f32, dy: f32) -> xr::Vector3f {
    let q = &pose.orientation;
    let v = xr::Vector3f { x: dx, y: dy, z: 0.0 };
    let t = xr::Vector3f { x: 2.0 * (q.y * v.z - q.z * v.y), y: 2.0 * (q.z * v.x - q.x * v.z), z: 2.0 * (q.x * v.y - q.y * v.x) };
    xr::Vector3f {
        x: pose.position.x + v.x + q.w * t.x + (q.y * t.z - q.z * t.y),
        y: pose.position.y + v.y + q.w * t.y + (q.z * t.x - q.x * t.z),
        z: pose.position.z + v.z + q.w * t.z + (q.x * t.y - q.y * t.x),
    }
}

/// The quads set for `display_time` (ns): the ring turned clockwise (as seen from the front, +Z) about its normal by
/// its speed, the bar's border and its fill eased towards the game's progress. ACTIVE says which show. False when
/// none does.
///
/// # Safety
/// The XR frame thread only (it alone writes LAYERS, ACTIVE, SHOWN).
unsafe fn update(display_time: i64, local: xr::Space) -> bool {
    // SAFETY (whole body): the XR thread's own statics.
    unsafe {
        let active = &mut *(&raw mut ACTIVE);
        let layers = &mut *(&raw mut LAYERS);
        *active = [false; QUADS];
        let Some(t) = target() else { return false };
        let set = |l: &mut xr::CompositionLayerQuad, pose: xr::Posef, w: f32, h: f32| {
            l.space = local;
            l.pose = pose;
            l.size = xr::Extent2Df { width: w, height: h };
        };
        if t.size > 0.0 {
            let seconds = (display_time.rem_euclid(3_600_000_000_000)) as f64 * 1e-9;
            let turns = (seconds * t.speed as f64).rem_euclid(1.0);
            let angle = -(turns * core::f64::consts::TAU) as f32; // negative about +Z = clockwise seen from the front
            let roll = xr::Quaternionf { x: 0.0, y: 0.0, z: (angle * 0.5).sin(), w: (angle * 0.5).cos() };
            set(&mut layers[0], xr::Posef { orientation: mul(&t.pose.orientation, &roll), position: t.pose.position }, t.size, t.size);
            active[0] = true;
        }
        if let Some(b) = t.bar {
            let sample = progress();
            let target_progress = sample.unwrap_or(0.0);
            // The fill eased towards the game's progress (it moves in the game's steps); never shown running back.
            let shown = &mut *(&raw mut SHOWN);
            let at = &mut *(&raw mut SHOWN_AT);
            let dt = if *at == 0 { 1.0 } else { ((display_time - *at) as f64 * 1e-9).clamp(0.0, 1.0) as f32 };
            *at = display_time;
            if target_progress < *shown {
                *shown = target_progress;
            } else {
                *shown += (target_progress - *shown) * (1.0 - (-dt * 6.0).exp());
            }
            if t.orbit.is_some() {
                let side = t.size * 1.67;
                set(&mut layers[1], t.pose, side, side);
                let frame = match sample {
                    None => WAITING,
                    Some(p) if p >= 1.0 => 100,
                    Some(_) => ((*shown * 100.0).round() as u32).min(99),
                };
                layers[1].sub_image.image_rect = orbit_rect(frame);
                active[1] = true;
                return true;
            }
            let frame = b.pose;
            let at_point = |dx: f32, dy: f32| xr::Posef { orientation: frame.orientation, position: offset(&frame, dx, dy) };
            let (w, h, e) = (b.width, b.height, b.border.max(0.0005));
            set(&mut layers[2], at_point(0.0, 0.5 * h - 0.5 * e), w, e);
            set(&mut layers[3], at_point(0.0, -0.5 * h + 0.5 * e), w, e);
            set(&mut layers[4], at_point(-0.5 * w + 0.5 * e, 0.0), e, (h - 2.0 * e).max(0.0005));
            set(&mut layers[5], at_point(0.5 * w - 0.5 * e, 0.0), e, (h - 2.0 * e).max(0.0005));
            active[2..6].fill(true);
            let inner = (w - 2.0 * b.inset).max(0.0);
            let fill = inner * *shown;
            if fill > 0.0005 {
                set(&mut layers[1], at_point(-0.5 * w + b.inset + 0.5 * fill, 0.0), fill, (h - 2.0 * b.inset).max(0.0005));
                active[1] = true;
            }
        } else {
            *(&raw mut SHOWN) = 0.0;
            *(&raw mut SHOWN_AT) = 0;
        }
        active.iter().any(|&a| a)
    }
}

/// The active quads' pointers into `out` (room for `capacity`), in order; how many.
///
/// # Safety
/// The XR frame thread; `out` holds room for `capacity` pointers.
unsafe fn active_into(out: *mut *const xr::CompositionLayerBaseHeader, capacity: usize) -> usize {
    let mut n = 0;
    for i in 0..QUADS {
        // SAFETY: the XR thread's own flags; the caller's room.
        if unsafe { (*(&raw const ACTIVE))[i] } && n < capacity {
            unsafe { *out.add(n) = quad_ptr(i) };
            n += 1;
        }
    }
    n
}

/// The swapchain's sub-images: the ring, the fill block, the border block (all quads name the same swapchain).
///
/// # Safety
/// The XR frame thread.
unsafe fn bind(swapchain: xr::Swapchain) {
    let sub = |x: i32, y: i32, w: i32, h: i32| xr::SwapchainSubImage {
        swapchain,
        image_rect: xr::Rect2Di { offset: xr::Offset2Di { x, y }, extent: xr::Extent2Di { width: w, height: h } },
        image_array_index: 0,
    };
    // SAFETY: the XR thread's own layers.
    let layers = unsafe { &mut *(&raw mut LAYERS) };
    for (i, l) in layers.iter_mut().enumerate() {
        l.layer_flags = xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA;
        l.eye_visibility = xr::EyeVisibility::BOTH;
        l.sub_image = match i {
            0 => sub(0, 0, SIZE as i32, SIZE as i32),
            1 => sub(FILL_RECT.0, FILL_RECT.1, 16, 16),
            _ => sub(BORDER_RECT.0, BORDER_RECT.1, 16, 16),
        };
    }
}

/// xr_cycle_end: the loading screen's quads for this frame into `out` (room for `capacity`); how many (0: no loading
/// spinner, or its swapchain not ready).
///
/// # Safety
/// The XR frame thread; live handles and D3D12 objects (or null); `out` holds room for `capacity` pointers.
#[cfg(not(test))]
pub unsafe fn prepare(
    session: u64,
    local: u64,
    device: *mut c_void,
    queue: *mut c_void,
    display_time: i64,
    out: *mut *const xr::CompositionLayerBaseHeader,
    capacity: usize,
) -> usize {
    let Some(t) = target() else { return 0 };
    let session = xr::Session::from_raw(session);
    let local = xr::Space::from_raw(local);
    if session == xr::Session::NULL || local == xr::Space::NULL {
        return 0;
    }
    // SAFETY: the caller's live objects.
    let (Some(device), Some(queue)) =
        (unsafe { ID3D12Device::from_raw_borrowed(&device) }, unsafe { ID3D12CommandQueue::from_raw_borrowed(&queue) })
    else {
        return 0;
    };
    let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: as above.
    if !unsafe { ring.ensure(session) } || !unsafe { ring.publish(device, queue, t.colour, t.orbit) } {
        return 0;
    }
    // SAFETY: the XR thread; the caller's room.
    unsafe {
        bind(ring.swapchain);
        if !update(display_time, local) {
            return 0;
        }
        active_into(out, capacity)
    }
}

/// resubmit.rs, for a held frame sent again: its extra layers with the loading quads updated for `display_time` --
/// the ones no longer shown taken out, the ones newly shown (the game's first progress came in the stall) added, room
/// allowing. Returns the new count.
///
/// # Safety
/// The XR frame thread; `extra` holds `count` layer pointers and room for `capacity`.
pub unsafe fn refresh_held(
    extra: *mut *const xr::CompositionLayerBaseHeader,
    count: u32,
    capacity: u32,
    display_time: i64,
    local: xr::Space,
) -> u32 {
    // SAFETY: as the caller vouches.
    let list = unsafe { core::slice::from_raw_parts_mut(extra, capacity as usize) };
    let count = (count as usize).min(list.len());
    if !list[..count].iter().any(|&l| ours(l)) {
        return count as u32;
    }
    let mut kept = 0usize;
    for i in 0..count {
        if !ours(list[i]) {
            list[kept] = list[i];
            kept += 1;
        }
    }
    // SAFETY: the XR thread; the room left in the list.
    unsafe {
        if update(display_time, local) {
            kept += active_into(list.as_mut_ptr().add(kept), list.len() - kept);
        }
    }
    kept as u32
}

/// resubmit.rs, a cycle with no held frame to send (none yet, or held past its limit) while the loading spinner is up:
/// the loading quads alone over the void are better than an empty end. Into `out` (room for `capacity`); how many.
///
/// # Safety
/// The XR frame thread; `out` holds room for `capacity` pointers.
pub unsafe fn alone(display_time: i64, local: xr::Space, out: *mut *const xr::CompositionLayerBaseHeader, capacity: usize) -> usize {
    let ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    if !ring.published || ring.swapchain == xr::Swapchain::NULL {
        return 0;
    }
    // SAFETY: the XR thread; the layers name the published swapchain (bound by prepare).
    unsafe {
        if (*(&raw const LAYERS))[0].sub_image.swapchain != ring.swapchain || !update(display_time, local) {
            return 0;
        }
        active_into(out, capacity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_frame_keeps_outline_before_progress_and_across_loads() {
        let pose = EMPTY_QUAD.pose;
        let bar = Bar { pose, width: 0.66, height: 0.016, border: 0.0025, inset: 0.005 };
        let mut t = Target { pose, size: 0.09, colour: [1.0; 3], speed: 0.9, orbit: None, bar: Some(bar) };
        clear_progress();
        set_target(Some(t));
        // SAFETY: this is the only test using the XR thread's layer state.
        unsafe {
            let mut list = [core::ptr::null(); QUADS];
            assert!(update(1, xr::Space::NULL));
            assert_eq!(active_into(list.as_mut_ptr(), QUADS), 5);
            assert_eq!(list[..5], [quad_ptr(0), quad_ptr(2), quad_ptr(3), quad_ptr(4), quad_ptr(5)]);
            let roll = LAYERS[0].pose.orientation;
            let mut count = 5;
            for (ms, p, expected) in [(200, None, 5), (400, Some(0.5), 6), (600, None, 5)] {
                if let Some(value) = p { set_progress(value); } else { clear_progress(); }
                count = refresh_held(list.as_mut_ptr(), count, QUADS as u32, ms * 1_000_000, xr::Space::NULL);
                assert_eq!(count, expected);
                let now = LAYERS[0].pose.orientation;
                assert_ne!(roll, now);
                if p.is_some() {
                    let width = LAYERS[1].size.width;
                    assert!(width > 0.0 && width <= 0.5 * (bar.width - 2.0 * bar.inset));
                }
            }
            // Orbit's track never rotates or follows the offset of the legacy bar.
            t.orbit = Some([0.1, 0.8, 1.0]);
            t.pose.position.x = 0.25;
            set_target(Some(t));
            assert!(update(610_000_000, xr::Space::NULL));
            assert_eq!(active_into(list.as_mut_ptr(), QUADS), 2);
            let before = LAYERS[1];
            assert_eq!(before.sub_image.image_rect, orbit_rect(WAITING));
            assert_eq!(before.pose, t.pose);
            set_progress(0.5);
            assert_eq!(refresh_held(list.as_mut_ptr(), 2, QUADS as u32, 1_610_000_000, xr::Space::NULL), 2);
            let [comet, track, ..] = LAYERS;
            assert_eq!(track.pose, before.pose);
            assert_eq!(track.pose.position, comet.pose.position);
            assert_ne!(track.pose.orientation, comet.pose.orientation);
            assert_eq!(track.sub_image.image_rect, orbit_rect(50));
            clear_progress();
            assert!(update(1_620_000_000, xr::Space::NULL));
            let reset = LAYERS[1];
            assert_eq!(reset.sub_image.image_rect, orbit_rect(WAITING));
            t.orbit = None;
            t.bar = None;
            set_target(Some(t));
            assert!(update(1_700_000_000, xr::Space::NULL));
            assert_eq!(active_into(list.as_mut_ptr(), QUADS), 1);
            set_target(None);
        }
    }


    #[test]
    fn orbit_fills_clockwise_and_preserves_a_clear_centre() {
        let p = draw_atlas([1.0, 0.0, 0.0], Some([0.0, 0.8, 1.0]));
        let sample = |percent, x: usize, y: usize| {
            let at = orbit_rect(percent).offset;
            p[(at.y as usize + y) * ATLAS_W as usize + at.x as usize + x]
        };
        let mut last = 0;
        for percent in 0..=100 {
            assert_eq!(sample(percent, 64, 64), 0);
            let mut lit = 0;
            for y in 0..104 {
                for x in 0..128 {
                    let v = sample(percent, x, y);
                    if v >> 24 > 180 {
                        assert_eq!(v & 255, 0);
                        lit += 1;
                    }
                }
            }
            if percent == 0 { assert_eq!(lit, 0); } else { assert!(lit > last); }
            last = lit;
        }
        assert!(sample(25, 13, 64) >> 24 > 200);
        assert!(sample(25, 64, 13) >> 24 < 20);
        for frame in 0..=WAITING {
            assert_eq!(sample(frame, 64, 5), 0);
            assert_eq!(sample(frame, 5, 64), 0);
            assert_eq!(sample(frame, 122, 64), 0);
            assert_eq!(sample(frame, 64, 122), 0);
            assert!((104..120).any(|y| (38..90).any(|x| sample(frame, x, y) >> 24 > 200)));
        }
        let masks = glyph_masks();
        for (i, glyph) in masks.iter().enumerate() {
            assert!(!masks[..i].contains(glyph));
            assert!(glyph.iter().flatten().any(|&v| v == 16));
        }
        assert!(masks[2].iter().flatten().any(|&v| v > 0 && v < 16));
        assert!(sample(25, 100, 100) >> 24 < 20);
        assert!(sample(100, 27, 27) >> 24 > 200);
    }

    #[test]
    fn ring_has_a_bright_head_and_a_clear_middle() {
        let p = draw_ring([1.0, 0.1, 0.1]);
        let n = SIZE as usize;
        let alpha = |x: usize, y: usize| p[y * n + x] >> 24;
        // The middle and the corners are clear.
        assert_eq!(alpha(n / 2, n / 2), 0);
        assert_eq!(alpha(0, 0), 0);
        // The head (top of the ring) is opaque.
        let top = (n as f32 * 0.5 - SIZE as f32 * 0.38) as usize;
        assert!(alpha(n / 2, top) > 240, "head alpha {}", alpha(n / 2, top));
        // Just right of the head (clockwise ahead of it) is the gap; left of it, the tail.
        let r = SIZE as f32 * 0.38;
        let at = |deg: f32| {
            let a = deg.to_radians();
            let x = (n as f32 * 0.5 - 0.5 + r * a.sin()) as usize;
            let y = (n as f32 * 0.5 - 0.5 - r * a.cos()) as usize;
            alpha(x, y)
        };
        assert!(at(-30.0) > at(-200.0), "tail fades: {} vs {}", at(-30.0), at(-200.0));
        assert!(at(40.0) < 40, "gap ahead of the head: {}", at(40.0));
    }

    #[test]
    fn atlas_blocks_are_solid_round_their_sampled_rects() {
        let p = draw_atlas([1.0, 0.1, 0.1], None);
        let w = ATLAS_W as usize;
        for (rect, alpha) in [(FILL_RECT, FILL_ALPHA), (BORDER_RECT, BORDER_ALPHA)] {
            let a = |x: i32, y: i32| p[y as usize * w + x as usize] >> 24;
            let want = (alpha * 255.0 + 0.5) as u32;
            for (x, y) in [(rect.0 - 2, rect.1 - 2), (rect.0 + 17, rect.1 + 17), (rect.0 + 8, rect.1 + 8)] {
                assert_eq!(a(x, y), want);
            }
        }
        // The ring is copied in place.
        assert_eq!(p[(SIZE as usize / 2) * w + SIZE as usize / 2] >> 24, 0);
    }
}
