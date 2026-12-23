use super::*;
use Kind::{Down, Move, Up};

const LEFT_DOWN: Output = (Down(LEFT), 32768, 32768);
const LEFT_UP: Output = (Up(LEFT), 32768, 32768);
const CLICK: [Output; 2] = [LEFT_DOWN, LEFT_UP];
const RIGHT_CLICK: [Output; 2] = [(Down(RIGHT), 32768, 32768), (Up(RIGHT), 32768, 32768)];

fn pad() -> Gesture {
    let mut g = Gesture::new();
    g.configure(1600., 900., 10., 50., 300);
    g
}

fn tick(g: &mut Gesture, ms: u64) -> Vec<Output> {
    g.event(TICK, -1, 0., 0., ms)
}

fn pending() -> Gesture {
    let mut g = pad();
    assert!(g.event(DOWN, 7, 300., 200., 0).is_empty());
    assert!(g.event(UP, 7, 300., 200., 40).is_empty());
    g
}

fn second() -> Gesture {
    let mut g = pending();
    assert!(g.event(DOWN, 2, 300., 200., 100).is_empty());
    g
}

fn two_fingers() -> Gesture {
    let mut g = pad();
    g.set_desktop_scale(250);
    assert!(g.event(DOWN, 7, 300., 200., 0).is_empty());
    assert!(g.event(DOWN, 2, 500., 400., 10).is_empty());
    g
}

const STOP: Output = (Kind::ScrollStop, 32768, 32768);

#[test]
fn reconnect_keeps_the_first_click_and_motion_at_the_saved_position_only() {
    let mut old = pad();
    old.event(DOWN, 1, 20., 300., 0);
    old.event(MOVE, 1, 420., 100., 20);
    let (x, y) = old.position();
    assert!(x > 32768 && y < 32768);
    let mut new = Gesture::restored(old.packed_position());
    new.configure(900., 1600., 10., 50., 300);
    assert_eq!(new.position(), (x, y));
    assert!(tick(&mut new, 500).is_empty());
    new.event(DOWN, 2, 300., 400., 600);
    new.event(UP, 2, 300., 400., 630);
    assert_eq!(tick(&mut new, 1000), [(Down(LEFT), x, y), (Up(LEFT), x, y)]);
    new.event(DOWN, 3, 10., 10., 1100);
    new.event(MOVE, 3, 30., 10., 1120);
    assert!(new.position().0 > x);
    assert_eq!(new.position().1, y);
    assert_eq!(Gesture::restored(-1).position(), (32768, 32768));
    assert_eq!(Gesture::restored(0).position(), (0, 0));
    assert_eq!(Gesture::restored(0xffffffff).position(), (65535, 65535));
}

#[test]
fn two_fingers_scroll_naturally_at_desktop_scale_without_moving_the_pointer() {
    for (scale, units) in [(200, 880), (250, 704), (275, 640)] {
        for sign in [-1, 1] {
            let mut g = two_fingers();
            g.set_desktop_scale(scale);
            let y1 = 200. - 100. * sign as f32;
            let y2 = 400. - 120. * sign as f32;
            // Promedio de 110 píxeles físicos. El orden de los ID puede cambiar.
            assert!(g.event(MOVE, 2, 550., y2, 30).is_empty());
            assert_eq!(
                g.event(MOVE, 7, 350., y1, 30),
                [(Kind::Scroll(0, sign * units), 32768, 32768)]
            );
            assert!(g.event(MOVE, 7, 350., 200., 40).is_empty());
            assert_eq!(
                g.event(MOVE, 2, 550., 400., 40),
                [(Kind::Scroll(0, -sign * units), 32768, 32768)]
            );
            assert!(g.event(MOVE, 2, 550., 400., 50).is_empty());
            assert_eq!(g.event(UP, 7, 350., 200., 50), [STOP]);
            assert!(g.event(MOVE, 2, 200., 250., 60).is_empty());
            assert!(g.event(UP, 2, 200., 250., 70).is_empty());
            assert!(tick(&mut g, 1000).is_empty());
            assert_eq!(g.position(), (32768, 32768));
        }
    }
}

#[test]
fn scroll_accumulates_fractions_and_includes_the_last_pair() {
    let mut g = two_fingers();
    let mut sum = 0;
    for i in 1..=160 {
        let offset = i as f32 / 16.;
        assert!(g.event(MOVE, 7, 300., 200. - offset, 10 + i).is_empty());
        for (kind, _, _) in g.event(MOVE, 2, 500., 400. - offset, 10 + i) {
            let Kind::Scroll(0, dy) = kind else {
                panic!("{kind:?}")
            };
            assert!(dy > 0);
            sum += dy;
        }
    }
    assert_eq!(sum, 64);
    assert!(g.event(MOVE, 7, 300., 185., 180).is_empty());
    assert_eq!(
        g.event(UP, 2, 500., 385., 180),
        [(Kind::Scroll(0, 32), 32768, 32768), STOP]
    );
    assert!(g.event(UP, 7, 300., 185., 190).is_empty());
}

#[test]
fn two_finger_tap_tremor_or_pinch_never_scrolls_or_clicks() {
    for (a, b) in [(200., 400.), (202., 401.), (240., 400.), (150., 460.)] {
        let mut g = two_fingers();
        assert!(g.event(MOVE, 7, 300., a, 20).is_empty());
        assert!(g.event(MOVE, 2, 500., b, 20).is_empty());
        assert!(tick(&mut g, 610).is_empty());
        assert!(g.event(UP, 2, 500., b, 620).is_empty());
        assert!(g.event(UP, 7, 300., a, 640).is_empty());
        assert!(tick(&mut g, 1200).is_empty());
    }
}

#[test]
fn third_finger_or_cancel_stops_scroll_once_and_consumes_remaining_contacts() {
    for action in [DOWN, CANCEL] {
        for active in [false, true] {
            let mut g = two_fingers();
            if active {
                assert!(g.event(MOVE, 7, 300., 190., 20).is_empty());
                assert_eq!(
                    g.event(MOVE, 2, 500., 390., 20),
                    [(Kind::Scroll(0, 64), 32768, 32768)]
                );
            }
            let stopped = g.event(action, 9, 700., 500., 30);
            assert_eq!(stopped, if active { vec![STOP] } else { vec![] });
            assert!(g.event(MOVE, 7, 300., 150., 40).is_empty());
            assert!(g.event(MOVE, 2, 500., 350., 40).is_empty());
            assert!(g.event(UP, 9, 700., 500., 50).is_empty());
            assert!(g.event(MOVE, 7, 300., 100., 60).is_empty());
            assert!(g.event(MOVE, 2, 500., 300., 60).is_empty());
            assert!(g.event(UP, 7, 300., 100., 70).is_empty());
            assert!(g.event(UP, 2, 500., 300., 80).is_empty());
            assert!(g.event(CANCEL, -1, 0., 0., 90).is_empty());
            assert!(g.event(DOWN, 2, 500., 300., 100).is_empty());
            assert!(g.event(UP, 2, 500., 300., 110).is_empty());
            assert_eq!(tick(&mut g, 411), CLICK);
        }
    }
}

#[test]
fn another_finger_confirms_only_the_pending_single() {
    let mut g = second();
    assert_eq!(g.event(DOWN, 3, 45., 50., 120), CLICK);
    assert!(g.event(UP, 2, 300., 200., 180).is_empty());
    assert!(g.event(UP, 3, 45., 50., 200).is_empty());
    assert!(tick(&mut g, 1500).is_empty());
}

#[test]
fn slight_tremor_and_one_delayed_click_at_cursor() {
    let mut g = pad();
    assert_eq!(g.position(), (32768, 32768));
    assert!(g.event(DOWN, 1, 31., 77., 0).is_empty());
    assert!(g.event(MOVE, 1, 37., 85., 10).is_empty());
    assert!(g.event(UP, 1, 32., 77., 249).is_empty());
    assert!(tick(&mut g, 548).is_empty());
    assert_eq!(tick(&mut g, 550), CLICK);
    assert!(tick(&mut g, 2000).is_empty());
}

#[test]
fn second_has_its_own_deadline_and_double_click_waits_for_release() {
    let mut g = pending();
    assert!(tick(&mut g, 340).is_empty());
    assert!(g.event(DOWN, 15, 330., 240., 340).is_empty());
    assert!(tick(&mut g, 341).is_empty());
    assert!(g.event(MOVE, 15, 331., 240., 588).is_empty());
    assert_eq!(
        g.event(UP, 15, 331., 240., 589),
        [LEFT_DOWN, LEFT_UP, LEFT_DOWN, LEFT_UP]
    );
    assert!(tick(&mut g, 1200).is_empty());
}

#[test]
fn late_or_distant_down_confirms_first_then_starts_an_independent_contact() {
    for (ms, x) in [(341, 300.), (150, 351.)] {
        let mut g = pending();
        assert_eq!(g.event(DOWN, 7, x, 200., ms), CLICK);
        assert!(g.event(UP, 7, x, 200., ms + 50).is_empty());
        assert_eq!(tick(&mut g, ms + 351), CLICK);
    }
}

#[test]
fn neutral_interval_then_one_right_click_even_with_late_clock() {
    for ms in [250, 599, 600, 800] {
        let mut g = pad();
        assert!(g.event(DOWN, 3, 20., 200., 0).is_empty());
        let result = g.event(UP, 3, 20., 200., ms);
        if ms < 600 {
            assert!(result.is_empty());
        } else {
            assert_eq!(result, RIGHT_CLICK);
        }
        assert!(tick(&mut g, 1100).is_empty());
    }
    let mut g = pad();
    assert!(g.event(DOWN, 3, 0., 0., 10).is_empty());
    assert_eq!(tick(&mut g, 610), RIGHT_CLICK);
    assert!(g.event(MOVE, 3, 70., 50., 900).is_empty());
    assert!(g.event(UP, 3, 70., 50., 950).is_empty());
}

#[test]
fn drag_at_250_even_if_release_precedes_timer_callback() {
    let mut g = second();
    assert!(tick(&mut g, 349).is_empty());
    assert_eq!(g.event(UP, 2, 300., 200., 350), [LEFT_DOWN, LEFT_UP]);
    assert!(tick(&mut g, 1000).is_empty());

    let mut g = second();
    assert_eq!(tick(&mut g, 350), [LEFT_DOWN]);
    assert!(tick(&mut g, 900).is_empty());
    assert_eq!(g.event(UP, 2, 300., 200., 950), [LEFT_UP]);
}

#[test]
fn drag_orders_press_before_full_motion_including_final_sample() {
    let mut g = second();
    assert!(g.event(MOVE, 2, 305., 200., 105).is_empty());
    let moved = (Move, 39321, 32768);
    assert_eq!(g.event(MOVE, 2, 460., 200., 120), [LEFT_DOWN, moved]);
    assert_eq!(g.event(UP, 2, 460., 200., 121), [(Up(LEFT), 39321, 32768)]);
    assert!(tick(&mut g, 250).is_empty());

    let mut g = second();
    assert_eq!(
        g.event(UP, 2, 460., 200., 120),
        [LEFT_DOWN, moved, (Up(LEFT), 39321, 32768)]
    );
}

#[test]
fn three_drag_handoffs_use_live_positions_and_release_only_on_last_up() {
    let mut g = second();
    assert_eq!(tick(&mut g, 350), [LEFT_DOWN]);
    let mut owner = 2;
    let mut owner_x = 300.;
    let mut owner_y = 200.;
    for (i, next) in [12, 0, 2].into_iter().enumerate() {
        let ms = 400 + i as u64 * 1000;
        let before = g.position();
        let y = (65535. * (0.5 - (i + 1) as f64 / 10.)).round() as u16;
        assert!(g.event(DOWN, next, 900., 1200., ms).is_empty());
        assert_eq!(
            g.event(MOVE, owner, owner_x, owner_y - 90., ms + 30),
            [(Move, 32768, y)]
        );
        assert!(g.event(MOVE, next, 310., 1000., ms + 30).is_empty());
        assert_eq!(
            g.event(MOVE, owner, owner_x, owner_y, ms + 40),
            [(Move, before.0, before.1)]
        );
        assert!(tick(&mut g, ms + 700).is_empty());
        assert!(g.event(UP, owner, owner_x, owner_y, ms + 720).is_empty());
        assert_eq!(g.position(), before);
        assert_eq!(
            g.event(MOVE, next, 310., 910., ms + 730),
            [(Move, 32768, y)]
        );
        owner = next;
        owner_x = 310.;
        owner_y = 910.;
    }
    assert_eq!(
        g.event(UP, owner, 310., 910., 3200),
        [(Up(LEFT), 32768, 13107)]
    );
    assert!(tick(&mut g, 4000).is_empty());
}

#[test]
fn equal_visual_travel_in_both_orientations_and_no_jump_on_reposition() {
    for (width, height) in [
        (1440., 810.),
        (2560., 1440.),
        (1440., 3120.),
        (3120., 1440.),
        (665., 1440.),
        (1440., 665.),
    ] {
        for (dx, dy) in [(100., 0.), (0., -100.), (-60., 80.)] {
            let mut g = Gesture::new();
            g.configure(width, height, 10., 50., 300);
            assert!(g.event(DOWN, 3, 100., 100., 0).is_empty());
            let moves = g.event(MOVE, 3, 100. + dx, 100. + dy, 100);
            let (x, y) = g.position();
            assert_eq!(moves, [(Move, x, y)]);
            assert!(((x as f32 / 65535. - 0.5) * width - dx).abs() < 0.03);
            assert!(((y as f32 / 65535. - 0.5) * height - dy).abs() < 0.03);
            assert!(g.event(UP, 3, 100. + dx, 100. + dy, 200).is_empty());
            assert!(g.event(DOWN, 3, 875., 1900., 210).is_empty());
            assert_eq!(g.position(), (x, y));
        }
    }
}

#[test]
fn path_length_cancels_right_click_even_near_the_origin() {
    let mut g = pad();
    assert!(g.event(DOWN, 9, 10., 50., 0).is_empty());
    for (ms, x) in [(100, 18.), (200, 10.), (300, 2.), (400, 10.)] {
        assert!(g.event(MOVE, 9, x, 50., ms).is_empty());
    }
    assert!(tick(&mut g, 700).is_empty());
    assert!(g.event(UP, 9, 10., 50., 710).is_empty());
}

fn flick(up: u64) -> Gesture {
    let mut g = pad();
    assert!(g.event(DOWN, 4, 0., 0., 0).is_empty());
    assert_eq!(g.event(MOVE, 4, 20., 0., 40).len(), 1);
    assert!(g.event(UP, 4, 20., 0., up).is_empty());
    g
}

#[test]
fn glide_integrates_elapsed_time_and_stops_on_touch_or_pause() {
    for step in [8, 16, 1000] {
        let mut g = flick(40);
        for ms in (40..1040).step_by(step) {
            tick(&mut g, ms);
        }
        tick(&mut g, 1040);
        // 20 px de dedo y (0,5 - 0,035) × 320 px de inercia.
        assert_eq!(g.position(), (39681, 32768));
        assert!(tick(&mut g, 5000).is_empty());
    }
    let mut g = flick(40);
    assert_eq!(tick(&mut g, 48).len(), 1);
    let stopped = g.position();
    assert!(g.event(DOWN, 2, 180., 450., 50).is_empty());
    assert!(tick(&mut g, 200).is_empty());
    assert_eq!(g.position(), stopped);
    assert!(tick(&mut flick(90), 300).is_empty());
}

#[test]
fn glide_needs_recent_samples_and_minimum_duration_and_speed() {
    for (ms, dx, moves) in [
        (7, 20., 0),
        (8, 20., 1),
        (40, 11., 0),
        (40, 12., 1),
        (71, 80., 0),
    ] {
        let mut g = pad();
        assert!(g.event(DOWN, 1, 0., 0., 0).is_empty());
        assert_eq!(g.event(MOVE, 1, dx, 0., ms).len(), 1);
        assert!(g.event(UP, 1, dx, 0., ms).is_empty());
        assert_eq!(tick(&mut g, ms + 8).len(), moves);
    }
}

#[test]
fn edge_clamps_without_debt_and_fractional_motion_accumulates() {
    let mut g = pad();
    assert!(g.event(DOWN, 1, 0., 900., 0).is_empty());
    assert_eq!(g.event(MOVE, 1, 1000., 0., 50), [(Move, 65535, 0)]);
    for i in 1..=128 {
        let d = i as f32 / 128.;
        g.event(MOVE, 1, 1000. - d, d, 50 + i);
    }
    assert_eq!(g.position(), (65494, 73));
}

#[test]
fn simultaneous_fingers_never_click_or_launch_glide() {
    let mut g = pad();
    assert!(g.event(DOWN, 4, 0., 0., 0).is_empty());
    assert_eq!(g.event(MOVE, 4, 50., 0., 40).len(), 1);
    assert!(g.event(DOWN, 0, 60., 0., 41).is_empty());
    assert!(g.event(UP, 0, 60., 0., 42).is_empty());
    assert!(g.event(UP, 4, 50., 0., 43).is_empty());
    assert!(tick(&mut g, 1043).is_empty());
}

#[test]
fn cancel_discards_overdue_decisions_and_old_contacts_on_return() {
    for mut g in [pending(), second(), flick(40)] {
        let position = g.position();
        assert!(g.event(CANCEL, -1, 0., 0., 900).is_empty());
        g.configure(1440., 810., 20., 100., 250);
        assert!(g.event(MOVE, 2, 600., 500., 920).is_empty());
        assert!(g.event(UP, 2, 600., 500., 930).is_empty());
        assert!(tick(&mut g, 1800).is_empty());
        assert_eq!(g.position(), position);
    }
}

#[test]
fn cancel_during_relay_releases_exactly_once_and_id_can_be_reused() {
    let mut g = second();
    assert_eq!(g.event(DOWN, 8, 40., 50., 400), [LEFT_DOWN]);
    assert!(g.event(UP, 2, 300., 200., 430).is_empty());
    assert_eq!(g.event(CANCEL, -1, 0., 0., 500), [LEFT_UP]);
    assert!(g.event(CANCEL, -1, 0., 0., 510).is_empty());
    assert!(g.event(UP, 8, 40., 50., 550).is_empty());
    assert!(g.event(DOWN, 8, 20., 20., 600).is_empty());
    assert!(g.event(UP, 8, 20., 20., 610).is_empty());
    assert_eq!(tick(&mut g, 911), CLICK);
}

#[test]
fn a_pixel_after_a_pause_does_not_restart_glide() {
    let mut g = pad();
    g.event(DOWN, 1, 0., 0., 0);
    g.event(MOVE, 1, 100., 0., 10);
    g.event(MOVE, 1, 100., 0., 63);
    g.event(UP, 1, 101., 0., 65);
    assert!(tick(&mut g, 120).is_empty());
}
