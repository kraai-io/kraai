use std::time::{Duration, Instant};

use super::view::PickerView;

const IMAGE_FRAME: Duration = Duration::from_millis(8);
const TEXT_FRAME: Duration = Duration::from_millis(16);
const LONGEST_STEP: f32 = 0.05;
const CURSOR_LAG: f32 = 0.022;

#[derive(Clone, Copy, Default)]
pub(in crate::app) struct Spring {
    pub(in crate::app) at: f32,
    speed: f32,
}

impl Spring {
    fn resting(at: f32) -> Self {
        Self { at, speed: 0.0 }
    }

    fn step(&mut self, to: f32, stiffness: f32, damping: f32, seconds: f32) -> bool {
        if (to - self.at).abs() < 0.002 && self.speed.abs() < 0.02 {
            *self = Self::resting(to);
            return false;
        }
        let slice = seconds / 4.0;
        for _ in 0..4 {
            let pull = stiffness * stiffness * (to - self.at);
            self.speed += (pull - 2.0 * damping * stiffness * self.speed) * slice;
            self.at += self.speed * slice;
        }
        true
    }
}

/// A list that turns under a fixed middle row. The bar runs ahead to the new row, then both
/// ride back to the middle together.
#[derive(Clone, Copy, Default)]
pub(in crate::app) struct Reel {
    pub(in crate::app) spring: Spring,
    pub(in crate::app) cursor: f32,
    to: f32,
    count: usize,
}

impl Reel {
    fn resting(at: usize, count: usize) -> Self {
        let at = at as f32;
        Self {
            spring: Spring::resting(at),
            cursor: 0.0,
            to: at,
            count,
        }
    }

    fn follow(&mut self, at: usize, count: usize) {
        let here = (self.to as isize).rem_euclid(count.max(1) as isize) as usize;
        if count != self.count || here != at {
            *self = Self::resting(at, count);
        }
    }

    fn step(&mut self, stiffness: f32, seconds: f32) -> bool {
        let moving = self.spring.step(self.to, stiffness, 0.86, seconds);
        let ahead = (self.to - self.spring.at).clamp(-1.5, 1.5);
        if (ahead - self.cursor).abs() < 0.002 {
            self.cursor = ahead;
            return moving;
        }
        self.cursor += (ahead - self.cursor) * (1.0 - (-seconds / CURSOR_LAG).exp());
        true
    }
}

#[derive(Clone, Copy)]
struct Bar {
    left: Spring,
    width: Spring,
}

impl Bar {
    fn resting((left, width): (u16, u16)) -> Self {
        Self {
            left: Spring::resting(f32::from(left)),
            width: Spring::resting(f32::from(width)),
        }
    }
}

#[derive(Default)]
pub(in crate::app) struct Motion {
    pub(in crate::app) reels: [Reel; 3],
    pub(in crate::app) open: [Spring; 2],
    bar: Option<Bar>,
    last: Option<Instant>,
    moving: bool,
    pub(in crate::app) smooth: bool,
}

impl Motion {
    pub(super) fn turn(&mut self, column: usize, rows: isize) {
        if let Some(reel) = self.reels.get_mut(column) {
            reel.to += rows as f32;
        }
    }

    pub(super) fn settle_sides(&mut self, view: &PickerView) {
        for (reel, side) in self.reels.iter_mut().skip(1).zip(&view.sides) {
            *reel = Reel::resting(side.chosen, side.items.len());
        }
    }

    pub(in crate::app) fn follow(&mut self, view: &PickerView) {
        let [models, efforts, limits] = &mut self.reels;
        let [effort, limit] = &view.sides;
        models.follow(view.row, view.rows.len());
        efforts.follow(effort.chosen, effort.items.len());
        limits.follow(limit.chosen, limit.items.len());
    }

    /// The left edge and the width of the bar in the column that has focus.
    pub(in crate::app) fn bar(&self, view: &PickerView) -> (f32, f32) {
        match self.bar.filter(|_| self.moving) {
            Some(bar) => (bar.left.at, bar.width.at),
            None => {
                let (left, width) = view.bars().get(view.column).copied().unwrap_or_default();
                (f32::from(left), f32::from(width))
            }
        }
    }

    pub(in crate::app) fn timeout(&self, now: Instant) -> Option<Duration> {
        let frame = if self.smooth { IMAGE_FRAME } else { TEXT_FRAME };
        self.moving.then(|| {
            self.last.map_or(Duration::ZERO, |last| {
                (last + frame).saturating_duration_since(now)
            })
        })
    }

    pub(in crate::app) fn start(&mut self) {
        if !self.moving {
            self.last = None;
            self.moving = true;
        }
    }

    pub(in crate::app) fn advance(
        &mut self,
        view: &PickerView,
        smooth: bool,
        now: Instant,
    ) -> bool {
        self.smooth = smooth;
        self.follow(view);
        let target = view.bars().get(view.column).copied().unwrap_or_default();
        let opened = |side: usize| f32::from(u8::from(view.column >= side));
        if !self.moving {
            self.bar = Some(Bar::resting(target));
            for (side, open) in (1..).zip(&mut self.open) {
                *open = Spring::resting(opened(side));
            }
        }
        if self.timeout(now) != Some(Duration::ZERO) {
            return false;
        }
        let seconds = self.last.map_or(IMAGE_FRAME.as_secs_f32(), |last| {
            now.saturating_duration_since(last)
                .as_secs_f32()
                .min(LONGEST_STEP)
        });
        self.last = Some(now);
        let (left, width) = target;
        let bar = self.bar.get_or_insert_with(|| Bar::resting(target));
        let mut moving = bar.left.step(f32::from(left), 20.0, 0.9, seconds);
        moving |= bar.width.step(f32::from(width), 20.0, 0.9, seconds);
        for (side, open) in (1..).zip(&mut self.open) {
            if smooth {
                moving |= open.step(opened(side), 15.0, 0.82, seconds);
            } else {
                *open = Spring::resting(opened(side));
            }
        }
        for (index, reel) in self.reels.iter_mut().enumerate() {
            if smooth {
                moving |= reel.step(if index == 0 { 19.0 } else { 17.0 }, seconds);
            } else {
                reel.spring = Spring::resting(reel.to);
                reel.cursor = 0.0;
            }
        }
        self.moving = moving;
        true
    }
}

#[cfg(test)]
mod tests;
