use super::*;

const CELL: Size = Size::new(10, 20);

fn sprite(width: u16, bytes: usize) -> Option<Sprite> {
    Some(Sprite {
        width,
        height: 20,
        png: vec![7; bytes],
    })
}

fn clip() -> Pixels {
    Pixels {
        x: 0,
        y: 0,
        width: 100,
        height: 60,
    }
}

fn ready() -> TerminalImages {
    let mut images = TerminalImages::default();
    images.begin(Size::new(80, 24), Position::new(0, 10), CELL);
    images
}

#[test]
fn a_picture_is_uploaded_once_and_only_moves_after_that() {
    let mut images = ready();
    let image = images.image("word", || sprite(30, 9000)).unwrap();
    images.place(image, (20, 25), 2, clip());
    let first = images.finish();
    assert_eq!(first.matches("a=t,").count(), 1);
    assert!(first.matches("m=1;").count() >= 2);
    assert_eq!(first.matches("m=0;").count(), 1);
    assert!(first.contains("\x1b[12;3H\x1b_Ga=p,"));
    assert!(first.contains("X=0,Y=5,x=0,y=0,w=30,h=20"));

    let image = images.image("word", || None).unwrap();
    images.place(image, (20, 26), 2, clip());
    let moved = images.finish();
    assert!(!moved.contains("a=t,"));
    assert!(moved.contains("X=0,Y=6,"));
    assert!(moved.len() < 100);

    let image = images.image("word", || None).unwrap();
    images.place(image, (20, 26), 2, clip());
    assert_eq!(images.finish(), "");
    assert_eq!(images.finish().matches("a=d,d=i,").count(), 1);
}

#[test]
fn pictures_are_cut_at_the_edge_and_left_out_past_it() {
    let mut images = ready();
    let image = images.image("word", || sprite(30, 9)).unwrap();
    images.place(image, (90, -5), 2, clip());
    images.place(image, (100, 0), 2, clip());
    images.place(image, (0, 60), 2, clip());
    let frame = images.finish();
    assert_eq!(frame.matches("a=p,").count(), 1);
    assert!(frame.contains("x=0,y=5,w=10,h=15"));
}

#[test]
fn the_same_picture_can_show_in_two_places() {
    let mut images = ready();
    let image = images.image("word", || sprite(30, 9)).unwrap();
    images.place(image, (0, 0), 2, clip());
    images.place(image, (0, 40), 2, clip());
    let frame = images.finish();
    assert!(frame.contains(",p=1,") && frame.contains(",p=2,"));
}

#[test]
fn a_moved_screen_places_everything_again_and_a_new_cell_size_uploads_again() {
    let mut images = ready();
    let mut draw = |screen, cell| {
        images.begin(screen, Position::new(0, 10), cell);
        let image = images.image("word", || sprite(30, 9)).unwrap();
        images.place(image, (0, 0), 2, clip());
        images.finish()
    };
    draw(Size::new(80, 24), CELL);
    assert_eq!(draw(Size::new(80, 24), CELL), "");
    let resized = draw(Size::new(90, 24), CELL);
    assert!(!resized.contains("a=t,") && resized.contains("a=p,"));
    let zoomed = draw(Size::new(90, 24), Size::new(12, 24));
    assert!(zoomed.starts_with("\x1b_Ga=d,d=I,"));
    assert!(zoomed.contains("a=t,") && zoomed.contains("a=p,"));
}

#[test]
fn hiding_keeps_the_upload_and_freeing_drops_it() {
    let mut images = ready();
    let image = images.image("word", || sprite(30, 9)).unwrap();
    images.place(image, (0, 0), 2, clip());
    images.finish();
    assert_eq!(images.hide().matches("d=i,").count(), 1);
    assert_eq!(images.hide(), "");
    assert!(images.image("word", || None).is_some());
    assert_eq!(images.free().matches("d=I,").count(), 1);
    assert!(images.image("word", || None).is_none());
}

#[test]
fn past_the_budget_only_hidden_pictures_are_dropped() {
    let mut images = ready();
    let kept = images.image("kept", || sprite(30, 9)).unwrap();
    let mut ids = HashSet::from([kept.id]);
    let mut dropped = 0;
    for word in 0..2000 {
        let image = images
            .image(&format!("word {word}"), || sprite(1000, 9))
            .unwrap();
        assert!(ids.insert(image.id));
        images.place(kept, (0, 0), 2, clip());
        images.place(image, (0, 20), 2, clip());
        dropped += images.finish().matches("d=I,").count();
        assert!(images.bytes <= BUDGET + image.bytes());
    }
    assert!(dropped > 1000);
    assert!(images.image("kept", || None).is_some());
    assert!(images.image("word 1999", || None).is_some());
    assert!(images.image("word 0", || None).is_none());
}
