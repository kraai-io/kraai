use super::*;

#[test]
fn a_turned_reel_lets_the_bar_lead_and_both_come_to_rest_in_the_middle() {
    let mut reel = Reel::resting(2, 9);
    reel.to += 1.0;
    let mut lead: f32 = 0.0;
    let mut frames = 0;
    while reel.step(19.0, 0.008) {
        lead = lead.max(reel.cursor);
        frames += 1;
        assert!(frames < 200);
    }
    assert!(lead > 0.4, "{lead}");
    assert_eq!(reel.spring.at, 3.0);
    assert!(reel.cursor.abs() < 0.01);
}

#[test]
fn a_reel_keeps_turning_past_its_end_and_only_jumps_for_a_new_place() {
    let mut reel = Reel::resting(8, 9);
    reel.to += 1.0;
    reel.follow(0, 9);
    assert_eq!(reel.spring.at, 8.0);
    reel.follow(4, 9);
    assert_eq!(reel.spring.at, 4.0);
    reel.follow(4, 12);
    assert_eq!(reel.count, 12);
}
