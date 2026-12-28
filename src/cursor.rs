//! Shows an enlarged arrow in a click-through window while the mouse is shaken. It is always the
//! arrow of the user's cursor scheme, whatever the real cursor looks like at that moment.
//!
//! The real cursor is hidden with the Magnification API. Windows ties that to our process: if we
//! crash or get killed, the cursor comes back on its own. The system cursors are never replaced.

use crate::image::{self, Image};
use crate::system::Key;
use crate::{config, system, window};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Magnification::{MagInitialize, MagShowSystemCursor, MagUninitialize};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result, w};

/// Stay large for this long after the last shake.
const HOLD_MS: u64 = 250;
const GROW_SECONDS: f32 = 0.07;
const SHRINK_SECONDS: f32 = 0.10;
/// Up to this factor, the image of the real arrow blends into the large one.
const BLEND_UNTIL: f32 = 1.6;
/// Back at normal size, wait this long for the mouse to rest before the real cursor takes over.
const REST_SECONDS: f32 = 0.3;
/// This close to the full size, growing is over and the image stays the same.
const SETTLED: f32 = 0.02;
/// How often to look at the background of a cursor that inverts it.
const BACKGROUND_SECONDS: f32 = 0.1;
const MAX_SIZE: f32 = 640.0;

/// The hook's end of the connection. Nothing in here blocks.
pub struct Shaker {
    wake: SyncSender<()>,
    shared: Arc<Shared>,
    started: Instant,
}

struct Shared {
    active: AtomicBool,
    last_shake_ms: AtomicU64,
}

impl Shaker {
    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub fn shaken(&self, now_ms: u64) {
        self.shared.last_shake_ms.store(now_ms, Ordering::Release);
        if !self.shared.active.swap(true, Ordering::AcqRel) {
            let _ = self.wake.try_send(());
        }
    }
}

pub fn start() -> std::io::Result<Shaker> {
    let (wake, woken) = sync_channel(1);
    let shared = Arc::new(Shared {
        active: AtomicBool::new(false),
        last_shake_ms: AtomicU64::new(0),
    });
    let started = Instant::now();
    let shaker = Shaker {
        wake,
        shared: shared.clone(),
        started,
    };
    std::thread::Builder::new()
        .name("cursor".into())
        .spawn(move || run(&woken, &shared, started))?;
    Ok(shaker)
}

/// Sleeps until the mouse is shaken.
fn run(woken: &Receiver<()>, shared: &Shared, started: Instant) {
    while woken.recv().is_ok() {
        if allowed_here() {
            let is_shaking = || {
                let now = started.elapsed().as_millis() as u64;
                now.saturating_sub(shared.last_shake_ms.load(Ordering::Acquire)) < HOLD_MS
            };
            let _ = enlarge(&is_shaking);
        } else {
            // Look again a little later, not on every mouse event.
            std::thread::sleep(Duration::from_millis(HOLD_MS));
        }
        shared.active.store(false, Ordering::Release);
    }
}

/// Not in excluded programs, not in fullscreen games, not while a program hides the cursor.
fn allowed_here() -> bool {
    let Some(cursor) = cursor_info() else {
        return false;
    };
    let config = config::current();
    let foreground = unsafe { GetForegroundWindow() };
    let hovered = unsafe { GetAncestor(WindowFromPoint(cursor.ptScreenPos), GA_ROOT) };
    cursor.flags == CURSOR_SHOWING
        && !window::is_fullscreen(foreground)
        && (config.excluded.is_empty()
            || ![foreground, hovered]
                .into_iter()
                .filter_map(system::program_of)
                .any(|program| config.excludes(&program)))
}

fn cursor_info() -> Option<CURSORINFO> {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    Some(info)
}

fn enlarge(is_shaking: &dyn Fn() -> bool) -> Result<()> {
    let factor = config::current().cursor_size;
    let mut overlay = Overlay::new()?;
    let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }?;
    let mut picture: Option<Picture> = None;
    let mut hidden: Option<HiddenCursor> = None;
    let mut size = 1.0f32;
    let mut last_frame = Instant::now();
    let mut last_position = POINT::default();
    let mut background_seen: Option<Instant> = None;
    let mut resting_since: Option<Instant> = None;

    loop {
        let seconds = last_frame.elapsed().as_secs_f32().min(0.05);
        last_frame = Instant::now();
        // Aiming a little lower makes it arrive at 1.0 instead of creeping up to it.
        let (target, time) = if is_shaking() {
            (factor, GROW_SECONDS)
        } else {
            (0.97, SHRINK_SECONDS)
        };
        size = (size + (target - size) * (1.0 - (-seconds / time).exp())).max(1.0);
        if (target - size).abs() < SETTLED {
            size = target.max(1.0);
        }

        let Some(info) = cursor_info() else {
            return Ok(());
        };
        if info.flags != CURSOR_SHOWING {
            // A program took the cursor away, e.g. a game that just started.
            return Ok(());
        }
        let at = info.ptScreenPos;
        if size > 1.0 {
            resting_since = None;
        } else {
            // The overlay now looks exactly like the real arrow, but trails it by a frame. The
            // change is invisible once the mouse rests.
            let since = resting_since.get_or_insert_with(Instant::now);
            let same = info.hCursor == arrow;
            if !same || at == last_position || since.elapsed().as_secs_f32() > REST_SECONDS {
                if !same || picture.is_some_and(|p| p.inverts()) {
                    // Two different cursors must not show at once, and one that inverts the
                    // screen would make the overlay below it vanish.
                    overlay.hide();
                    let _ = unsafe { DwmFlush() };
                }
                return Ok(());
            }
        }
        last_position = at;

        let normal = normal_size(at);
        let picture = match &mut picture {
            Some(picture) if picture.height == normal => picture,
            // The first frame, or another monitor.
            other => {
                background_seen = None;
                overlay.drawn = None;
                other.insert(Picture::new(arrow, normal, factor)?)
            }
        };
        if picture.inverts()
            && background_seen.is_none_or(|t| t.elapsed().as_secs_f32() > BACKGROUND_SECONDS)
        {
            background_seen = Some(Instant::now());
            if let Some(color) = background(at, (normal as f32 * size) as i32) {
                picture.paint_inverted(color.map(|c| 255 - c));
                overlay.drawn = None;
            }
        }
        overlay.show(picture, size.min(MAX_SIZE / normal as f32), at)?;
        if hidden.is_none() {
            // Only now, so there is no moment without any cursor.
            hidden = Some(HiddenCursor::new());
        }
        pump_messages();
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    // Dropping `hidden` before `overlay` brings the real cursor back first.
}

/// Height in pixels at which Windows draws the arrow at this position. Cursors do not follow the
/// screen scaling exactly but grow in steps: at 125 % they are still as large as at 100 %.
fn normal_size(p: POINT) -> i32 {
    let pointer_size = Key(r"Control Panel\Cursors")
        .number("CursorBaseSize")
        .unwrap_or(32)
        .clamp(32, 256);
    let (mut dpi, mut unused) = (96, 0);
    unsafe {
        let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut unused);
    }
    let height = |dpi| unsafe { GetSystemMetricsForDpi(SM_CYCURSOR, dpi) }.max(1);
    (pointer_size as i32 * height(dpi) / height(96)).min(MAX_SIZE as i32)
}

struct HiddenCursor;

impl HiddenCursor {
    fn new() -> Self {
        unsafe {
            if MagInitialize().as_bool() {
                let _ = MagShowSystemCursor(false);
            }
        }
        Self
    }
}

impl Drop for HiddenCursor {
    fn drop(&mut self) {
        unsafe {
            let _ = MagShowSystemCursor(true);
            refresh_cursor();
            let _ = MagUninitialize();
        }
    }
}

/// On some computers a cursor that was hidden stays invisible until it moves. Moves it by one
/// pixel and back, too fast to be seen. Setting it to where it already is would do nothing.
fn refresh_cursor() {
    let position = || {
        let mut at = POINT::default();
        unsafe { GetCursorPos(&mut at) }.ok().map(|()| at)
    };
    let Some(at) = position() else {
        return;
    };
    // At the edge of the screen it can only move in one direction.
    for x in [at.x + 1, at.x - 1] {
        let _ = unsafe { SetCursorPos(x, at.y) };
        if position() != Some(at) {
            let _ = unsafe { SetCursorPos(at.x, at.y) };
            break;
        }
    }
}

/// The two bitmaps of a cursor. Windows hands out copies that have to be deleted.
struct Bitmaps(ICONINFO);

impl Bitmaps {
    fn of(cursor: HCURSOR) -> Result<Self> {
        let mut info = ICONINFO::default();
        unsafe { GetIconInfo(cursor.into(), &mut info) }?;
        Ok(Self(info))
    }

    /// Cursors without colors keep two masks in one bitmap, one above the other.
    fn has_colors(&self) -> bool {
        !self.0.hbmColor.is_invalid()
    }
}

impl Drop for Bitmaps {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.hbmColor.into());
            let _ = DeleteObject(self.0.hbmMask.into());
        }
    }
}

/// A cursor image together with the point that marks the exact position.
struct Layer {
    image: Image,
    /// Pixels that invert the screen behind them. A window cannot do that, so they get the
    /// inverse of the surrounding color.
    inverted: Vec<usize>,
    hotspot: (f32, f32),
}

impl Layer {
    /// From the file the user has chosen in the Windows settings. It contains the arrow in
    /// several sizes; Windows picks the best one.
    fn from_file(size: i32) -> Result<Self> {
        let path = HSTRING::from(arrow_file()?);
        let cursor = unsafe { LoadImageW(None, &path, IMAGE_CURSOR, size, size, LR_LOADFROMFILE) }?;
        Self::take(HCURSOR(cursor.0))
    }

    /// The image in the file that suits `size` best, in its own size. Windows skips images saved
    /// as PNG when it loads a file, and would enlarge a small one instead.
    fn sharp(size: i32) -> Result<Self> {
        let file = std::fs::read(arrow_file()?)?;
        let resource =
            image::cursor_resource(&file, size as usize).ok_or_else(windows::core::Error::empty)?;
        const VERSION: u32 = 0x0003_0000;
        let flags = LR_DEFAULTCOLOR;
        let cursor = unsafe { CreateIconFromResourceEx(&resource, false, VERSION, 0, 0, flags) }?;
        Self::take(HCURSOR(cursor.0))
    }

    /// Reads a cursor that belongs to us and is no longer needed afterwards.
    fn take(cursor: HCURSOR) -> Result<Self> {
        let layer = Self::read(cursor);
        let _ = unsafe { DestroyCursor(cursor) };
        layer
    }

    fn read(cursor: HCURSOR) -> Result<Self> {
        let bitmaps = Bitmaps::of(cursor)?;
        let read = |bitmap| read_bitmap(bitmap).ok_or_else(windows::core::Error::empty);
        let mask = read(bitmaps.0.hbmMask)?;
        let (image, inverted) = if bitmaps.has_colors() {
            Image::from_color(read(bitmaps.0.hbmColor)?, &mask)
        } else {
            Image::from_masks(&mask)
        };
        if inverted.is_empty() && image.pixels.iter().all(|p| p[3] == 0) {
            return Err(windows::core::Error::empty());
        }
        Ok(Self {
            image,
            inverted,
            hotspot: (bitmaps.0.xHotspot as f32, bitmaps.0.yHotspot as f32),
        })
    }
}

fn arrow_file() -> Result<String> {
    Key(r"Control Panel\Cursors")
        .text("Arrow")
        .ok_or_else(windows::core::Error::empty)
}

/// The arrow in its real size and in a large one.
struct Picture {
    /// Height at which Windows draws the real arrow.
    height: i32,
    small: Layer,
    large: Layer,
}

impl Picture {
    fn new(arrow: HCURSOR, height: i32, factor: f32) -> Result<Self> {
        let load = |size| Layer::from_file(size).or_else(|_| Layer::read(arrow));
        let enlarged = (height as f32 * factor).min(MAX_SIZE) as i32;
        Ok(Self {
            height,
            // Preferably exactly what Windows shows.
            small: match Layer::read(arrow) {
                Ok(layer) if layer.image.height == height as usize => layer,
                _ => load(height)?,
            },
            large: Layer::sharp(enlarged).or_else(|_| load(enlarged))?,
        })
    }

    fn inverts(&self) -> bool {
        !self.small.inverted.is_empty() || !self.large.inverted.is_empty()
    }

    fn paint_inverted(&mut self, [b, g, r]: [u8; 3]) {
        for layer in [&mut self.small, &mut self.large] {
            for i in &layer.inverted {
                layer.image.pixels[*i] = [b, g, r, 255];
            }
        }
    }
}

/// Usual color of the screen up to `radius` pixels around a point. The area must be larger than
/// the enlarged cursor, which is part of it.
fn background(at: POINT, radius: i32) -> Option<[u8; 3]> {
    const SAMPLES: i32 = 32;
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut monitor)
            .ok()
            .ok()?;
        let edge = monitor.rcMonitor;
        let (left, top) = (
            (at.x - radius).max(edge.left),
            (at.y - radius).max(edge.top),
        );
        let (right, bottom) = (
            (at.x + radius).min(edge.right),
            (at.y + radius).min(edge.bottom),
        );
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, SAMPLES, SAMPLES);
        let previous = SelectObject(dc, bitmap.into());
        SetStretchBltMode(dc, COLORONCOLOR);
        let copied = StretchBlt(
            dc,
            0,
            0,
            SAMPLES,
            SAMPLES,
            Some(screen),
            left,
            top,
            right - left,
            bottom - top,
            SRCCOPY,
        );
        SelectObject(dc, previous);
        let image = read_bitmap(bitmap);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        copied.ok().ok()?;
        image.map(|i| i.usual_color())
    }
}

fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative: first row at the top.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn read_bitmap(bitmap: HBITMAP) -> Option<Image> {
    unsafe {
        let mut info = BITMAP::default();
        let bytes = size_of::<BITMAP>() as i32;
        if GetObjectW(bitmap.into(), bytes, Some((&raw mut info).cast())) == 0 {
            return None;
        }
        let (width, height) = (info.bmWidth, info.bmHeight);
        let mut pixels = vec![[0u8; 4]; (width * height) as usize];
        let dc = CreateCompatibleDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut bitmap_info(width, height),
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        (rows == height).then_some(Image {
            width: width as usize,
            height: height as usize,
            pixels,
        })
    }
}

/// Exists only while the cursor is enlarged.
struct Overlay {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut [u8; 4],
    /// Size of the cursor in the window, and where the window is relative to the mouse.
    drawn: Option<(f32, POINT)>,
}

const CANVAS: usize = MAX_SIZE as usize + 2;

impl Overlay {
    fn new() -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(overlay_proc),
                hInstance: instance,
                lpszClassName: w!("Budge.Cursor"),
                ..Default::default()
            };
            // Fails harmlessly from the second time on.
            RegisterClassW(&class);
            let mut pixels = std::ptr::null_mut();
            let info = bitmap_info(CANVAS as i32, CANVAS as i32);
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)?;
            let dc = CreateCompatibleDC(None);
            let previous = SelectObject(dc, bitmap.into());
            let mut overlay = Self {
                hwnd: HWND::default(),
                dc,
                bitmap,
                previous,
                pixels: pixels.cast(),
                drawn: None,
            };
            overlay.hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                class.lpszClassName,
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            Ok(overlay)
        }
    }

    fn hide(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    /// Draws the cursor `size` times as large with its hotspot exactly at `at`.
    fn show(&mut self, picture: &Picture, size: f32, at: POINT) -> Result<()> {
        if let Some((drawn, corner)) = self.drawn
            && drawn == size
        {
            let (x, y) = (at.x + corner.x, at.y + corner.y);
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW;
            return unsafe { SetWindowPos(self.hwnd, None, x, y, 0, 0, flags) };
        }
        let height = picture.height as f32 * size;
        let large = ((size - 1.0) / (BLEND_UNTIL - 1.0)).clamp(0.0, 1.0);
        let layers = [(&picture.small, 1.0 - large), (&picture.large, large)]
            .into_iter()
            .filter(|(_, opacity)| *opacity > 0.0)
            .map(|(layer, opacity)| {
                let scale = height / layer.image.height as f32;
                let left = -layer.hotspot.0 * scale;
                let top = -layer.hotspot.1 * scale;
                (&layer.image, opacity, scale, left, top)
            });
        let (mut left, mut top) = (f32::MAX, f32::MAX);
        let (mut right, mut bottom) = (f32::MIN, f32::MIN);
        for (image, _, scale, x, y) in layers.clone() {
            left = left.min(x.floor());
            top = top.min(y.floor());
            right = right.max((x + image.width as f32 * scale).ceil());
            bottom = bottom.max((y + image.height as f32 * scale).ceil());
        }
        let extent = |length: f32| (length as usize).min(CANVAS);
        let (width, height) = (extent(right - left), extent(bottom - top));
        let corner = POINT {
            x: left as i32,
            y: top as i32,
        };
        let window_size = SIZE {
            cx: width as i32,
            cy: height as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        unsafe {
            let _ = GdiFlush();
            // The bitmap lives as long as `self` and has CANVAS x CANVAS pixels.
            let canvas = std::slice::from_raw_parts_mut(self.pixels, CANVAS * CANVAS);
            for row in canvas.chunks_mut(CANVAS).take(height) {
                row[..width].fill([0; 4]);
            }
            for (image, opacity, scale, x, y) in layers {
                let offset = (x - left, y - top);
                image.draw(canvas, CANVAS, (width, height), scale, offset, opacity);
            }
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT {
                    x: at.x + corner.x,
                    y: at.y + corner.y,
                }),
                Some(&window_size),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        self.drawn = Some((size, corner));
        Ok(())
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
            SelectObject(self.dc, self.previous);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn pump_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}
