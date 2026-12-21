//! Recognizes a shaken mouse: a long way travelled within a small area. Pure logic, called from
//! the mouse hook, so it only does a little arithmetic on a fixed number of samples.

use crate::geometry::Point;
use std::collections::VecDeque;

const WINDOW_MS: u64 = 600;
/// Fast mice send thousands of events per second; more samples would not add anything.
const SAMPLE_MS: u64 = 8;
const MAX_SAMPLES: usize = (WINDOW_MS / SAMPLE_MS) as usize + 2;

pub struct Detector {
    samples: VecDeque<(u64, Point)>,
    /// Screen scaling, 1.0 = 96 DPI.
    scale: f32,
    shaking: bool,
}

impl Detector {
    pub fn new(scale: f32) -> Self {
        Self {
            samples: VecDeque::with_capacity(MAX_SAMPLES + 1),
            scale,
            shaking: false,
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.shaking = false;
    }

    /// `sensitivity`: 1 (hard shaking) to 10 (slight shaking), 0 = off.
    pub fn is_shaking(&mut self, now_ms: u64, p: Point, sensitivity: u8) -> bool {
        if sensitivity == 0 {
            self.shaking = false;
            return false;
        }
        if let Some((last, _)) = self.samples.back()
            && now_ms.saturating_sub(*last) < SAMPLE_MS
        {
            return self.shaking;
        }
        self.samples.push_back((now_ms, p));
        while self.samples.len() > MAX_SAMPLES
            || self
                .samples
                .front()
                .is_some_and(|(t, _)| now_ms.saturating_sub(*t) > WINDOW_MS)
        {
            self.samples.pop_front();
        }

        let level = f32::from(sensitivity.min(10) - 1);
        let mut min_path = (1150.0 - 100.0 * level) * self.scale;
        let mut min_ratio = 5.5 - 0.35 * level;
        if self.shaking {
            // Easier to keep going than to start, otherwise the size would flutter.
            min_path *= 0.5;
            min_ratio *= 0.6;
        }
        let (path, diagonal) = self.measure();
        self.shaking = path >= min_path && path >= min_ratio * diagonal;
        self.shaking
    }

    fn measure(&self) -> (f32, f32) {
        let Some(&(_, first)) = self.samples.front() else {
            return (0.0, 0.0);
        };
        let (mut min, mut max, mut last, mut path) = (first, first, first, 0.0);
        for &(_, p) in &self.samples {
            path += ((p.x - last.x) as f32).hypot((p.y - last.y) as f32);
            min = Point {
                x: min.x.min(p.x),
                y: min.y.min(p.y),
            };
            max = Point {
                x: max.x.max(p.x),
                y: max.y.max(p.y),
            };
            last = p;
        }
        let diagonal = ((max.x - min.x) as f32).hypot((max.y - min.y) as f32);
        (path, diagonal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds one second of movement at 1000 events per second.
    fn detects(sensitivity: u8, path: impl Fn(f32) -> (f32, f32)) -> bool {
        let mut detector = Detector::new(1.0);
        (0..1000).any(|ms| {
            let (x, y) = path(ms as f32 / 1000.0);
            let p = Point {
                x: x as i32,
                y: y as i32,
            };
            detector.is_shaking(ms, p, sensitivity)
        })
    }

    fn wave(t: f32, hertz: f32) -> f32 {
        (t * hertz * std::f32::consts::TAU).sin()
    }

    #[test]
    fn shaking_is_detected() {
        assert!(detects(5, |t| (wave(t, 5.0) * 150.0, 0.0)));
        assert!(detects(5, |t| {
            let v = wave(t, 5.0) * 120.0;
            (v, v)
        }));
    }

    #[test]
    fn normal_movement_is_not() {
        assert!(!detects(5, |t| (t * 3000.0, t * 500.0)));
        // Back and forth once.
        assert!(!detects(5, |t| (wave(t, 1.0) * 800.0, 0.0)));
        // A circle.
        assert!(!detects(5, |t| {
            (wave(t, 1.5) * 300.0, wave(t + 1.0 / 6.0, 1.5) * 300.0)
        }));
        // Trembling hand.
        assert!(!detects(5, |t| (wave(t, 9.0) * 5.0, 0.0)));
    }

    #[test]
    fn sensitivity_matters_and_zero_disables() {
        let gentle = |t: f32| (wave(t, 3.0) * 100.0, 0.0);
        assert!(!detects(1, gentle));
        assert!(detects(10, gentle));
        assert!(!detects(0, |t| (wave(t, 6.0) * 300.0, 0.0)));
    }

    #[test]
    fn stops_when_the_mouse_slows_down() {
        let mut detector = Detector::new(1.0);
        let at = |x: f32| Point { x: x as i32, y: 0 };
        for ms in 0..800 {
            detector.is_shaking(ms, at(wave(ms as f32 / 1000.0, 6.0) * 200.0), 5);
        }
        assert!(detector.shaking);
        for ms in 800..1600 {
            detector.is_shaking(ms, at((ms - 800) as f32 / 4.0), 5);
        }
        assert!(!detector.shaking);
    }
}
