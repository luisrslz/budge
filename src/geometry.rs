//! Pure geometry in physical pixels. No Win32 calls, so everything here is unit-tested.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn at(x: i32, y: i32, size: Size) -> Self {
        Self {
            left: x,
            top: y,
            right: x + size.w,
            bottom: y + size.h,
        }
    }

    pub fn size(&self) -> Size {
        Size {
            w: self.right - self.left,
            h: self.bottom - self.top,
        }
    }

    pub fn covers(&self, other: &Rect) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    fn shifted(&self, dx: i32, dy: i32) -> Self {
        Self::at(self.left + dx, self.top + dy, self.size())
    }

    fn overlap(&self, other: &Rect) -> i64 {
        let w = self.right.min(other.right) - self.left.max(other.left);
        let h = self.bottom.min(other.bottom) - self.top.max(other.top);
        i64::from(w.max(0)) * i64::from(h.max(0))
    }

    fn clamp(&self, p: Point) -> Point {
        Point {
            x: p.x.max(self.left).min(self.right - 1),
            y: p.y.max(self.top).min(self.bottom - 1),
        }
    }
}

/// The hook reports where the cursor *would* go, which can lie outside every monitor.
pub fn clamp_to_monitors(p: Point, monitors: &[Rect]) -> Point {
    let distance = |q: Point| {
        let (dx, dy) = (i64::from(q.x - p.x), i64::from(q.y - p.y));
        dx * dx + dy * dy
    };
    monitors
        .iter()
        .map(|m| m.clamp(p))
        .min_by_key(|q| distance(*q))
        .unwrap_or(p)
}

/// Index of the monitor showing the largest part of `rect`. Windows uses the same rule to
/// decide which DPI a window gets.
pub fn main_monitor(rect: &Rect, monitors: &[Rect]) -> Option<usize> {
    let mut best = None;
    let mut best_area = 0;
    for (i, m) in monitors.iter().enumerate() {
        let area = rect.overlap(m);
        if area > best_area {
            best_area = area;
            best = Some(i);
        }
    }
    best
}

/// Whether `p` touches the upper end of the screen, with no other monitor above.
pub fn at_top_edge(p: Point, monitors: &[Rect]) -> bool {
    let contains = |m: &Rect, p: Point| m.clamp(p) == p;
    let above = Point { x: p.x, y: p.y - 1 };
    monitors.iter().any(|m| contains(m, p)) && !monitors.iter().any(|m| contains(m, above))
}

/// Where the cursor holds a window: an offset relative to the window size at that time.
#[derive(Clone, Copy, Debug)]
pub struct Grab {
    offset: Point,
    size: Size,
}

impl Grab {
    pub fn new(rect: &Rect, cursor: Point) -> Self {
        Self {
            offset: Point {
                x: cursor.x - rect.left,
                y: cursor.y - rect.top,
            },
            size: rect.size(),
        }
    }

    /// Same relative position inside a window of a different size.
    pub fn scaled(&self, size: Size) -> Self {
        let scale = |v: i32, from: i32, to: i32| {
            (f64::from(v) * f64::from(to) / f64::from(from.max(1))).round() as i32
        };
        Self {
            offset: Point {
                x: scale(self.offset.x, self.size.w, size.w),
                y: scale(self.offset.y, self.size.h, size.h),
            },
            size,
        }
    }

    pub fn rect_at(&self, cursor: Point) -> Rect {
        Rect::at(
            cursor.x - self.offset.x,
            cursor.y - self.offset.y,
            self.size,
        )
    }

    /// Target position for a window that currently measures `size`.
    ///
    /// Crossing to a monitor with another DPI resizes the window, and the new size alone can
    /// tip it back to the old monitor, which would make it flicker between both sizes. So the
    /// monitor is always chosen with the original size, and the window is nudged onto it.
    pub fn target(&self, cursor: Point, size: Size, monitors: &[Rect]) -> Rect {
        let rect = self.scaled(size).rect_at(cursor);
        if size == self.size {
            return rect;
        }
        match main_monitor(&self.rect_at(cursor), monitors) {
            Some(wanted) => nudge_onto(rect, wanted, monitors),
            None => rect,
        }
    }
}

/// Smallest shift towards the center of `monitors[wanted]` that makes it the main monitor.
pub fn nudge_onto(rect: Rect, wanted: usize, monitors: &[Rect]) -> Rect {
    if main_monitor(&rect, monitors) == Some(wanted) {
        return rect;
    }
    let m = &monitors[wanted];
    let dx = (m.left + m.right - rect.left - rect.right) / 2;
    let dy = (m.top + m.bottom - rect.top - rect.bottom) / 2;
    const STEPS: i64 = 4096;
    let shifted = |t: i64| {
        rect.shifted(
            (i64::from(dx) * t / STEPS) as i32,
            (i64::from(dy) * t / STEPS) as i32,
        )
    };
    let (mut lo, mut hi) = (0, STEPS);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if main_monitor(&shifted(mid), monitors) == Some(wanted) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    shifted(hi)
}

/// The corner being dragged. The opposite one stays in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corner {
    pub left: bool,
    pub top: bool,
}

impl Corner {
    pub fn nearest(rect: &Rect, p: Point) -> Self {
        Self {
            left: p.x - rect.left < rect.right - p.x,
            top: p.y - rect.top < rect.bottom - p.y,
        }
    }

    /// `rect` with a new size, keeping the opposite corner fixed.
    pub fn with_size(&self, rect: &Rect, size: Size) -> Rect {
        let x = if self.left {
            rect.right - size.w
        } else {
            rect.left
        };
        let y = if self.top {
            rect.bottom - size.h
        } else {
            rect.top
        };
        Rect::at(x, y, size)
    }

    pub fn resize(&self, start: &Rect, from: Point, to: Point, min: Size) -> Rect {
        let (dx, dy) = (to.x - from.x, to.y - from.y);
        let old = start.size();
        let size = Size {
            w: (old.w + if self.left { -dx } else { dx }).max(min.w),
            h: (old.h + if self.top { -dy } else { dy }).max(min.h),
        };
        self.with_size(start, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }
    const fn p(x: i32, y: i32) -> Point {
        Point { x, y }
    }
    /// 4K at 150 % next to Full HD at 100 %, vertically offset.
    const MONITORS: [Rect; 2] = [r(0, 0, 3840, 2160), r(3840, 471, 5760, 1551)];

    #[test]
    fn move_follows_cursor_exactly() {
        let rect = r(100, 100, 901, 701);
        let grab = Grab::new(&rect, p(333, 222));
        let moved = grab.target(p(343, 202), rect.size(), &MONITORS);
        assert_eq!(moved, r(110, 80, 911, 681));
    }

    #[test]
    fn grab_keeps_relative_position_when_restoring() {
        let grab = Grab::new(&r(0, 0, 3840, 2160), p(1920, 540)).scaled(Size { w: 1000, h: 800 });
        assert_eq!(grab.rect_at(p(2000, 600)), r(1500, 400, 2500, 1200));
    }

    /// Simulates Windows: the size depends on the main monitor. Sweeping slowly across the
    /// border must change the size exactly once and must settle at every step.
    fn sweep(start_on_4k: bool, grab_ratio: f64) {
        let sizes = [Size { w: 1200, h: 900 }, Size { w: 800, h: 600 }];
        let mut on = usize::from(!start_on_4k);
        let start_x = if start_on_4k { 1500 } else { 4500 };
        let start = Rect::at(start_x, 700, sizes[on]);
        let from = p(
            start.left + (f64::from(sizes[on].w) * grab_ratio) as i32,
            750,
        );
        let grab = Grab::new(&start, from);
        let mut switches = 0;
        for step in 0..3000 {
            let cursor = p(from.x + if start_on_4k { step } else { -step }, from.y);
            for round in 0..5 {
                let target = grab.target(cursor, sizes[on], &MONITORS);
                let now = main_monitor(&target, &MONITORS).unwrap();
                if now == on {
                    break;
                }
                assert!(round < 2, "flickers at cursor {cursor:?}");
                on = now;
                switches += 1;
            }
        }
        assert_eq!(switches, 1, "ratio {grab_ratio}, from 4K: {start_on_4k}");
    }

    #[test]
    fn dpi_change_does_not_flicker() {
        for ratio in [0.02, 0.25, 0.5, 0.75, 0.98] {
            sweep(true, ratio);
            sweep(false, ratio);
        }
    }

    #[test]
    fn cursor_is_clamped_to_nearest_monitor() {
        assert_eq!(clamp_to_monitors(p(-7, 50), &MONITORS), p(0, 50));
        assert_eq!(clamp_to_monitors(p(3850, 460), &MONITORS), p(3839, 460));
        assert_eq!(clamp_to_monitors(p(5000, 1700), &MONITORS), p(5000, 1550));
        assert_eq!(clamp_to_monitors(p(5, 5), &[]), p(5, 5));
    }

    #[test]
    fn top_edge() {
        assert!(at_top_edge(p(100, 0), &MONITORS));
        assert!(!at_top_edge(p(100, 1), &MONITORS));
        assert!(at_top_edge(p(4000, 471), &MONITORS));
        let stacked = [r(0, 0, 1920, 1080), r(0, 1080, 1920, 2160)];
        assert!(!at_top_edge(p(100, 1080), &stacked));
    }

    #[test]
    fn nearest_corner() {
        let rect = r(100, 100, 500, 400);
        let corner = |x, y| {
            let c = Corner::nearest(&rect, p(x, y));
            (c.left, c.top)
        };
        assert_eq!(corner(110, 110), (true, true));
        assert_eq!(corner(490, 110), (false, true));
        assert_eq!(corner(110, 390), (true, false));
        assert_eq!(corner(490, 390), (false, false));
    }

    #[test]
    fn resize_keeps_opposite_corner_even_at_minimum() {
        let start = r(100, 100, 500, 400);
        let min = Size { w: 200, h: 150 };
        let top_left = Corner {
            left: true,
            top: true,
        };
        assert_eq!(
            top_left.resize(&start, p(110, 110), p(60, 130), min),
            r(50, 120, 500, 400)
        );
        assert_eq!(
            top_left.resize(&start, p(110, 110), p(2000, 2000), min),
            r(300, 250, 500, 400)
        );
        let bottom_right = Corner {
            left: false,
            top: false,
        };
        assert_eq!(
            bottom_right.resize(&start, p(490, 390), p(-900, 420), min),
            r(100, 100, 300, 430)
        );
    }
}
