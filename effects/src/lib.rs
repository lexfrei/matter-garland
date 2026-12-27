//! Frame renderer for the garland: pure integer logic, no hardware access.

#![no_std]

/// One full dark-bright-dark cycle of [`Mode::Breathe`].
pub const BREATHE_PERIOD_MS: u64 = 4_000;
/// One full on-off cycle of [`Mode::Blink`].
pub const BLINK_PERIOD_MS: u64 = 1_000;
/// One full turn of the colour wheel in [`Mode::Rainbow`].
pub const RAINBOW_PERIOD_MS: u64 = 6_000;
/// How long [`Mode::Jump`] holds each palette colour.
pub const JUMP_STEP_MS: u64 = 500;

const MAX_LEVEL: u8 = 254;

const JUMP_PALETTE: [Rgb; 7] = [
    Rgb::new(255, 0, 0),
    Rgb::new(0, 255, 0),
    Rgb::new(0, 0, 255),
    Rgb::new(255, 255, 0),
    Rgb::new(0, 255, 255),
    Rgb::new(255, 0, 255),
    Rgb::new(255, 255, 255),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    const BLACK: Self = Self::new(0, 0, 0);

    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    fn scale(self, level: u8) -> Self {
        let max = u16::from(MAX_LEVEL);
        let channel = |c: u8| ((u16::from(c) * u16::from(level) + max / 2) / max) as u8;
        Self::new(channel(self.r), channel(self.g), channel(self.b))
    }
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
        match value {
            0 => Some(Self::Static),
            1 => Some(Self::Breathe),
            2 => Some(Self::Blink),
            3 => Some(Self::Rainbow),
            4 => Some(Self::Jump),
            _ => None,
        }
    }

    /// The following mode, wrapping from the last one to the first.
    pub const fn next(self) -> Self {
        match self {
            Self::Static => Self::Breathe,
            Self::Breathe => Self::Blink,
            Self::Blink => Self::Rainbow,
            Self::Rainbow => Self::Jump,
            Self::Jump => Self::Static,
        }
    }

    /// Short English name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Static => "Static",
            Self::Breathe => "Breathe",
            Self::Blink => "Blink",
            Self::Rainbow => "Rainbow",
            Self::Jump => "Jump",
        }
    }
}

/// Fills `out` with the frame of `mode` at `elapsed_ms`.
///
/// `brightness` is a Matter LevelControl level, `0..=254`; 255 is treated as
/// 254. `Rainbow` and `Jump` ignore `base`.
pub fn render(mode: Mode, elapsed_ms: u64, base: Rgb, brightness: u8, out: &mut [Rgb]) {
    let level = brightness.min(MAX_LEVEL);
    let colour = match mode {
        Mode::Static => base.scale(level),
        Mode::Breathe => base.scale(breathe_level(elapsed_ms, level)),
        Mode::Blink if elapsed_ms % BLINK_PERIOD_MS < BLINK_PERIOD_MS / 2 => base.scale(level),
        Mode::Blink => Rgb::BLACK,
        Mode::Rainbow => wheel(elapsed_ms).scale(level),
        Mode::Jump => {
            let step = (elapsed_ms / JUMP_STEP_MS) % JUMP_PALETTE.len() as u64;
            JUMP_PALETTE[step as usize].scale(level)
        }
    };
    out.fill(colour);
}

/// Triangle wave from 0 to `peak` and back, squared so that the dim end, where
/// the eye is most sensitive, changes slowest.
fn breathe_level(elapsed_ms: u64, peak: u8) -> u8 {
    let phase = elapsed_ms % BREATHE_PERIOD_MS;
    // Doubled so that the ramp spans 0..=BREATHE_PERIOD_MS even for odd periods.
    let ramp = 2 * phase.min(BREATHE_PERIOD_MS - phase);
    let full = BREATHE_PERIOD_MS * BREATHE_PERIOD_MS;
    // Rounded to nearest: truncating would leave peak 1 dark except at the very top.
    ((u64::from(peak) * ramp * ramp + full / 2) / full) as u8
}

/// Fully saturated colour wheel: red, green, blue and back to red.
fn wheel(elapsed_ms: u64) -> Rgb {
    let hue = (elapsed_ms % RAINBOW_PERIOD_MS) * 6 * 256 / RAINBOW_PERIOD_MS;
    let rise = (hue % 256) as u8;
    let fall = 255 - rise;
    match hue / 256 {
        0 => Rgb::new(255, rise, 0),
        1 => Rgb::new(fall, 255, 0),
        2 => Rgb::new(0, 255, rise),
        3 => Rgb::new(0, fall, 255),
        4 => Rgb::new(rise, 0, 255),
        _ => Rgb::new(255, 0, fall),
    }
}
