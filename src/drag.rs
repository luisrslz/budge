//! Worker thread that moves and resizes windows, at most once per screen refresh. It sleeps
//! while nothing is being dragged.

use crate::geometry::{
    Corner, Grab, Point, Rect, Size, at_top_edge, clamp_to_monitors, main_monitor, nudge_onto,
};
use crate::native::{NativeMove, tap_unused_key};
use crate::window;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, IsWindow, SM_CXDRAG, SetForegroundWindow,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Move,
    Resize,
}

/// Things to do with a window that need no dragging.
#[derive(Clone, Copy)]
pub enum Command {
    Minimize,
    ToggleMaximized,
}

enum Event {
    Pressed(Mode, isize, Point),
    Moved,
    Released(Point),
    Cancelled,
    Command(Command, isize),
}

/// Latest cursor position. Mice report up to 8000 times per second; only the newest counts.
#[derive(Default)]
struct Latest {
    position: AtomicU64,
    queued: AtomicBool,
}

impl Latest {
    fn store(&self, p: Point) {
        let packed = u64::from(p.x as u32) << 32 | u64::from(p.y as u32);
        self.position.store(packed, Ordering::Release);
    }

    fn load(&self) -> Point {
        let packed = self.position.load(Ordering::Acquire);
        Point {
            x: (packed >> 32) as u32 as i32,
            y: packed as u32 as i32,
        }
    }
}

/// The hook's end of the connection. Nothing in here blocks.
pub struct Mouse {
    events: Sender<Event>,
    latest: Arc<Latest>,
}

impl Mouse {
    pub fn pressed(&self, mode: Mode, hwnd: HWND, p: Point) {
        self.latest.store(p);
        let _ = self.events.send(Event::Pressed(mode, hwnd.0 as isize, p));
    }

    pub fn moved(&self, p: Point) {
        self.latest.store(p);
        if !self.latest.queued.swap(true, Ordering::AcqRel) {
            let _ = self.events.send(Event::Moved);
        }
    }

    pub fn released(&self, p: Point) {
        let _ = self.events.send(Event::Released(p));
    }

    pub fn cancel(&self) {
        let _ = self.events.send(Event::Cancelled);
    }

    pub fn command(&self, command: Command, hwnd: HWND) {
        let event = Event::Command(command, hwnd.0 as isize);
        let _ = self.events.send(event);
    }
}

pub fn start() -> std::io::Result<Mouse> {
    let (events, receiver) = channel();
    let latest = Arc::new(Latest::default());
    let mouse = Mouse {
        events,
        latest: latest.clone(),
    };
    std::thread::Builder::new()
        .name("drag".into())
        .spawn(move || run(&receiver, &latest))?;
    Ok(mouse)
}

fn run(events: &Receiver<Event>, latest: &Latest) {
    let mut drag: Option<Running> = None;
    while let Ok(event) = events.recv() {
        match event {
            Event::Pressed(mode, hwnd, p) => {
                keep_start_menu_closed();
                drag = Running::begin(mode, HWND(hwnd as *mut _), p);
            }
            Event::Moved => {
                latest.queued.store(false, Ordering::Release);
                if let Some(running) = &mut drag {
                    // Wait for the next frame, whatever the refresh rate is.
                    let next_frame = || unsafe { DwmFlush() };
                    match running {
                        Running::Native(native) => {
                            // Windows looks up the cursor itself, and it only gets there after
                            // the hook has reported it.
                            let _ = next_frame();
                            native.moved(latest.load());
                        }
                        Running::Own(d) => {
                            if d.update(latest.load()).is_none() {
                                drag = None;
                            }
                            let _ = next_frame();
                        }
                    }
                }
            }
            Event::Released(p) => {
                let own = match drag.take() {
                    Some(Running::Own(d)) => Some(d),
                    Some(Running::Native(native)) => native
                        .finish()
                        .filter(|(_, from)| *from != p)
                        .and_then(|(hwnd, from)| Drag::begin(Mode::Move, hwnd, from)),
                    None => None,
                };
                if let Some(mut d) = own
                    && d.update(p).is_some()
                {
                    d.snap(p);
                }
            }
            Event::Cancelled => drag = None,
            Event::Command(command, hwnd) => {
                keep_start_menu_closed();
                let hwnd = HWND(hwnd as *mut _);
                match command {
                    Command::Minimize => window::minimize(hwnd),
                    Command::ToggleMaximized => window::toggle_maximized(hwnd),
                }
            }
        }
    }
}

/// Windows opens the Start menu when the Win key is released and no other key was pressed in
/// between. It never saw our click.
fn keep_start_menu_closed() {
    tap_unused_key();
}

enum Action {
    Move(Grab),
    Resize {
        corner: Corner,
        start: Rect,
        min: Size,
    },
}

/// Moving is left to Windows wherever possible; resizing from anywhere is something it does not
/// offer.
enum Running {
    Native(NativeMove),
    Own(Drag),
}

impl Running {
    fn begin(mode: Mode, hwnd: HWND, from: Point) -> Option<Self> {
        let _ = unsafe { SetForegroundWindow(hwnd) };
        if mode == Mode::Move
            && let Some(native) = NativeMove::start(hwnd, from)
        {
            return Some(Self::Native(native));
        }
        Drag::begin(mode, hwnd, from).map(Self::Own)
    }
}

struct Drag {
    hwnd: HWND,
    from: Point,
    /// Position before the drag.
    start: Rect,
    monitors: Vec<Rect>,
    action: Action,
    /// Still maximized; restored once the cursor has really moved.
    maximized: bool,
    was_maximized: bool,
    last: Option<Rect>,
}

impl Drag {
    fn begin(mode: Mode, hwnd: HWND, from: Point) -> Option<Self> {
        let start = window::rect(hwnd)?;
        let maximized = window::is_maximized(hwnd);
        let action = match mode {
            Mode::Move => Action::Move(Grab::new(&start, from)),
            Mode::Resize if window::is_resizable(hwnd) => Action::Resize {
                corner: Corner::nearest(&start, from),
                start,
                min: window::min_size(hwnd),
            },
            Mode::Resize => return None,
        };
        Some(Self {
            hwnd,
            from,
            start,
            monitors: window::monitors(),
            action,
            maximized,
            was_maximized: maximized,
            last: None,
        })
    }

    /// Returns None once the window is gone or cannot be moved.
    fn update(&mut self, p: Point) -> Option<()> {
        if !unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            return None;
        }
        let p = clamp_to_monitors(p, &self.monitors);
        if self.maximized {
            let threshold = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(4) * 2;
            if (p.x - self.from.x).abs().max((p.y - self.from.y).abs()) < threshold {
                return Some(());
            }
            self.restore(p)?;
            self.maximized = false;
        }
        match self.action {
            Action::Move(grab) => self.move_window(&grab, p),
            Action::Resize { corner, start, min } => {
                let target = corner.resize(&start, self.from, p, min);
                self.resize_window(corner, target)
            }
        }
    }

    /// Dropped at the top of the screen: maximize, like Windows does with title bars.
    fn snap(&self, p: Point) -> Option<()> {
        let p = clamp_to_monitors(p, &self.monitors);
        let moved = self.last.is_some() && p != self.from;
        if !matches!(self.action, Action::Move(_))
            || !moved
            || !at_top_edge(p, &self.monitors)
            || !window::is_maximizable(self.hwnd)
            || !window::snapping_enabled()
        {
            return None;
        }
        // The monitor under the cursor counts, even if most of the window is on another one.
        let cursor = Rect::at(p.x, p.y, Size { w: 1, h: 1 });
        let monitor = main_monitor(&cursor, &self.monitors)?;
        let current = window::rect(self.hwnd)?;
        let there = nudge_onto(current, monitor, &self.monitors);
        if there != current {
            window::move_to(self.hwnd, &there);
            window::settle(self.hwnd);
        }
        let restore =
            if !self.was_maximized && main_monitor(&self.start, &self.monitors) == Some(monitor) {
                self.start
            } else {
                window::rect(self.hwnd)?
            };
        window::maximize(self.hwnd, &restore).then_some(())
    }

    fn move_window(&mut self, grab: &Grab, p: Point) -> Option<()> {
        // A second round follows only if the window changed its size on a monitor with
        // another DPI and now sits wrong under the cursor.
        for _ in 0..2 {
            let target = grab.target(p, window::rect(self.hwnd)?.size(), &self.monitors);
            if self.last == Some(target) {
                break;
            }
            if !window::move_to(self.hwnd, &target) {
                return None;
            }
            self.last = Some(target);
            if !window::settle(self.hwnd) {
                break;
            }
        }
        Some(())
    }

    fn resize_window(&mut self, corner: Corner, target: Rect) -> Option<()> {
        if self.last == Some(target) {
            return Some(());
        }
        if !window::place(self.hwnd, &target) {
            return None;
        }
        self.last = Some(target);
        if window::settle(self.hwnd) {
            // Some programs only accept certain sizes. Keep the opposite corner in place.
            let actual = window::rect(self.hwnd)?;
            let anchored = corner.with_size(&target, actual.size());
            if actual != anchored {
                window::move_to(self.hwnd, &anchored);
            }
        }
        Some(())
    }

    fn restore(&mut self, p: Point) -> Option<()> {
        match &mut self.action {
            Action::Move(grab) => {
                let target = grab.scaled(window::normal_size(self.hwnd)?).rect_at(p);
                if !window::restore_to(self.hwnd, &target) {
                    return None;
                }
                *grab = grab.scaled(window::rect(self.hwnd)?.size());
            }
            Action::Resize { start, .. } => {
                // Start from the full size, so nothing jumps. The frame of a maximized window
                // sticks out of the screen; keep the title bar reachable.
                start.top = start.top.max(window::work_area(self.hwnd)?.top);
                if !window::restore_to(self.hwnd, start) {
                    return None;
                }
            }
        }
        Some(())
    }
}
