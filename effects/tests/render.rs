use effects::*;

const MODES: [Mode; 5] = [
    Mode::Static,
    Mode::Breathe,
    Mode::Blink,
    Mode::Rainbow,
    Mode::Jump,
];

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

const BASE: Rgb = rgb(200, 100, 3);
const BLACK: Rgb = rgb(0, 0, 0);
const RED: Rgb = rgb(255, 0, 0);
const YELLOW: Rgb = rgb(255, 255, 0);
const GREEN: Rgb = rgb(0, 255, 0);
const CYAN: Rgb = rgb(0, 255, 255);
const BLUE: Rgb = rgb(0, 0, 255);
const MAGENTA: Rgb = rgb(255, 0, 255);
const WHITE: Rgb = rgb(255, 255, 255);

fn pixel(mode: Mode, elapsed_ms: u64, base: Rgb, brightness: u8) -> Rgb {
    let mut out = [rgb(9, 9, 9)];
    render(mode, elapsed_ms, base, brightness, &mut out);
    out[0]
}

#[test]
fn mode_values_match_mode_select() {
    for (value, mode) in (0u8..).zip(MODES) {
        assert_eq!(mode as u8, value);
        assert_eq!(Mode::from_u8(value), Some(mode));
    }
    assert_eq!(Mode::from_u8(5), None);
    assert_eq!(Mode::from_u8(u8::MAX), None);
}

#[test]
fn next_walks_all_modes_and_wraps() {
    for pair in MODES.windows(2) {
        assert_eq!(pair[0].next(), pair[1]);
    }
    assert_eq!(Mode::Jump.next(), Mode::Static);
}

#[test]
fn labels() {
    assert_eq!(
        MODES.map(Mode::label),
        ["Static", "Breathe", "Blink", "Rainbow", "Jump"]
    );
}

#[test]
fn every_mode_fills_buffers_of_any_length() {
    for mode in MODES {
        for elapsed in [0, 1, u64::MAX] {
            let expected = pixel(mode, elapsed, BASE, 254);
            render(mode, elapsed, BASE, 254, &mut []);
            let mut one = [rgb(9, 9, 9); 1];
            render(mode, elapsed, BASE, 254, &mut one);
            assert_eq!(one, [expected; 1], "{mode:?} at {elapsed}");
            let mut eight = [rgb(9, 9, 9); 8];
            render(mode, elapsed, BASE, 254, &mut eight);
            assert_eq!(eight, [expected; 8], "{mode:?} at {elapsed}");
        }
    }
}

#[test]
fn brightness_zero_is_black_in_every_mode() {
    for mode in MODES {
        for elapsed in (0..=12_000).step_by(125).chain([u64::MAX - 1, u64::MAX]) {
            assert_eq!(
                pixel(mode, elapsed, WHITE, 0),
                BLACK,
                "{mode:?} at {elapsed}"
            );
        }
    }
}

#[test]
fn static_scales_base_by_brightness() {
    for elapsed in [0, 12_345, u64::MAX] {
        assert_eq!(pixel(Mode::Static, elapsed, BASE, 254), BASE);
        assert_eq!(pixel(Mode::Static, elapsed, BASE, 127), rgb(100, 50, 2));
        assert_eq!(pixel(Mode::Static, elapsed, BASE, 0), BLACK);
    }
}

#[test]
fn level_255_is_treated_as_254() {
    for mode in MODES {
        let elapsed = BREATHE_PERIOD_MS / 2;
        assert_eq!(
            pixel(mode, elapsed, WHITE, 255),
            pixel(mode, elapsed, WHITE, 254)
        );
    }
}

#[test]
fn breathe_boundaries() {
    let at = |t| pixel(Mode::Breathe, t, BASE, 254);
    assert_eq!(at(0), BLACK);
    assert_eq!(at(BREATHE_PERIOD_MS / 2), BASE);
    assert_eq!(at(BREATHE_PERIOD_MS), BLACK);
    assert_eq!(at(BREATHE_PERIOD_MS * 3 / 2), BASE);
    assert_eq!(at(BREATHE_PERIOD_MS / 4), at(BREATHE_PERIOD_MS * 3 / 4));
    // Squared ramp: a quarter of the period is a quarter of the peak, not half.
    assert_eq!(at(BREATHE_PERIOD_MS / 4), rgb(50, 25, 1));
    assert_eq!(
        pixel(Mode::Breathe, BREATHE_PERIOD_MS / 2, BASE, 127),
        rgb(100, 50, 2)
    );
    assert_eq!(at(u64::MAX), at(u64::MAX % BREATHE_PERIOD_MS));
}

#[test]
fn breathe_is_visible_at_the_lowest_brightness() {
    for eighths in [3, 4, 5] {
        let t = BREATHE_PERIOD_MS * eighths / 8;
        assert_eq!(pixel(Mode::Breathe, t, WHITE, 1), rgb(1, 1, 1), "at {t}");
    }
}

#[test]
fn breathe_ramps_without_jumps() {
    // A 254 channel reads the ramp level back unchanged.
    let level = |t| pixel(Mode::Breathe, t, rgb(254, 254, 254), 254).r;
    for t in 0..BREATHE_PERIOD_MS {
        let (now, then) = (level(t), level(t + 1));
        assert!(now.abs_diff(then) <= 1, "jump at {t}: {now} -> {then}");
        if t < BREATHE_PERIOD_MS / 2 {
            assert!(then >= now, "falls while rising at {t}");
        } else {
            assert!(then <= now, "rises while falling at {t}");
        }
    }
}

#[test]
fn blink_boundaries() {
    let at = |t| pixel(Mode::Blink, t, BASE, 254);
    assert_eq!(at(0), BASE);
    assert_eq!(at(BLINK_PERIOD_MS / 2 - 1), BASE);
    assert_eq!(at(BLINK_PERIOD_MS / 2), BLACK);
    assert_eq!(at(BLINK_PERIOD_MS - 1), BLACK);
    assert_eq!(at(BLINK_PERIOD_MS), BASE);
    assert_eq!(at(u64::MAX), at(u64::MAX % BLINK_PERIOD_MS));
    assert_eq!(pixel(Mode::Blink, 0, BASE, 127), rgb(100, 50, 2));
}

#[test]
fn rainbow_boundaries() {
    let at = |t| pixel(Mode::Rainbow, t, BASE, 254);
    assert_eq!(at(0), RED);
    assert_eq!(at(RAINBOW_PERIOD_MS / 2), CYAN);
    assert_eq!(at(RAINBOW_PERIOD_MS), RED);
    assert_eq!(at(u64::MAX), at(u64::MAX % RAINBOW_PERIOD_MS));
    assert_eq!(pixel(Mode::Rainbow, 0, BASE, 127), rgb(128, 0, 0));
}

#[test]
fn rainbow_turns_smoothly_through_the_wheel_and_ignores_base() {
    let at = |t| pixel(Mode::Rainbow, t, BLACK, 254);
    let first_seen = [RED, YELLOW, GREEN, CYAN, BLUE, MAGENTA].map(|colour| {
        (0..RAINBOW_PERIOD_MS)
            .find(|&t| at(t) == colour)
            .unwrap_or_else(|| panic!("no {colour:?}"))
    });
    assert!(first_seen.windows(2).all(|w| w[0] < w[1]), "{first_seen:?}");
    for t in 0..RAINBOW_PERIOD_MS {
        let (a, b) = (at(t), at(t + 1));
        let delta =
            a.r.abs_diff(b.r)
                .max(a.g.abs_diff(b.g))
                .max(a.b.abs_diff(b.b));
        assert!(delta <= 1, "jump at {t}: {a:?} -> {b:?}");
    }
}

#[test]
fn jump_steps_through_the_palette_and_ignores_base() {
    let palette = [RED, GREEN, BLUE, YELLOW, CYAN, MAGENTA, WHITE];
    for (step, colour) in (0u64..).zip(palette) {
        let start = step * JUMP_STEP_MS;
        assert_eq!(pixel(Mode::Jump, start, BASE, 254), colour);
        assert_eq!(
            pixel(Mode::Jump, start + JUMP_STEP_MS - 1, BASE, 254),
            colour
        );
    }
    let cycle = palette.len() as u64 * JUMP_STEP_MS;
    assert_eq!(pixel(Mode::Jump, cycle, BASE, 254), RED);
    let last = (u64::MAX / JUMP_STEP_MS) % palette.len() as u64;
    assert_eq!(
        pixel(Mode::Jump, u64::MAX, BASE, 254),
        palette[last as usize]
    );
    assert_eq!(pixel(Mode::Jump, 0, BASE, 127), rgb(128, 0, 0));
}
