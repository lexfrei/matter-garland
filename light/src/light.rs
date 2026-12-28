//! The light: state set by the Matter clusters, rendered by a thread of its own.

use core::fmt::Display;
use core::time::Duration;

use std::sync::Mutex;
use std::time::Instant;

use effects::{Mode, Rgb};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

use log::{error, info};

use rs_matter::dm::clusters::app::color_control::{
    ColorCapabilitiesBitmap, ColorControlHooks, RgbGamma, SetDeviceColor,
};
use rs_matter::dm::clusters::app::level_control::{self, LevelControlHooks};
use rs_matter::dm::clusters::app::on_off::{EffectVariantEnum, OnOffHooks};
use rs_matter::dm::clusters::decl::color_control as cc;
use rs_matter::dm::clusters::decl::level_control as lc;
use rs_matter::dm::clusters::decl::on_off as oo;
use rs_matter::dm::clusters::decl::scenes_management::{
    AttributeValuePairStruct, AttributeValuePairStructArrayBuilder,
};
use rs_matter::dm::clusters::identify::{
    EffectIdentifierEnum, IdentifyAction, IdentifyHooks, IdentifyTypeEnum,
};
use rs_matter::dm::clusters::mode_select::{self, ModeId, ModeSelectHooks};
use rs_matter::dm::clusters::scenes::SceneClusterHandler;
use rs_matter::dm::Cluster;
use rs_matter::error::{Error, ErrorCode};
use rs_matter::tlv::{TLVArray, TLVElement, TLVTag, TLVWriteParent};
use rs_matter::utils::storage::WriteBuf;
use rs_matter::utils::sync::Notification;
use rs_matter::with;

use crate::power::limit_current;

const FRAME: Duration = Duration::from_millis(20);
const IDENTIFY_HALF_PERIOD_MS: u64 = 500;
const IDENTIFY_COLOR: Rgb = Rgb {
    r: 64,
    g: 64,
    b: 64,
};
const BLACK: Rgb = Rgb { r: 0, g: 0, b: 0 };

const MODES: &[mode_select::Mode] = &[
    option(Mode::Static),
    option(Mode::Breathe),
    option(Mode::Blink),
    option(Mode::Rainbow),
    option(Mode::Jump),
];

const fn option(mode: Mode) -> mode_select::Mode<'static> {
    mode_select::Mode::new(mode as u8, mode.label(), &[])
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub on: bool,
    pub level: u8,
    /// Linear-light colour at full brightness.
    pub color: Rgb,
    pub mode: Mode,
}

pub struct Light {
    state: Mutex<State>,
    identify_until: Mutex<Option<Instant>>,
    on_off_changed: Notification<CriticalSectionRawMutex>,
    pub level_changed: Notification<CriticalSectionRawMutex>,
    pub color_changed: Notification<CriticalSectionRawMutex>,
}

impl Light {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                on: false,
                level: 0,
                color: BLACK,
                mode: Mode::Static,
            }),
            identify_until: Mutex::new(None),
            on_off_changed: Notification::new(),
            level_changed: Notification::new(),
            color_changed: Notification::new(),
        }
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap());
    }

    pub fn state(&self) -> State {
        *self.state.lock().unwrap()
    }

    /// Keep the level equal to `CurrentLevel` across on/off changes.
    ///
    /// Off drives the light to the minimum level, then `LevelControlHandler` restores the
    /// attribute without driving the light. Commands that find the attribute at their target
    /// do not drive it either, so the light would turn on at the minimum level.
    pub async fn sync_level(&self, level_control: &impl SceneClusterHandler) -> ! {
        loop {
            self.on_off_changed.wait().await;

            match current_level(level_control) {
                Ok(Some(level)) => self.update(|state| state.level = level),
                Ok(None) => (),
                Err(e) => error!("light: reading the level failed: {e}"),
            }
        }
    }

    /// Drive the strip of `N` pixels that `write` sends a frame to, within `budget_ma`.
    pub fn render<const N: usize, E: Display>(
        &self,
        budget_ma: u32,
        mut write: impl FnMut(&[Rgb; N]) -> Result<(), E>,
    ) -> ! {
        let mut start = Instant::now();
        let mut shown = self.state();

        loop {
            let state = self.state();
            if state.mode != shown.mode {
                start = Instant::now();
            }
            let elapsed_ms = start.elapsed().as_millis() as u64;

            let mut pixels = [BLACK; N];
            if state.on {
                effects::render(
                    state.mode,
                    elapsed_ms,
                    state.color,
                    state.level,
                    &mut pixels,
                );
            }

            if state != shown {
                shown = state;
                let Rgb { r, g, b } = pixels[0];
                info!(
                    "light: on={} level={} mode={} rgb0={r},{g},{b}",
                    state.on,
                    state.level,
                    state.mode.label(),
                );
            }

            let identify_until = *self.identify_until.lock().unwrap();
            if identify_until.is_some_and(|until| Instant::now() < until) {
                let lit = elapsed_ms / IDENTIFY_HALF_PERIOD_MS % 2 == 0;
                pixels.fill(if lit { IDENTIFY_COLOR } else { BLACK });
            }

            limit_current(&mut pixels, budget_ma);

            if let Err(e) = write(&pixels) {
                error!("light: strip write failed: {e}");
            }

            std::thread::sleep(FRAME);
        }
    }
}

/// `CurrentLevel`, read the way a scene captures it: the handler has no public getter.
fn current_level(level_control: &impl SceneClusterHandler) -> Result<Option<u8>, Error> {
    let mut buf = [0; 32];
    let mut writer = WriteBuf::new(&mut buf);

    level_control
        .capture(AttributeValuePairStructArrayBuilder::new(
            TLVWriteParent::new("CurrentLevel", &mut writer),
            &TLVTag::Anonymous,
        )?)?
        .end()?;

    let len = writer.get_tail();
    let values = TLVArray::<AttributeValuePairStruct>::new(TLVElement::new(&buf[..len]))?;

    for value in values.iter() {
        let value = value?;
        if value.attribute_id()? == lc::AttributeId::CurrentLevel as u32 {
            return Ok(value.value_unsigned_8()?);
        }
    }

    Ok(None)
}

impl OnOffHooks for Light {
    const CLUSTER: Cluster<'static> = oo::FULL_CLUSTER
        .with_revision(6)
        .with_features(oo::Feature::LIGHTING.bits())
        .with_attrs(with!(
            required;
            oo::AttributeId::OnOff
                | oo::AttributeId::GlobalSceneControl
                | oo::AttributeId::OnTime
                | oo::AttributeId::OffWaitTime
                | oo::AttributeId::StartUpOnOff
        ))
        .with_cmds(with!(
            oo::CommandId::Off
                | oo::CommandId::On
                | oo::CommandId::Toggle
                | oo::CommandId::OffWithEffect
                | oo::CommandId::OnWithRecallGlobalScene
                | oo::CommandId::OnWithTimedOff
        ));

    const ON_OFF: bool = true;

    fn set_on_off(&self, on: bool) {
        self.update(|state| state.on = on);
        self.on_off_changed.notify();
    }

    async fn handle_off_with_effect(&self, _effect: EffectVariantEnum) {}
}

impl LevelControlHooks for Light {
    const MIN_LEVEL: u8 = 1;
    const MAX_LEVEL: u8 = 254;
    const FASTEST_RATE: u8 = 50;
    const CURRENT_LEVEL: Option<u8> = Some(128);
    const CLUSTER: Cluster<'static> = lc::FULL_CLUSTER
        .with_features(
            level_control::Feature::LIGHTING.bits() | level_control::Feature::ON_OFF.bits(),
        )
        .with_attrs(with!(
            required;
            lc::AttributeId::CurrentLevel
                | lc::AttributeId::RemainingTime
                | lc::AttributeId::MinLevel
                | lc::AttributeId::MaxLevel
                | lc::AttributeId::OnLevel
                | lc::AttributeId::DefaultMoveRate
                | lc::AttributeId::Options
                | lc::AttributeId::StartUpCurrentLevel
        ))
        .with_cmds(with!(
            lc::CommandId::MoveToLevel
                | lc::CommandId::Move
                | lc::CommandId::Step
                | lc::CommandId::Stop
                | lc::CommandId::MoveToLevelWithOnOff
                | lc::CommandId::MoveWithOnOff
                | lc::CommandId::StepWithOnOff
                | lc::CommandId::StopWithOnOff
        ));

    fn set_device_level(&self, level: u8) -> Result<Option<u8>, ()> {
        // The level of a scene is not checked upstream
        let level = level.min(Self::MAX_LEVEL);
        self.update(|state| state.level = level);
        self.level_changed.notify();
        Ok(Some(level))
    }
}

impl ColorControlHooks for Light {
    const CLUSTER: Cluster<'static> = cc::FULL_CLUSTER
        .with_features(
            // Without ENHANCED_HUE rs-matter leaves the hue out of a scene
            cc::Feature::HUE_AND_SATURATION.bits()
                | cc::Feature::ENHANCED_HUE.bits()
                | cc::Feature::XY.bits()
                | cc::Feature::COLOR_TEMPERATURE.bits(),
        )
        .with_attrs(with!(
            required;
            cc::AttributeId::CurrentHue
                | cc::AttributeId::CurrentSaturation
                | cc::AttributeId::EnhancedCurrentHue
                | cc::AttributeId::CurrentX
                | cc::AttributeId::CurrentY
                | cc::AttributeId::RemainingTime
                | cc::AttributeId::ColorTemperatureMireds
                | cc::AttributeId::ColorTempPhysicalMinMireds
                | cc::AttributeId::ColorTempPhysicalMaxMireds
                | cc::AttributeId::StartUpColorTemperatureMireds
                | cc::AttributeId::CoupleColorTempToLevelMinMireds
        ))
        .with_cmds(with!(
            cc::CommandId::MoveToHue
                | cc::CommandId::MoveHue
                | cc::CommandId::StepHue
                | cc::CommandId::MoveToSaturation
                | cc::CommandId::MoveSaturation
                | cc::CommandId::StepSaturation
                | cc::CommandId::MoveToHueAndSaturation
                | cc::CommandId::EnhancedMoveToHue
                | cc::CommandId::EnhancedMoveHue
                | cc::CommandId::EnhancedStepHue
                | cc::CommandId::EnhancedMoveToHueAndSaturation
                | cc::CommandId::MoveToColor
                | cc::CommandId::MoveColor
                | cc::CommandId::StepColor
                | cc::CommandId::MoveToColorTemperature
                | cc::CommandId::MoveColorTemperature
                | cc::CommandId::StepColorTemperature
                | cc::CommandId::StopMoveStep
        ));

    const COLOR: Option<SetDeviceColor> = Some(SetDeviceColor::ColorTemperature { mireds: 370 });
    const COLOR_CAPABILITIES: ColorCapabilitiesBitmap = ColorCapabilitiesBitmap::from_bits_truncate(
        ColorCapabilitiesBitmap::HUE_SATURATION.bits()
            | ColorCapabilitiesBitmap::ENHANCED_HUE.bits()
            | ColorCapabilitiesBitmap::XY.bits()
            | ColorCapabilitiesBitmap::COLOR_TEMPERATURE.bits(),
    );
    const COLOR_TEMP_PHYSICAL_MIN_MIREDS: u16 = 153;
    const COLOR_TEMP_PHYSICAL_MAX_MIREDS: u16 = 500;
    const COUPLE_COLOR_TEMP_TO_LEVEL_MIN_MIREDS: u16 = Self::COLOR_TEMP_PHYSICAL_MIN_MIREDS;

    fn set_device_color(&self, target: SetDeviceColor) -> Result<(), ()> {
        let (r, g, b) = target.to_rgb(RgbGamma::Linear);
        self.update(|state| state.color = Rgb { r, g, b });
        self.color_changed.notify();
        Ok(())
    }
}

impl IdentifyHooks for Light {
    fn identify_type(&self) -> IdentifyTypeEnum {
        IdentifyTypeEnum::LightOutput
    }

    fn identify(&self, action: IdentifyAction) {
        let mut until = self.identify_until.lock().unwrap();

        *until = match action {
            IdentifyAction::Time(secs) => Some(Instant::now() + Duration::from_secs(secs.into())),
            IdentifyAction::Cancel
            | IdentifyAction::Effect(
                EffectIdentifierEnum::FinishEffect | EffectIdentifierEnum::StopEffect,
                _,
            ) => None,
            IdentifyAction::Effect(effect, _) => {
                let duration = match effect {
                    EffectIdentifierEnum::Breathe => Duration::from_secs(15),
                    EffectIdentifierEnum::ChannelChange => Duration::from_secs(8),
                    _ => Duration::from_secs(1),
                };
                (*until).max(Some(Instant::now() + duration))
            }
        };
    }
}

impl ModeSelectHooks for Light {
    const CLUSTER: Cluster<'static> = mode_select::CLUSTER;

    fn description(&self) -> &str {
        "Effect"
    }

    fn supported_modes(&self) -> &[mode_select::Mode<'_>] {
        MODES
    }

    fn change_to_mode(&self, mode: ModeId) -> Result<(), Error> {
        let mode = Mode::from_u8(mode).ok_or(ErrorCode::ConstraintError)?;
        self.update(|state| state.mode = mode);
        Ok(())
    }
}
