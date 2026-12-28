//! The current limit of the strip.

use std::sync::mpsc;

use effects::Rgb;

use light::{limit_current, Light};

use rs_matter::dm::clusters::app::color_control::{ColorControlHooks, SetDeviceColor};
use rs_matter::dm::clusters::app::level_control::LevelControlHooks;
use rs_matter::dm::clusters::app::on_off::OnOffHooks;
use rs_matter::dm::clusters::identify::{IdentifyAction, IdentifyHooks};

const BUDGET_MA: u32 = 400;

const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// Restated from the figures of the LED: 1 mA idle and 20 mA for a channel at 255.
fn current_ma(pixels: &[Rgb]) -> f64 {
    pixels
        .iter()
        .map(|p| 1.0 + 20.0 * (f64::from(p.r) + f64::from(p.g) + f64::from(p.b)) / 255.0)
        .sum()
}

fn limited<const N: usize>(mut pixels: [Rgb; N], budget_ma: u32) -> [Rgb; N] {
    limit_current(&mut pixels, budget_ma);
    pixels
}

#[test]
fn full_white_stays_within_the_budget_and_uses_it() {
    let pixels = limited([rgb(255, 255, 255); 100], BUDGET_MA);
    let current = current_ma(&pixels);

    assert!(current <= BUDGET_MA.into(), "{current} mA");
    // One step more on every channel would not fit
    let next = pixels.map(|p| rgb(p.r + 1, p.g + 1, p.b + 1));
    assert!(current_ma(&next) > BUDGET_MA.into(), "{current} mA");
}

#[test]
fn no_frame_exceeds_the_budget() {
    for value in 0..=255 {
        for color in [
            rgb(value, value, value),
            rgb(value, 0, 0),
            rgb(255, value, 0),
            rgb(value, 255, 7),
        ] {
            for budget_ma in [101, 150, 400, 2_000, 6_099] {
                let current = current_ma(&limited([color; 100], budget_ma));
                assert!(
                    current <= budget_ma.into(),
                    "{color:?}: {current} of {budget_ma} mA"
                );
            }
        }
    }
}

#[test]
fn a_frame_within_the_budget_is_not_changed() {
    let dim = [rgb(12, 9, 3); 100];
    assert_eq!(limited(dim, BUDGET_MA), dim);

    // 100 mA idle and 300 mA of light: exactly the budget
    let exact = [rgb(20, 18, 0), rgb(1, 0, 0), rgb(0, 0, 37), rgb(38, 0, 39)];
    let exact: [Rgb; 100] = core::array::from_fn(|i| exact[i % 4]);
    let sum: u32 = exact
        .iter()
        .map(|p| u32::from(p.r) + u32::from(p.g) + u32::from(p.b))
        .sum();
    assert_eq!(sum, 3_825);
    assert_eq!(limited(exact, BUDGET_MA), exact);

    let full = [rgb(255, 255, 255); 1];
    assert_eq!(limited(full, BUDGET_MA), full);
}

#[test]
fn scaling_keeps_the_ratio_between_channels_and_pixels() {
    let mut pixels = [rgb(0, 0, 0); 100];
    pixels[..10].fill(rgb(200, 100, 50));
    pixels[10..20].fill(rgb(100, 50, 0));
    let scaled = limited(pixels, BUDGET_MA);
    assert_ne!(scaled, pixels);

    let scale = f64::from(scaled[0].r) / 200.0;
    for (before, after) in pixels.iter().zip(&scaled) {
        for (before, after) in [
            (before.r, after.r),
            (before.g, after.g),
            (before.b, after.b),
        ] {
            let exact = f64::from(before) * scale;
            assert!(
                (f64::from(after) - exact).abs() <= 1.0,
                "{before} -> {after}, not {exact}"
            );
        }
    }
}

#[test]
fn a_budget_below_the_idle_current_leaves_the_strip_dark() {
    assert_eq!(limited([rgb(255, 1, 9); 100], 99), [rgb(0, 0, 0); 100]);
}

#[test]
fn the_limit_applies_to_the_output_only() {
    let light: &'static Light = Box::leak(Box::new(Light::new()));
    light.set_on_off(true);
    light.set_device_level(254).unwrap();
    light
        .set_device_color(SetDeviceColor::ColorTemperature { mireds: 200 })
        .unwrap();
    let before = light.state();

    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || light.render::<100, _>(BUDGET_MA, |pixels| sender.send(*pixels)));

    let frame = frames.recv().unwrap();
    assert_eq!(frame, limited([before.color; 100], BUDGET_MA));
    assert_ne!(frame, [before.color; 100]);
    assert!(light.state() == before);

    // Identify has a colour of its own
    light.identify(IdentifyAction::Time(5));
    let blink = limited([rgb(64, 64, 64); 100], BUDGET_MA);
    assert!(frames.iter().take(100).any(|frame| frame == blink));
}
