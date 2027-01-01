use std::time::{Duration, Instant};

use kraai_types::{ModelOptionDefinition, ModelOptionValue};
use ratatui::layout::Size;
use ratatui::style::Color;

use super::*;

fn priced(name: &str, steps: bool) -> kraai_runtime::Model {
    let mut options: Vec<ModelOptionDefinition> = serde_json::from_value(serde_json::json!([
        {"id":"reasoning_effort","label":"Reasoning effort","type":"choice","required":true,"choices":[{"id":"low","label":"low"},{"id":"medium","label":"medium"},{"id":"high","label":"high"},{"id":"max","label":"max"}]},
        {"id":"max_context","label":"Context window","type":"choice","required":false,"choices":[{"id":"272000","label":"272k","description":"$2 in, $10 out"},{"id":"1050000","label":"1.05M","description":"$4 in, $15 out past 272k"}]}
    ]))
    .unwrap();
    if !steps {
        options.truncate(1);
    }
    kraai_runtime::Model {
        id: name.to_lowercase(),
        name: name.into(),
        max_context: Some(1_050_000),
        price: Some("$1 in, $5 out".into()),
        options,
    }
}

fn open(names: &[(&str, &[&str])]) -> TestHarness {
    let mut harness = test_harness();
    harness.app.state.models.by_provider = names
        .iter()
        .map(|(provider, names)| {
            let models = names.iter().map(|name| priced(name, true)).collect();
            ((*provider).to_owned(), models)
        })
        .collect();
    if let Some((provider, [name, ..])) = names.first() {
        harness.app.state.models.selected_provider_id = Some((*provider).into());
        harness.app.state.models.selected_model_id = Some(name.to_lowercase());
    }
    harness.app.handle_command("model");
    harness
}

fn picker(harness: &TestHarness) -> Vec<String> {
    let rows = screen_rows(&harness.app.state, 70, 30);
    let top = rows
        .iter()
        .position(|row| row.starts_with("─ model"))
        .unwrap();
    rows[top + 1..top + 12].to_vec()
}

fn many() -> TestHarness {
    open(&[
        ("alpha", &["One", "Two", "Three", "Four", "Five", "Six"]),
        ("beta", &["Seven", "Eight", "Nine"]),
    ])
}

fn with_images(harness: &mut TestHarness) {
    let state = &mut harness.app.state;
    state.images.accepted = true;
    state.images.cell = Some(Size::new(10, 20));
    state.palette.colors.text = Some(Color::Rgb(220, 220, 220));
    state.palette.colors.background = Some(Color::Rgb(20, 20, 30));
}

fn frame(harness: &mut TestHarness) -> String {
    screen_rows(&harness.app.state, 90, 40);
    harness.app.picker_frame(Size::new(90, 40))
}

#[test]
fn the_list_loops_around_the_selected_model() {
    let mut harness = many();
    assert_eq!(
        picker(&harness),
        [
            "  Seven",
            "  Eight",
            "  Nine",
            "",
            "  alpha",
            "▌ One current   medium   272k    $2 in, $10 out",
            "  Two",
            "  Three",
            "  Four",
            "  Five",
            "  Six",
        ]
    );
    key(&mut harness, KeyCode::Up);
    assert!(picker(&harness)[5].starts_with("▌ Nine "));
    key(&mut harness, KeyCode::Down);
    assert!(picker(&harness)[5].starts_with("▌ One current "));
}

#[test]
fn a_short_list_shows_every_model_once() {
    let mut harness = open(&[("alpha", &["One", "Two"])]);
    for _ in 0..3 {
        let text = picker(&harness).join("\n");
        for word in ["alpha", "One", "Two"] {
            assert_eq!(text.matches(word).count(), 1, "{word} in {text}");
        }
        key(&mut harness, KeyCode::Down);
    }
}

#[test]
fn an_open_column_is_a_ring_with_each_choice_once() {
    let mut harness = many();
    let column = |harness: &TestHarness, from: usize, width: usize| {
        picker(harness)
            .iter()
            .map(|row| {
                row.chars()
                    .skip(from)
                    .take(width)
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    assert_eq!(column(&harness, 16, 7), ",,,,,medium,,,,,");
    key(&mut harness, KeyCode::Right);
    assert_eq!(column(&harness, 16, 7), ",,,,high,medium,low,max,,,");
    key(&mut harness, KeyCode::Down);
    assert_eq!(column(&harness, 16, 7), ",,,,medium,low,max,high,,,");
    key(&mut harness, KeyCode::Down);
    assert_eq!(column(&harness, 16, 7), ",,,,low,max,high,medium,,,");
    key(&mut harness, KeyCode::Right);
    assert_eq!(column(&harness, 25, 6), ",,,,,272k,1.05M,,,,");
    key(&mut harness, KeyCode::Right);
    key(&mut harness, KeyCode::Down);
    assert_eq!(column(&harness, 25, 6), ",,,,,1.05M,272k,,,,");
    let options = &harness.app.state.models.selected_options;
    assert_eq!(
        options.get("max_context"),
        Some(&ModelOptionValue::Choice("1050000".into()))
    );
    assert_eq!(
        options.get("reasoning_effort"),
        Some(&ModelOptionValue::Choice("max".into()))
    );
    key(&mut harness, KeyCode::Left);
    key(&mut harness, KeyCode::Left);
    assert_eq!(harness.app.state.sheet.column, 0);
}

#[test]
fn a_column_with_nothing_to_choose_is_skipped() {
    let mut harness = open(&[("alpha", &["One"])]);
    harness
        .app
        .state
        .models
        .by_provider
        .insert("alpha".into(), vec![priced("One", false)]);
    assert!(picker(&harness)[5].ends_with("1.05M   $1 in, $5 out"));
    key(&mut harness, KeyCode::Right);
    key(&mut harness, KeyCode::Right);
    assert_eq!(harness.app.state.sheet.column, 1);
    type_text(&mut harness, "o");
    assert_eq!(harness.app.state.sheet.column, 0);
}

#[test]
fn hints_and_the_status_line_stay_hidden_but_errors_show() {
    let mut harness = many();
    let rendered = screen(&harness.app.state, 100, 30);
    for hidden in ["select", "esc", "tokens", "1,050,000", "272,000"] {
        assert!(!rendered.contains(hidden), "{hidden} in {rendered}");
    }
    harness.app.set_error("Provider is down".into());
    assert!(screen(&harness.app.state, 100, 30).contains("Provider is down"));
    key(&mut harness, KeyCode::Esc);
    key(&mut harness, KeyCode::Esc);
    assert!(screen(&harness.app.state, 100, 30).contains("/272,000"));
}

#[test]
fn the_picker_fits_any_screen() {
    for (width, height) in [(1, 1), (3, 2), (10, 4), (20, 6), (34, 9), (200, 60)] {
        for images in [false, true] {
            let mut harness = many();
            if images {
                with_images(&mut harness);
            }
            key(&mut harness, KeyCode::Right);
            screen_rows(&harness.app.state, width, height);
            harness.app.picker_frame(Size::new(width, height));
        }
    }
}

#[test]
fn a_long_name_is_cut_so_the_choices_stay_on_a_narrow_screen() {
    let name = "A model whose name is far too long";
    let mut harness = open(&[("alpha", &[name, "Two"])]);
    let row = |harness: &TestHarness| {
        let rows = screen_rows(&harness.app.state, 40, 30);
        rows.into_iter().find(|row| row.starts_with('▌')).unwrap()
    };
    assert!(row(&harness).ends_with(" medium   272k"));
    assert!(row(&harness).contains("… current "));
    key(&mut harness, KeyCode::Right);
    key(&mut harness, KeyCode::Up);
    assert!(row(&harness).ends_with(" high     272k"));
    assert!(
        screen_rows(&harness.app.state, 90, 30)
            .iter()
            .any(|row| row.contains(&format!("{name} current   high")))
    );
}

#[test]
fn without_images_a_key_lands_in_the_next_frame_and_only_the_bar_slides() {
    let mut harness = many();
    let start = Instant::now();
    harness.app.state.advance_model_picker(start);
    key(&mut harness, KeyCode::Down);
    let pressed = picker(&harness);
    assert!(pressed[5].starts_with("▌ Two "));
    for step in 1..20 {
        let now = start + Duration::from_millis(16 * step);
        harness.app.state.advance_model_picker(now);
        assert_eq!(picker(&harness), pressed);
    }
    assert_eq!(harness.app.state.sheet.motion.timeout(start), None);

    key(&mut harness, KeyCode::Right);
    let mut frames = 0;
    let mut now = start + Duration::from_secs(1);
    while harness.app.state.sheet.motion.timeout(now).is_some() {
        harness.app.state.advance_model_picker(now);
        now += Duration::from_millis(16);
        frames += 1;
    }
    assert!((5..60).contains(&frames), "{frames} frames");
}

#[test]
fn images_replace_the_text_then_move_in_small_frames_and_settle() {
    let mut harness = many();
    with_images(&mut harness);
    assert_eq!(picker(&harness).join(""), "");
    let mut now = Instant::now();
    harness.app.state.advance_model_picker(now);
    let first = frame(&mut harness);
    assert!(first.contains("a=t,") && first.contains("a=p,"));
    assert_eq!(frame(&mut harness), "");

    for code in [KeyCode::Down, KeyCode::Right, KeyCode::Down, KeyCode::Right] {
        key(&mut harness, code);
        let mut frames = 0;
        while harness.app.state.sheet.motion.timeout(now).is_some() {
            harness.app.state.advance_model_picker(now);
            let size = frame(&mut harness).len();
            assert!(size < 24 * 1024, "{size} bytes");
            now += Duration::from_millis(8);
            frames += 1;
        }
        assert!((20..200).contains(&frames), "{frames} frames for {code:?}");
        assert_eq!(frame(&mut harness), "");
    }
    let hidden = {
        key(&mut harness, KeyCode::Esc);
        frame(&mut harness)
    };
    assert!(hidden.contains("a=d,d=i,") && !hidden.contains("a=p,"));
    assert_eq!(frame(&mut harness), "");
}

#[test]
fn names_the_font_cannot_draw_and_open_errors_use_text() {
    let mut harness = open(&[("alpha", &["模型"])]);
    with_images(&mut harness);
    assert!(picker(&harness).join("").contains('模'));
    assert_eq!(frame(&mut harness), "");

    let mut harness = many();
    with_images(&mut harness);
    harness.app.state.advance_model_picker(Instant::now());
    assert_ne!(frame(&mut harness), "");
    harness.app.set_error("Provider is down".into());
    harness.app.open_error();
    assert!(frame(&mut harness).starts_with("\x1b_Ga=d,d=i,"));
}

#[test]
fn a_refreshed_list_jumps_to_the_model_without_spinning() {
    let mut harness = many();
    with_images(&mut harness);
    let now = Instant::now();
    harness.app.state.advance_model_picker(now);
    key(&mut harness, KeyCode::Down);
    harness.app.state.models.by_provider.remove("beta");
    harness
        .app
        .state
        .advance_model_picker(now + Duration::from_millis(50));
    let view = harness.app.state.picker_view().unwrap();
    let [models, ..] = &harness.app.state.sheet.motion.reels;
    assert_eq!(models.spring.at, view.row as f32);
}
