//! The light: state set by the Matter clusters, rendered by a thread of its own.

use core::time::Duration;

use std::sync::Mutex;
use std::time::Instant;

use log::{error, info};

use rs_matter_espidf::matter::dm::clusters::app::color_control::{
    ColorCapabilitiesBitmap, ColorControlHooks, RgbGamma, SetDeviceColor,
};
use rs_matter_espidf::matter::dm::clusters::app::level_control::{self, LevelControlHooks};
use rs_matter_espidf::matter::dm::clusters::app::on_off::{EffectVariantEnum, OnOffHooks};
use rs_matter_espidf::matter::dm::clusters::decl::color_control as cc;
use rs_matter_espidf::matter::dm::clusters::decl::level_control as lc;
use rs_matter_espidf::matter::dm::clusters::decl::on_off as oo;
use rs_matter_espidf::matter::dm::clusters::identify::{
    self, IdentifyAction, IdentifyHooks, IdentifyTypeEnum,
};
use rs_matter_espidf::matter::dm::Cluster;
use rs_matter_espidf::matter::with;

use crate::ws2812::{Rgb, Strip};

const FRAME: Duration = Duration::from_millis(20);
const IDENTIFY_HALF_PERIOD_MS: u128 = 500;
const IDENTIFY_COLOR: Rgb = [64, 64, 64];

#[derive(Clone, Copy, PartialEq, Eq)]
struct State {
    on: bool,
    level: u8,
    /// Linear-light colour at full brightness.
    color: Rgb,
    identify: bool,
}

pub const IDENTIFY_CLUSTER: Cluster<'static> =
    identify::CLUSTER.with_cmds(with!(identify::CommandId::Identify));

pub struct Light(Mutex<State>);

impl Light {
    pub const fn new() -> Self {
        Self(Mutex::new(State {
            on: false,
            level: 0,
            color: [0; 3],
            identify: false,
        }))
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.0.lock().unwrap());
    }

    pub fn render<const N: usize>(&self, mut strip: Strip<'_, N>) -> ! {
        let start = Instant::now();
        let mut logged = *self.0.lock().unwrap();

        loop {
            let state = *self.0.lock().unwrap();
            let elapsed = start.elapsed();

            let mut pixels = [[0; 3]; N];
            if state.on {
                pixels.fill(state.color.map(|c| scale(c, state.level)));
            }

            if logged != state {
                logged = state;
                let [r, g, b] = pixels[0];
                info!(
                    "light: on={} level={} rgb0={r},{g},{b}",
                    state.on, state.level
                );
            }

            if state.identify {
                let lit = elapsed.as_millis() / IDENTIFY_HALF_PERIOD_MS % 2 == 0;
                pixels.fill(if lit { IDENTIFY_COLOR } else { [0; 3] });
            }

            if let Err(e) = strip.write(&pixels) {
                error!("light: strip write failed: {e}");
            }

            std::thread::sleep(FRAME);
        }
    }
}

fn scale(channel: u8, level: u8) -> u8 {
    (channel as u16 * level as u16).div_ceil(<Light as LevelControlHooks>::MAX_LEVEL as u16) as u8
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
                | lc::AttributeId::OnOffTransitionTime
                | lc::AttributeId::OnLevel
                | lc::AttributeId::OnTransitionTime
                | lc::AttributeId::OffTransitionTime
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
        self.update(|state| state.level = level);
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

    fn set_device_color(&self, target: SetDeviceColor) -> Result<(), ()> {
        let (r, g, b) = target.to_rgb(RgbGamma::Linear);
        self.update(|state| state.color = [r, g, b]);
        Ok(())
    }
}

impl IdentifyHooks for Light {
    fn identify_type(&self) -> IdentifyTypeEnum {
        IdentifyTypeEnum::LightOutput
    }

    fn identify(&self, action: IdentifyAction) {
        self.update(|state| state.identify = matches!(action, IdentifyAction::Time(_)));
    }
}
