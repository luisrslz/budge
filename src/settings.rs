//! The settings window. Every change applies at once, so there is nothing to confirm.

// False positive on the GNU toolchain: the initializer below already is const.
#![allow(clippy::missing_const_for_thread_local)]

use crate::canvas::{Align, Area, Canvas, Color, Font, Painter, Theme, area, contains, faded};
use crate::config::{self, CURSOR_SIZE, Config, SENSITIVITY};
use crate::system::{self, APP_NAME, ICON_ID, VERSION};
use crate::{app, setup, window};
use std::cell::RefCell;
use std::ops::RangeInclusive;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmFlush, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{LIM_LARGE, LIM_SMALL, LoadIconMetric, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

const CLASS_NAME: PCWSTR = w!("Budge.Settings");
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

// Layout, in units of 1/96 inch.
const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 634.0;
const MARGIN: f32 = 24.0;
const INNER: f32 = WIDTH - 2.0 * MARGIN;
const PADDING: f32 = 16.0;
const ROW: f32 = 48.0;
const INTRO: Area = area(MARGIN, 16.0, INNER, 40.0);
const CURSOR_TITLE: Area = area(MARGIN, 72.0, INNER, 24.0);
const CURSOR_PANEL: Area = area(MARGIN, 102.0, INNER, 64.0 + 2.0 * ROW);
const SHAKE_ROW: Area = area(MARGIN, 102.0, INNER, 64.0);
const SENSITIVITY_ROW: Area = area(MARGIN, 166.0, INNER, ROW);
const SIZE_ROW: Area = area(MARGIN, 214.0, INNER, ROW);
const APPS_TITLE: Area = area(MARGIN, 286.0, INNER, 32.0);
const ADD_BUTTON: Area = area(MARGIN + INNER - 88.0, 286.0, 88.0, 32.0);
const APPS_PANEL: Area = area(MARGIN, 326.0, INNER, 3.0 * APP_ROW);
const APP_ROW: f32 = 40.0;
const AUTOSTART_ROW: Area = area(MARGIN, 466.0, INNER, ROW);
const TRAY_ROW: Area = area(MARGIN, 514.0, INNER, 64.0);
const GENERAL_PANEL: Area = area(MARGIN, 466.0, INNER, ROW + 64.0);
const FOOTER: Area = area(MARGIN, 590.0, INNER, 28.0);
const QUIT_BUTTON: Area = area(MARGIN + INNER - 64.0, 590.0, 64.0, 28.0);
const TRACK_LEFT: f32 = MARGIN + 128.0;
const TRACK_WIDTH: f32 = INNER - 128.0 - 64.0;
const RADIUS: f32 = 6.0;

/// Everything that reacts to mouse or keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Shake,
    Sensitivity,
    Size,
    Add,
    /// An entry of the app list; clicking it removes the app.
    App(usize),
    Autostart,
    HideTray,
    Quit,
}

/// What has to happen after the state is no longer borrowed, because it runs its own message
/// loop or sends messages back to the window.
enum Then {
    Nothing,
    ChooseApp,
    Close,
    Quit,
}

struct State {
    hwnd: HWND,
    /// Taken out while painting.
    canvas: Option<Canvas>,
    theme: Theme,
    config: Config,
    autostart: bool,
    hover: Option<Item>,
    /// Slider being dragged.
    dragging: Option<Item>,
    focus: Item,
    /// The focus frame only shows up for people who use the keyboard.
    show_focus: bool,
    scroll: f32,
    /// Animated switch positions, 0 = off, 1 = on.
    shake_knob: f32,
    autostart_knob: f32,
    hide_tray_knob: f32,
    last_frame: Option<Instant>,
    failed_paints: u32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Does nothing if the state is in use, which happens when Windows calls back into us.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Shows the window, or brings it to the front if it is already open.
pub fn open() {
    let hwnd = match with(|s| s.hwnd) {
        Some(hwnd) => hwnd,
        None => match create() {
            Ok(hwnd) => hwnd,
            Err(error) => return system::show_error(&error.message()),
        },
    };
    unsafe {
        let command = if IsIconic(hwnd).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(hwnd, command);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Must happen before the program ends: the graphics libraries do not like being cleaned up
/// while the process is already shutting down.
pub fn close() {
    if let Some(hwnd) = with(|s| s.hwnd) {
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

/// Picks up changes made elsewhere: in the file, the tray menu or the Windows settings.
pub fn refresh() {
    with(|s| {
        if s.dragging.is_none() {
            s.config = (*config::current()).clone();
        }
        s.autostart = system::autostart_enabled();
        s.keep_scroll_in_range();
        s.redraw();
    });
}

fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconMetric(Some(instance), ICON_ID, LIM_LARGE).unwrap_or_default(),
            hIconSm: LoadIconMetric(Some(instance), ICON_ID, LIM_SMALL).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // Fails harmlessly from the second time on.
        RegisterClassExW(&class);

        // Centered on the monitor the user is looking at.
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut unused) = (96, 0);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut unused);
        let pixels = |v: f32| (v * dpi as f32 / 96.0).round() as i32;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: pixels(WIDTH),
            bottom: pixels(HEIGHT),
        };
        AdjustWindowRectExForDpi(&mut r, STYLE, false, WINDOW_EX_STYLE(0), dpi)?;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        let work = info.rcWork;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            &HSTRING::from(format!("{APP_NAME} Settings")),
            STYLE,
            (work.left + work.right - width) / 2,
            ((work.top + work.bottom - height) / 2).max(work.top),
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )?;

        let canvas = match Canvas::new(hwnd) {
            Ok(canvas) => canvas,
            Err(error) => {
                let _ = DestroyWindow(hwnd);
                return Err(error);
            }
        };
        let theme = Theme::system();
        color_title_bar(hwnd, &theme);
        let config = (*config::current()).clone();
        let autostart = system::autostart_enabled();
        STATE.set(Some(State {
            hwnd,
            canvas: Some(canvas),
            theme,
            shake_knob: knob_target(config.shake),
            autostart_knob: knob_target(autostart),
            hide_tray_knob: knob_target(!config.tray_icon),
            config,
            autostart,
            hover: None,
            dragging: None,
            focus: Item::Shake,
            show_focus: false,
            scroll: 0.0,
            last_frame: None,
            failed_paints: 0,
        }));
        Ok(hwnd)
    }
}

/// The title bar gets the color of the window. Windows 10 ignores the second setting.
fn color_title_bar(hwnd: HWND, theme: &Theme) {
    let dark = windows::core::BOOL::from(theme.dark);
    let color = theme.background_colorref();
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            4,
        );
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, (&raw const color).cast(), 4);
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let position = || {
        let scale = window::scale(hwnd);
        let x = lparam.0 as i16;
        let y = (lparam.0 >> 16) as i16;
        (f32::from(x) / scale, f32::from(y) / scale)
    };
    let then = match msg {
        WM_PAINT => {
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            with(State::paint);
            Then::Nothing
        }
        // Everything gets painted anyway.
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            with(|s| {
                if let Some(canvas) = &mut s.canvas {
                    canvas.resize();
                }
                s.redraw();
            });
            Then::Nothing
        }
        WM_DPICHANGED => {
            unsafe {
                let r = &*(lparam.0 as *const RECT);
                let (width, height) = (r.right - r.left, r.bottom - r.top);
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                let _ = SetWindowPos(hwnd, None, r.left, r.top, width, height, flags);
            }
            Then::Nothing
        }
        WM_SETTINGCHANGE => {
            if let Some(theme) = with(|s| {
                s.theme = Theme::system();
                s.redraw();
                s.theme
            }) {
                color_title_bar(hwnd, &theme);
            }
            Then::Nothing
        }
        WM_ACTIVATE => {
            refresh();
            Then::Nothing
        }
        WM_MOUSEMOVE => {
            let (x, y) = position();
            with(|s| s.mouse_moved(x, y));
            Then::Nothing
        }
        WM_MOUSELEAVE => {
            with(|s| s.set_hover(None));
            Then::Nothing
        }
        WM_LBUTTONDOWN => {
            let (x, y) = position();
            with(|s| s.pressed(x, y)).unwrap_or(Then::Nothing)
        }
        WM_LBUTTONUP => {
            if with(State::released) == Some(true) {
                let _ = unsafe { ReleaseCapture() };
            }
            Then::Nothing
        }
        // Another window took the mouse away while dragging.
        WM_CAPTURECHANGED => {
            with(State::released);
            Then::Nothing
        }
        WM_MOUSEWHEEL => {
            let notches = f32::from((wparam.0 >> 16) as i16) / WHEEL_DELTA as f32;
            with(|s| s.scroll_by(-notches * APP_ROW));
            Then::Nothing
        }
        WM_KEYDOWN => {
            let key = VIRTUAL_KEY(wparam.0 as u16);
            let shift = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
            with(|s| s.key(key, shift)).unwrap_or(Then::Nothing)
        }
        WM_DESTROY => {
            STATE
                .with(|s| s.try_borrow_mut().map(|mut s| s.take()))
                .ok();
            Then::Nothing
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    };
    match then {
        Then::Nothing => {}
        Then::ChooseApp => choose_app(hwnd),
        Then::Quit => app::quit(),
        Then::Close => {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }
    LRESULT(0)
}

fn app_row(index: usize, scroll: f32) -> Area {
    let top = APPS_PANEL.top + index as f32 * APP_ROW - scroll;
    area(APPS_PANEL.left, top, INNER, APP_ROW)
}

fn item_at(x: f32, y: f32, apps: usize, scroll: f32) -> Option<Item> {
    let fixed = [
        (SHAKE_ROW, Item::Shake),
        (SENSITIVITY_ROW, Item::Sensitivity),
        (SIZE_ROW, Item::Size),
        (ADD_BUTTON, Item::Add),
        (AUTOSTART_ROW, Item::Autostart),
        (TRAY_ROW, Item::HideTray),
        (QUIT_BUTTON, Item::Quit),
    ];
    if contains(&APPS_PANEL, x, y) {
        return (0..apps)
            .find(|i| contains(&app_row(*i, scroll), x, y))
            .map(Item::App);
    }
    fixed
        .into_iter()
        .find(|(a, _)| contains(a, x, y))
        .map(|(_, item)| item)
}

/// Next stop for the Tab key. The app list counts as one stop.
fn next_focus(from: Item, backwards: bool, apps: usize, sliders: bool) -> Item {
    let mut order = vec![Item::Shake];
    if sliders {
        order.extend([Item::Sensitivity, Item::Size]);
    }
    order.push(Item::Add);
    if apps > 0 {
        order.push(Item::App(0));
    }
    order.extend([Item::Autostart, Item::HideTray, Item::Quit]);
    let same = |a: &Item| *a == from || matches!((a, from), (Item::App(_), Item::App(_)));
    let at = order.iter().position(same).unwrap_or(0);
    let step = if backwards { order.len() - 1 } else { 1 };
    order[(at + step) % order.len()]
}

fn fraction(value: f32, range: &RangeInclusive<f32>) -> f32 {
    (value - range.start()) / (range.end() - range.start())
}

fn value_at(x: f32, range: &RangeInclusive<f32>, step: f32) -> f32 {
    let t = ((x - TRACK_LEFT) / TRACK_WIDTH).clamp(0.0, 1.0);
    let value = range.start() + t * (range.end() - range.start());
    (value / step).round() * step
}

const SIZE_STEP: f32 = 0.5;

fn knob_target(on: bool) -> f32 {
    if on { 1.0 } else { 0.0 }
}

impl State {
    fn redraw(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn save(&mut self) {
        config::apply(self.config.clone());
        if let Err(error) = config::save(&self.config) {
            // The setting is active, it just will not survive a restart.
            system::report(&error);
        }
        app::settings_changed();
        self.redraw();
    }

    fn set_hover(&mut self, item: Option<Item>) {
        if self.hover != item {
            self.hover = item;
            self.redraw();
        }
    }

    fn mouse_moved(&mut self, x: f32, y: f32) {
        if self.dragging.is_some() {
            self.drag_to(x);
            return;
        }
        if self.hover.is_none() {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            let _ = unsafe { TrackMouseEvent(&mut track) };
        }
        self.set_hover(item_at(x, y, self.config.excluded.len(), self.scroll));
    }

    fn pressed(&mut self, x: f32, y: f32) -> Then {
        self.show_focus = false;
        self.redraw();
        let Some(item) = item_at(x, y, self.config.excluded.len(), self.scroll) else {
            return Then::Nothing;
        };
        match item {
            Item::Sensitivity | Item::Size => {
                let on_track = (-12.0..=TRACK_WIDTH + 12.0).contains(&(x - TRACK_LEFT));
                if self.config.shake && on_track {
                    self.focus = item;
                    self.dragging = Some(item);
                    unsafe { SetCapture(self.hwnd) };
                    self.drag_to(x);
                }
                Then::Nothing
            }
            // Only the cross removes an app, a click on the name is too easy to do by accident.
            Item::App(_) if x < APPS_PANEL.right - 44.0 => Then::Nothing,
            _ => {
                self.focus = item;
                self.activate(item)
            }
        }
    }

    fn drag_to(&mut self, x: f32) {
        match self.dragging {
            Some(Item::Sensitivity) => {
                self.config.sensitivity = value_at(x, &SENSITIVITY, 1.0) as u8;
            }
            Some(Item::Size) => self.config.cursor_size = value_at(x, &CURSOR_SIZE, SIZE_STEP),
            _ => return,
        }
        config::apply(self.config.clone());
        self.redraw();
    }

    /// Returns true if a slider was let go.
    fn released(&mut self) -> bool {
        let dragged = self.dragging.take().is_some();
        if dragged {
            self.save();
        }
        dragged
    }

    fn activate(&mut self, item: Item) -> Then {
        match item {
            Item::Shake => {
                self.config.shake = !self.config.shake;
                self.save();
            }
            Item::Autostart => {
                if let Err(error) = setup::toggle_autostart(!self.autostart) {
                    system::report(&error);
                }
                self.autostart = system::autostart_enabled();
                self.redraw();
            }
            Item::App(index) => self.remove_app(index),
            Item::HideTray => {
                self.config.tray_icon = !self.config.tray_icon;
                self.save();
            }
            Item::Add => return Then::ChooseApp,
            Item::Quit => return Then::Quit,
            Item::Sensitivity | Item::Size => {}
        }
        Then::Nothing
    }

    fn remove_app(&mut self, index: usize) {
        if index >= self.config.excluded.len() {
            return;
        }
        self.config.excluded.remove(index);
        self.hover = None;
        if let Item::App(focused) = self.focus {
            self.focus = match self.config.excluded.len() {
                0 => Item::Add,
                count => Item::App(focused.min(count - 1)),
            };
        }
        self.keep_scroll_in_range();
        self.save();
    }

    fn scroll_by(&mut self, distance: f32) {
        self.scroll += distance;
        self.keep_scroll_in_range();
        self.hover = None;
        self.redraw();
    }

    fn keep_scroll_in_range(&mut self) {
        let content = self.config.excluded.len() as f32 * APP_ROW;
        let visible = APPS_PANEL.bottom - APPS_PANEL.top;
        self.scroll = self.scroll.clamp(0.0, (content - visible).max(0.0));
    }

    fn scroll_to(&mut self, index: usize) {
        let row = app_row(index, self.scroll);
        if row.top < APPS_PANEL.top {
            self.scroll -= APPS_PANEL.top - row.top;
        } else if row.bottom > APPS_PANEL.bottom {
            self.scroll += row.bottom - APPS_PANEL.bottom;
        }
        self.keep_scroll_in_range();
    }

    fn key(&mut self, key: VIRTUAL_KEY, shift: bool) -> Then {
        let apps = self.config.excluded.len();
        self.show_focus = true;
        self.redraw();
        let direction = match key {
            VK_LEFT | VK_DOWN => -1.0,
            VK_RIGHT | VK_UP => 1.0,
            _ => 0.0,
        };
        match (key, self.focus) {
            (VK_ESCAPE, _) => return Then::Close,
            (VK_TAB, _) => {
                self.focus = next_focus(self.focus, shift, apps, self.config.shake);
                if let Item::App(index) = self.focus {
                    self.scroll_to(index);
                }
            }
            (VK_DELETE, item @ Item::App(_)) => return self.activate(item),
            (VK_SPACE | VK_RETURN, item) if !matches!(item, Item::App(_)) => {
                return self.activate(item);
            }
            (VK_UP | VK_DOWN, Item::App(index)) => {
                let next = if key == VK_UP {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(apps.saturating_sub(1))
                };
                self.focus = Item::App(next);
                self.scroll_to(next);
            }
            (_, Item::Sensitivity) if direction != 0.0 => {
                let value = f32::from(self.config.sensitivity) + direction;
                self.config.sensitivity =
                    value.clamp(*SENSITIVITY.start(), *SENSITIVITY.end()) as u8;
                self.save();
            }
            (_, Item::Size) if direction != 0.0 => {
                let value = self.config.cursor_size + direction * SIZE_STEP;
                self.config.cursor_size = value.clamp(*CURSOR_SIZE.start(), *CURSOR_SIZE.end());
                self.save();
            }
            _ => {}
        }
        Then::Nothing
    }

    /// Moves the switches a bit further. Returns true while they are on their way.
    fn animate(&mut self) -> bool {
        let seconds = self
            .last_frame
            .map_or(0.0, |t| t.elapsed().as_secs_f32().min(0.05));
        let mut moving = false;
        for (knob, on) in [
            (&mut self.shake_knob, self.config.shake),
            (&mut self.autostart_knob, self.autostart),
            (&mut self.hide_tray_knob, !self.config.tray_icon),
        ] {
            let target = knob_target(on);
            *knob += (target - *knob) * (1.0 - (-seconds / 0.035).exp());
            if (target - *knob).abs() < 0.01 {
                *knob = target;
            } else {
                moving = true;
            }
        }
        self.last_frame = moving.then(Instant::now);
        moving
    }

    fn paint(&mut self) {
        let moving = self.animate();
        let theme = self.theme;
        let Some(mut canvas) = self.canvas.take() else {
            return;
        };
        let result = canvas.paint(theme.background, |p| self.draw(p, &theme));
        self.canvas = Some(canvas);
        match result {
            Ok(()) => self.failed_paints = 0,
            Err(_) => self.failed_paints += 1,
        }
        if moving {
            // One step per frame.
            let _ = unsafe { DwmFlush() };
        }
        if moving || (1..=3).contains(&self.failed_paints) {
            self.redraw();
        }
    }

    fn draw(&self, p: &Painter, t: &Theme) {
        p.paragraph(
            "Win + left drag moves a window, right drag resizes it. \
             Double-click maximizes, middle-click minimizes.",
            INTRO,
            Font::Body,
            Align::Left,
            t.secondary,
        );

        p.text("Cursor", CURSOR_TITLE, Font::Strong, Align::Left, t.text);
        self.panel(p, t, CURSOR_PANEL);
        let left = MARGIN + PADDING;
        let label = |top: f32, height: f32| area(left, top, 300.0, height);
        two_lines(
            p,
            t,
            SHAKE_ROW,
            "Shake to find the cursor",
            "Shake the mouse to try it.",
        );
        switch(p, t, SHAKE_ROW, self.shake_knob);
        let c = &self.config;
        self.slider(
            p,
            t,
            Item::Sensitivity,
            SENSITIVITY_ROW,
            "Sensitivity",
            &c.sensitivity.to_string(),
            fraction(f32::from(c.sensitivity), &SENSITIVITY),
        );
        self.slider(
            p,
            t,
            Item::Size,
            SIZE_ROW,
            "Cursor size",
            &format!("{}×", c.cursor_size),
            fraction(c.cursor_size, &CURSOR_SIZE),
        );
        for row in [SENSITIVITY_ROW, SIZE_ROW] {
            separator(p, t, row.top);
        }

        p.text(
            "Excluded apps",
            APPS_TITLE,
            Font::Strong,
            Align::Left,
            t.text,
        );
        self.button(p, t, Item::Add, ADD_BUTTON, "Add app");
        self.panel(p, t, APPS_PANEL);
        if c.excluded.is_empty() {
            let inside = area(APPS_PANEL.left + 48.0, APPS_PANEL.top, INNER - 96.0, 120.0);
            p.paragraph(
                "Budge works everywhere. Add a game or app that needs Win + drag for itself.",
                inside,
                Font::Body,
                Align::Center,
                t.secondary,
            );
        } else {
            self.app_list(p, t);
        }

        self.panel(p, t, GENERAL_PANEL);
        p.text(
            "Start with Windows",
            label(AUTOSTART_ROW.top, ROW),
            Font::Body,
            Align::Left,
            t.text,
        );
        switch(p, t, AUTOSTART_ROW, self.autostart_knob);
        separator(p, t, TRAY_ROW.top);
        two_lines(
            p,
            t,
            TRAY_ROW,
            "Hide tray icon",
            "To get back here, start Budge again.",
        );
        switch(p, t, TRAY_ROW, self.hide_tray_knob);
        p.text(
            &format!("{APP_NAME} {VERSION}"),
            FOOTER,
            Font::Small,
            Align::Left,
            t.secondary,
        );

        self.button(p, t, Item::Quit, QUIT_BUTTON, "Quit");

        if self.show_focus {
            self.focus_frame(p, t);
        }
    }

    fn panel(&self, p: &Painter, t: &Theme, a: Area) {
        p.fill(a, RADIUS, t.panel);
        p.outline(a, RADIUS, 1.0, t.line);
    }

    fn button(&self, p: &Painter, t: &Theme, item: Item, a: Area, label: &str) {
        let hovered = self.hover == Some(item);
        p.fill(a, 4.0, if hovered { t.panel_hover } else { t.panel });
        p.outline(a, 4.0, 1.0, t.line);
        p.text(label, a, Font::Body, Align::Center, t.text);
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(
        &self,
        p: &Painter,
        t: &Theme,
        item: Item,
        row: Area,
        label: &str,
        value: &str,
        fraction: f32,
    ) {
        let opacity = if self.config.shake { 1.0 } else { 0.4 };
        let shade = |color: Color| faded(color, opacity);
        let middle = (row.top + row.bottom) / 2.0;
        let left = area(
            MARGIN + PADDING,
            row.top,
            TRACK_LEFT - MARGIN - PADDING,
            ROW,
        );
        p.text(label, left, Font::Body, Align::Left, shade(t.text));
        let right = area(WIDTH - MARGIN - PADDING - 40.0, row.top, 40.0, ROW);
        p.text(value, right, Font::Body, Align::Right, shade(t.secondary));

        let x = TRACK_LEFT + fraction * TRACK_WIDTH;
        let track = area(TRACK_LEFT, middle - 2.0, TRACK_WIDTH, 4.0);
        p.fill(track, 2.0, shade(t.control));
        // Opaque, so the gray track does not shine through when disabled.
        let done = area(TRACK_LEFT, middle - 2.0, x - TRACK_LEFT, 4.0);
        if self.config.shake {
            p.fill(done, 2.0, t.accent);
        }
        let active = self.dragging == Some(item);
        let radius = match (active, self.hover == Some(item) && self.config.shake) {
            (true, _) => 5.0,
            (_, true) => 7.0,
            _ => 6.0,
        };
        p.circle(x, middle, 10.5, t.line);
        p.circle(x, middle, 9.5, if t.dark { t.line } else { t.panel });
        let dot = if self.config.shake {
            t.accent
        } else {
            shade(t.control)
        };
        p.circle(x, middle, radius, dot);
    }

    fn app_list(&self, p: &Painter, t: &Theme) {
        let inside = Area {
            left: APPS_PANEL.left + 1.0,
            top: APPS_PANEL.top + 1.0,
            right: APPS_PANEL.right - 1.0,
            bottom: APPS_PANEL.bottom - 1.0,
        };
        p.clipped(inside, || {
            for (i, name) in self.config.excluded.iter().enumerate() {
                let row = app_row(i, self.scroll);
                if row.bottom < APPS_PANEL.top || row.top > APPS_PANEL.bottom {
                    continue;
                }
                if i > 0 {
                    separator(p, t, row.top);
                }
                let text = area(row.left + PADDING, row.top, INNER - PADDING - 48.0, APP_ROW);
                p.text(name, text, Font::Body, Align::Left, t.text);
                let cross = area(row.right - 40.0, row.top + 6.0, 28.0, 28.0);
                let hovered = self.hover == Some(Item::App(i));
                if hovered {
                    p.fill(cross, 4.0, t.panel_hover);
                }
                let color = if hovered { t.text } else { t.secondary };
                p.text("\u{e711}", cross, Font::Icon, Align::Center, color);
            }
        });
        let content = self.config.excluded.len() as f32 * APP_ROW;
        let visible = APPS_PANEL.bottom - APPS_PANEL.top;
        if content > visible {
            let length = visible - 8.0;
            let top = APPS_PANEL.top + 4.0 + self.scroll / content * length;
            let bar = area(APPS_PANEL.right - 6.0, top, 3.0, visible / content * length);
            p.fill(bar, 1.5, t.control);
        }
    }

    fn focus_frame(&self, p: &Painter, t: &Theme) {
        let a = match self.focus {
            Item::Shake => SHAKE_ROW,
            Item::Sensitivity => SENSITIVITY_ROW,
            Item::Size => SIZE_ROW,
            Item::Add => ADD_BUTTON,
            Item::App(index) => app_row(index, self.scroll),
            Item::Autostart => AUTOSTART_ROW,
            Item::HideTray => TRAY_ROW,
            Item::Quit => QUIT_BUTTON,
        };
        p.outline(a, RADIUS, 2.0, t.text);
    }
}

fn separator(p: &Painter, t: &Theme, y: f32) {
    p.fill(area(MARGIN + 1.0, y, INNER - 2.0, 1.0), 0.0, t.line);
}

fn two_lines(p: &Painter, t: &Theme, row: Area, title: &str, hint: &str) {
    let line = |top: f32, height: f32| area(row.left + PADDING, row.top + top, 320.0, height);
    p.text(title, line(11.0, 22.0), Font::Body, Align::Left, t.text);
    p.text(
        hint,
        line(33.0, 18.0),
        Font::Small,
        Align::Left,
        t.secondary,
    );
}

/// `position`: 0 = off, 1 = on, in between while moving.
fn switch(p: &Painter, t: &Theme, row: Area, position: f32) {
    let middle = (row.top + row.bottom) / 2.0;
    let a = area(row.right - PADDING - 40.0, middle - 10.0, 40.0, 20.0);
    p.outline(a, 10.0, 1.0, t.control);
    p.fill(a, 10.0, faded(t.accent, position));
    let x = a.left + 10.0 + position * 20.0;
    p.circle(x, middle, 6.0, faded(t.control, 1.0 - position));
    p.circle(x, middle, 6.0, faded(t.on_accent, position));
}

/// Menu with the apps that are open right now, plus a file dialog for everything else.
fn choose_app(hwnd: HWND) {
    const BROWSE: usize = 1;
    const FIRST_APP: usize = 100;
    let config = config::current();
    let apps: Vec<String> = window::open_programs()
        .into_iter()
        .filter(|name| !config.excludes(name))
        .collect();
    let chosen = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, name) in apps.iter().enumerate() {
            // A single "&" would underline the next letter.
            let name = HSTRING::from(name.replace('&', "&&"));
            let _ = AppendMenuW(menu, MF_STRING, FIRST_APP + i, &name);
        }
        if !apps.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        let _ = AppendMenuW(menu, MF_STRING, BROWSE, w!("Browse..."));
        let scale = window::scale(hwnd);
        let mut p = POINT {
            x: (ADD_BUTTON.right * scale) as i32,
            y: ((ADD_BUTTON.bottom + 4.0) * scale) as i32,
        };
        let _ = ClientToScreen(hwnd, &mut p);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTALIGN;
        let chosen = TrackPopupMenuEx(menu, flags.0, p.x, p.y, hwnd, None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    };
    let entry = match chosen {
        0 => return,
        BROWSE => match browse(hwnd) {
            Ok(path) => path,
            // Also when cancelled.
            Err(_) => return,
        },
        id => apps[id - FIRST_APP].clone(),
    };
    with(|s| {
        if s.config.exclude(&entry) {
            s.scroll_to(s.config.excluded.len() - 1);
            s.save();
        }
    });
}

fn browse(hwnd: HWND) -> Result<String> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("Apps"),
            pszSpec: w!("*.exe"),
        }])?;
        dialog.Show(Some(hwnd))?;
        let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0 as _));
        Ok(path?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_hit_the_right_item() {
        assert_eq!(item_at(100.0, 110.0, 0, 0.0), Some(Item::Shake));
        assert_eq!(item_at(100.0, 220.0, 0, 0.0), Some(Item::Size));
        assert_eq!(item_at(100.0, 340.0, 0, 0.0), None);
        assert_eq!(item_at(100.0, 340.0, 5, 0.0), Some(Item::App(0)));
        assert_eq!(item_at(100.0, 340.0, 5, 80.0), Some(Item::App(2)));
        // Scrolled rows must not react outside of the list.
        assert_eq!(item_at(100.0, 480.0, 9, 0.0), Some(Item::Autostart));
        assert_eq!(item_at(5.0, 110.0, 0, 0.0), None);
    }

    #[test]
    fn slider_positions_match_values() {
        assert_eq!(value_at(TRACK_LEFT - 50.0, &SENSITIVITY, 1.0), 1.0);
        assert_eq!(value_at(TRACK_LEFT + 999.0, &SENSITIVITY, 1.0), 10.0);
        for value in [2.0, 2.5, 4.0, 7.5, 8.0] {
            let x = TRACK_LEFT + fraction(value, &CURSOR_SIZE) * TRACK_WIDTH;
            assert_eq!(value_at(x, &CURSOR_SIZE, SIZE_STEP), value);
        }
    }

    #[test]
    fn tab_visits_everything_and_comes_back() {
        for (apps, sliders, stops) in [(3, true, 8), (0, true, 7), (0, false, 5)] {
            for backwards in [false, true] {
                let mut item = Item::Shake;
                for step in 1..=stops {
                    item = next_focus(item, backwards, apps, sliders);
                    assert_eq!(item == Item::Shake, step == stops);
                }
            }
        }
        assert_eq!(next_focus(Item::App(2), false, 3, true), Item::Autostart);
    }

    #[test]
    fn layout_does_not_overlap() {
        let blocks = [
            INTRO,
            CURSOR_TITLE,
            CURSOR_PANEL,
            APPS_TITLE,
            APPS_PANEL,
            GENERAL_PANEL,
            FOOTER,
        ];
        assert!(blocks.windows(2).all(|b| b[0].bottom <= b[1].top));
        const { assert!(FOOTER.bottom < HEIGHT) };
        assert_eq!(SIZE_ROW.bottom, CURSOR_PANEL.bottom);
        assert_eq!(AUTOSTART_ROW.bottom, TRAY_ROW.top);
        assert_eq!(TRAY_ROW.bottom, GENERAL_PANEL.bottom);
    }
}
