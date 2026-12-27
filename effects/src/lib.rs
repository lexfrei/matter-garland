//! Frame renderer for the garland: pure integer logic, no hardware access.

#![no_std]

pub const BREATHE_PERIOD_MS: u64 = 4_000;
pub const BLINK_PERIOD_MS: u64 = 1_000;
pub const RAINBOW_PERIOD_MS: u64 = 6_000;
pub const JUMP_STEP_MS: u64 = 500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Effect selector. The discriminants are the Matter ModeSelect mode values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Static = 0,
    Breathe = 1,
    Blink = 2,
    Rainbow = 3,
    Jump = 4,
}

impl Mode {
    pub const fn from_u8(value: u8) -> Option<Self> {
        todo!()
    }

    /// The following mode, wrapping from the last one to the first.
    pub const fn next(self) -> Self {
        todo!()
    }

    /// Short English name.
    pub const fn label(self) -> &'static str {
        todo!()
    }
}

/// Fills `out` with the frame of `mode` at `elapsed_ms`.
///
/// `brightness` is a Matter LevelControl level, `0..=254`; 255 is treated as
/// 254. `Rainbow` and `Jump` ignore `base`.
pub fn render(mode: Mode, elapsed_ms: u64, base: Rgb, brightness: u8, out: &mut [Rgb]) {
    todo!()
}
