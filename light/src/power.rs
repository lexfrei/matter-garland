//! The current limit of the strip.

use effects::Rgb;

// Estimates for a WS2812 pixel
const IDLE_MA: u32 = 1;
const CHANNEL_MA: u32 = 20;

/// Scale the whole frame down when its estimated current exceeds the budget.
///
/// The idle current of the pixels counts towards the budget, but no frame can lower it.
pub fn limit_current(pixels: &mut [Rgb], budget_ma: u32) {
    let sum: u32 = pixels
        .iter()
        .map(|p| u32::from(p.r) + u32::from(p.g) + u32::from(p.b))
        .sum();
    let lit_ma = budget_ma.saturating_sub(pixels.len() as u32 * IDLE_MA);
    let allowed = lit_ma * u32::from(u8::MAX) / CHANNEL_MA;

    if sum > allowed {
        // Rounded down: to nearest, the frame could exceed the budget
        let scale = |channel: u8| (u32::from(channel) * allowed / sum) as u8;

        for Rgb { r, g, b } in pixels {
            (*r, *g, *b) = (scale(*r), scale(*g), scale(*b));
        }
    }
}
