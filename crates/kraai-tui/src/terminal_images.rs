use std::collections::{BTreeMap, HashMap, HashSet};

use base64::Engine;
use ratatui::layout::{Position, Rect, Size};

use crate::glyphs::Sprite;

const CHUNK: usize = 4096;
const BUDGET: usize = 64 << 20;

#[derive(Clone, Copy)]
pub(crate) struct Image {
    id: u32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl Image {
    fn bytes(self) -> usize {
        4 * self.width.unsigned_abs() as usize * self.height.unsigned_abs() as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pixels {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl Pixels {
    pub(crate) fn overlap(self, other: Self) -> Option<Self> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let width = (self.x + self.width).min(other.x + other.width) - x;
        let height = (self.y + self.height).min(other.y + other.height) - y;
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }
}

/// Uploads each picture once over the kitty graphics protocol, then only says where it goes.
#[derive(Default)]
pub(crate) struct TerminalImages {
    screen: Size,
    origin: Position,
    cell: Size,
    images: HashMap<String, Image>,
    bytes: usize,
    last_id: u16,
    shown: BTreeMap<(u32, u32), String>,
    next: BTreeMap<(u32, u32), String>,
    out: String,
}

impl TerminalImages {
    pub(crate) fn begin(&mut self, screen: Size, origin: Position, cell: Size) {
        if cell != self.cell {
            self.out = self.free();
            self.cell = cell;
        }
        if screen != self.screen || origin != self.origin {
            let hidden = self.hide();
            self.out.push_str(&hidden);
            self.screen = screen;
            self.origin = origin;
        }
    }

    pub(crate) fn image(
        &mut self,
        key: &str,
        draw: impl FnOnce() -> Option<Sprite>,
    ) -> Option<Image> {
        if let Some(image) = self.images.get(key) {
            return Some(*image);
        }
        let sprite = draw()?;
        let image = Image {
            id: self.unused_id(),
            width: i32::from(sprite.width),
            height: i32::from(sprite.height),
        };
        self.images.insert(key.to_owned(), image);
        self.bytes += image.bytes();
        let data = base64::engine::general_purpose::STANDARD.encode(sprite.png);
        let mut head = format!("a=t,q=2,f=100,i={},", image.id);
        let mut rest = data.as_str();
        while !rest.is_empty() {
            let (chunk, left) = rest.split_at(rest.len().min(CHUNK));
            let more = u8::from(!left.is_empty());
            self.out
                .push_str(&format!("\x1b_G{head}m={more};{chunk}\x1b\\"));
            head.clear();
            rest = left;
        }
        Some(image)
    }

    fn unused_id(&mut self) -> u32 {
        let process = (std::process::id() & 0x7fff) + 1;
        loop {
            self.last_id = self.last_id.wrapping_add(1);
            let id = (process << 16) + u32::from(self.last_id);
            if self.images.values().all(|image| image.id != id) {
                return id;
            }
        }
    }

    pub(crate) fn place(&mut self, image: Image, at: (i32, i32), layer: i32, clip: Pixels) {
        let whole = Pixels {
            x: at.0,
            y: at.1,
            width: image.width,
            height: image.height,
        };
        if let Some(part) = whole.overlap(clip) {
            let shape = format!(
                "x={},y={},w={},h={}",
                part.x - at.0,
                part.y - at.1,
                part.width,
                part.height
            );
            self.put(image, (part.x, part.y), layer, &shape);
        }
    }

    pub(crate) fn fill(&mut self, image: Image, cells: Rect, layer: i32) {
        let at = (
            i32::from(cells.x) * i32::from(self.cell.width),
            i32::from(cells.y) * i32::from(self.cell.height),
        );
        let shape = format!("c={},r={}", cells.width, cells.height);
        self.put(image, at, layer, &shape);
    }

    fn put(&mut self, image: Image, (x, y): (i32, i32), layer: i32, shape: &str) {
        let (width, height) = (i32::from(self.cell.width), i32::from(self.cell.height));
        if x < 0 || y < 0 || width == 0 || height == 0 {
            return;
        }
        let Some(slot) = (1..).find(|slot| !self.next.contains_key(&(image.id, *slot))) else {
            return;
        };
        let command = format!(
            "\x1b[{};{}H\x1b_Ga=p,q=2,C=1,i={},p={slot},z={layer},X={},Y={},{shape}\x1b\\",
            i32::from(self.origin.y) + y / height + 1,
            i32::from(self.origin.x) + x / width + 1,
            image.id,
            x % width,
            y % height,
        );
        self.next.insert((image.id, slot), command);
    }

    pub(crate) fn finish(&mut self) -> String {
        let mut frame = std::mem::take(&mut self.out);
        for (slot, command) in &self.next {
            if self.shown.get(slot) != Some(command) {
                frame.push_str(command);
            }
        }
        for (image, slot) in self.shown.keys() {
            if !self.next.contains_key(&(*image, *slot)) {
                frame.push_str(&remove(*image, *slot));
            }
        }
        self.shown = std::mem::take(&mut self.next);
        if self.bytes > BUDGET {
            let shown: HashSet<u32> = self.shown.keys().map(|(image, _)| *image).collect();
            frame.push_str(&self.discard(|image| !shown.contains(&image.id)));
        }
        frame
    }

    pub(crate) fn hide(&mut self) -> String {
        std::mem::take(&mut self.shown)
            .keys()
            .map(|(image, slot)| remove(*image, *slot))
            .collect()
    }

    pub(crate) fn free(&mut self) -> String {
        self.shown.clear();
        self.discard(|_| true)
    }

    fn discard(&mut self, unwanted: impl Fn(&Image) -> bool) -> String {
        let mut ids: Vec<_> = self
            .images
            .extract_if(|_, image| unwanted(image))
            .map(|(_, image)| image.id)
            .collect();
        self.bytes = self.images.values().map(|image| image.bytes()).sum();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| format!("\x1b_Ga=d,d=I,q=2,i={id}\x1b\\"))
            .collect()
    }
}

fn remove(image: u32, slot: u32) -> String {
    format!("\x1b_Ga=d,d=i,q=2,i={image},p={slot}\x1b\\")
}

#[cfg(test)]
mod tests;
