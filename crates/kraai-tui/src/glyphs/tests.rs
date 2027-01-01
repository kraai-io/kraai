use super::*;

fn alphas(sprite: &Sprite) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&sprite.png));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(
        (info.width, info.height),
        (u32::from(sprite.width), u32::from(sprite.height))
    );
    assert_eq!(info.color_type, png::ColorType::Rgba);
    pixels.chunks(4).map(|pixel| pixel[3]).collect()
}

#[test]
fn a_word_fills_its_cells_and_fades_with_its_alpha() {
    for cell in [Size::new(7, 15), Size::new(10, 21), Size::new(24, 50)] {
        let glyphs = Glyphs::new(cell).unwrap();
        let sprite = glyphs.word("Hxg", [200, 100, 50], 1.0).unwrap();
        assert_eq!((sprite.width, sprite.height), (cell.width * 3, cell.height));
        let solid = alphas(&sprite);
        assert_eq!(solid.iter().max(), Some(&255));
        let width = usize::from(sprite.width);
        assert!(solid[..width].iter().all(|alpha| *alpha == 0), "{cell:?}");
        for letter in 0..3 {
            let left = letter * usize::from(cell.width);
            assert!(solid.chunks(width).any(|row| {
                row[left..left + usize::from(cell.width)]
                    .iter()
                    .any(|alpha| *alpha > 128)
            }));
        }
        let faded = alphas(&glyphs.word("Hxg", [200, 100, 50], 0.5).unwrap());
        assert_eq!(faded.iter().max(), Some(&128));
    }
}

#[test]
fn only_single_width_letters_in_the_font_are_covered() {
    let glyphs = Glyphs::new(Size::new(10, 21)).unwrap();
    for (text, covered) in [
        ("", true),
        ("Claude Opus 5.6", true),
        ("$2 in, $10 out past 272k", true),
        ("Modèle β…", true),
        ("模型", false),
        ("fast 🚀", false),
    ] {
        assert_eq!(glyphs.covers(text), covered, "{text}");
    }
}

#[test]
fn an_odd_width_block_is_solid_to_its_edges() {
    let sprite = solid(3, 2, [1, 2, 3], 1.0).unwrap();
    assert_eq!(alphas(&sprite), [255; 6]);
}
