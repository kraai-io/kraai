use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use ratatui::layout::Size;

use crate::components::display_width;

const FONT: &[u8] = include_bytes!("../assets/JetBrainsMono-Regular.ttf");
const SHADES: u8 = 15;

pub(crate) struct Sprite {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) png: Vec<u8>,
}

pub(crate) struct Glyphs {
    font: FontRef<'static>,
    cell: Size,
    scale: PxScale,
    baseline: f32,
}

impl Glyphs {
    pub(crate) fn new(cell: Size) -> Option<Self> {
        let font = FontRef::try_from_slice(FONT).ok()?;
        let em = font.units_per_em()?;
        let advance = font.h_advance_unscaled(font.glyph_id('m')) / em;
        let line = font.height_unscaled() / em;
        let size = (f32::from(cell.height) / line)
            .min(f32::from(cell.width) / advance * 1.04)
            .round();
        let scale = PxScale::from(size * line);
        let scaled = font.as_scaled(scale);
        let baseline = (scaled.ascent() + (f32::from(cell.height) - scaled.height()) / 2.0).round();
        Some(Self {
            font,
            cell,
            scale,
            baseline,
        })
    }

    pub(crate) fn covers(&self, text: &str) -> bool {
        display_width(text) == text.chars().count()
            && text.chars().all(|ch| self.font.glyph_id(ch).0 != 0)
    }

    pub(crate) fn word(&self, text: &str, color: [u8; 3], alpha: f32) -> Option<Sprite> {
        let columns = u16::try_from(text.chars().count()).ok()?;
        let width = columns.checked_mul(self.cell.width)?;
        let mut shades = vec![0_u8; usize::from(width) * usize::from(self.cell.height)];
        let mut left = 0.0;
        for ch in text.chars() {
            let glyph = self
                .font
                .glyph_id(ch)
                .with_scale_and_position(self.scale, point(left, self.baseline));
            left += f32::from(self.cell.width);
            let Some(outline) = self.font.outline_glyph(glyph) else {
                continue;
            };
            let bounds = outline.px_bounds();
            outline.draw(|x, y, cover| {
                let x = bounds.min.x as i32 + x as i32;
                let y = bounds.min.y as i32 + y as i32;
                if (0..i32::from(width)).contains(&x)
                    && (0..i32::from(self.cell.height)).contains(&y)
                    && let Some(shade) = shades.get_mut((y * i32::from(width) + x) as usize)
                {
                    *shade = (*shade).max((cover * f32::from(SHADES)).round() as u8);
                }
            });
        }
        encode(width, self.cell.height, &shades, color, alpha)
    }
}

pub(crate) fn solid(width: u16, height: u16, color: [u8; 3], alpha: f32) -> Option<Sprite> {
    let shades = vec![SHADES; usize::from(width) * usize::from(height)];
    encode(width, height, &shades, color, alpha)
}

fn encode(width: u16, height: u16, shades: &[u8], color: [u8; 3], alpha: f32) -> Option<Sprite> {
    let rows = shades.chunks(usize::from(width.max(1)));
    let packed: Vec<u8> = rows
        .flat_map(|row| row.chunks(2))
        .map(|pair| match *pair {
            [left, right] => left << 4 | right,
            [left] => left << 4,
            _ => 0,
        })
        .collect();
    let alphas = (0..=SHADES)
        .map(|shade| (f32::from(shade) / f32::from(SHADES) * alpha * 255.0).round() as u8)
        .collect::<Vec<_>>();
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, u32::from(width), u32::from(height));
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Four);
    encoder.set_compression(png::Compression::High);
    encoder.set_palette(color.repeat(alphas.len()));
    encoder.set_trns(alphas);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&packed).ok()?;
    writer.finish().ok()?;
    Some(Sprite { width, height, png })
}

#[cfg(test)]
mod tests;
