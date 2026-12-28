//! Wrappers for what the rs-matter handlers accept or leave out.

use core::pin::pin;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

use rs_matter::dm::clusters::app::color_control::ColorControlHooks;
use rs_matter::dm::clusters::app::level_control::LevelControlHooks;
use rs_matter::dm::clusters::decl::color_control as cc;
use rs_matter::dm::clusters::decl::level_control as lc;
use rs_matter::dm::{
    AsyncHandler, AttrId, ClusterId, EndptId, HandlerContext, InvokeContext, InvokeReply,
    LifecycleOp, MatchContext, ReadContext, ReadReply, WriteContext,
};
use rs_matter::error::{Error, ErrorCode};
use rs_matter::tlv::TLVElement;
use rs_matter::utils::futures::select;
use rs_matter::utils::sync::Notification;
use rs_matter::utils::timers::{Duration, Timer};

use crate::light::Light;

/// The level handler, refusing a level out of range.
///
/// `LevelControlHandler` moves to the nearest one instead.
pub struct LevelCommands<H> {
    pub handler: H,
}

impl<H: AsyncHandler> AsyncHandler for LevelCommands<H> {
    async fn read(&self, ctx: impl ReadContext, reply: impl ReadReply) -> Result<(), Error> {
        self.handler.read(ctx, reply).await
    }

    async fn write(&self, ctx: impl WriteContext) -> Result<(), Error> {
        self.handler.write(ctx).await
    }

    async fn invoke(&self, ctx: impl InvokeContext, reply: impl InvokeReply) -> Result<(), Error> {
        const MOVE_TO_LEVEL: u32 = lc::CommandId::MoveToLevel as _;
        const MOVE_TO_LEVEL_WITH_ON_OFF: u32 = lc::CommandId::MoveToLevelWithOnOff as _;

        let data = ctx.data().clone();
        let level = match ctx.cmd().cmd_id {
            MOVE_TO_LEVEL => lc::MoveToLevelRequest::new(data).level()?,
            MOVE_TO_LEVEL_WITH_ON_OFF => lc::MoveToLevelWithOnOffRequest::new(data).level()?,
            _ => 0,
        };
        if level > <Light as LevelControlHooks>::MAX_LEVEL {
            return Err(ErrorCode::ConstraintError.into());
        }

        self.handler.invoke(ctx, reply).await
    }

    fn bump_dataver(&self, ctx: impl MatchContext) {
        self.handler.bump_dataver(ctx)
    }

    fn lifecycle(&self, ctx: impl HandlerContext, op: LifecycleOp) -> Result<(), Error> {
        self.handler.lifecycle(ctx, op)
    }

    async fn run(&self, ctx: impl HandlerContext) -> Result<(), Error> {
        self.handler.run(ctx).await
    }
}

/// The colour handler, refusing a StepColorTemperature with crossed bounds.
///
/// `ColorControlHandler` panics on it.
pub struct ColorCommands<H> {
    pub handler: H,
}

fn check_step_bounds(data: TLVElement<'_>) -> Result<(), Error> {
    const MIN: u16 = <Light as ColorControlHooks>::COLOR_TEMP_PHYSICAL_MIN_MIREDS;
    const MAX: u16 = <Light as ColorControlHooks>::COLOR_TEMP_PHYSICAL_MAX_MIREDS;

    let step = cc::StepColorTemperatureRequest::new(data);
    // Zero stands for the physical bound
    let min = step.color_temperature_minimum_mireds()?.max(MIN);
    let max = match step.color_temperature_maximum_mireds()? {
        0 => MAX,
        max => max.min(MAX),
    };

    if min > max {
        return Err(ErrorCode::ConstraintError.into());
    }

    Ok(())
}

impl<H: AsyncHandler> AsyncHandler for ColorCommands<H> {
    async fn read(&self, ctx: impl ReadContext, reply: impl ReadReply) -> Result<(), Error> {
        self.handler.read(ctx, reply).await
    }

    async fn write(&self, ctx: impl WriteContext) -> Result<(), Error> {
        self.handler.write(ctx).await
    }

    async fn invoke(&self, ctx: impl InvokeContext, reply: impl InvokeReply) -> Result<(), Error> {
        if ctx.cmd().cmd_id == cc::CommandId::StepColorTemperature as u32 {
            check_step_bounds(ctx.data().clone())?;
        }

        self.handler.invoke(ctx, reply).await
    }

    fn bump_dataver(&self, ctx: impl MatchContext) {
        self.handler.bump_dataver(ctx)
    }

    fn lifecycle(&self, ctx: impl HandlerContext, op: LifecycleOp) -> Result<(), Error> {
        self.handler.lifecycle(ctx, op)
    }

    async fn run(&self, ctx: impl HandlerContext) -> Result<(), Error> {
        self.handler.run(ctx).await
    }
}

/// Reports the level and the colour at most once a second, the last time after they have settled.
///
/// `LevelControlHandler` and `ColorControlHandler` do not report where a Stop command has left
/// them, and of the two hue attributes, which change together, they often report one only.
/// Serves no cluster itself.
pub struct Reports<'a> {
    pub light: &'a Light,
    pub endpoint: EndptId,
}

impl Reports<'_> {
    async fn report(
        &self,
        ctx: impl HandlerContext,
        changed: &Notification<CriticalSectionRawMutex>,
        cluster: ClusterId,
        attributes: &[AttrId],
    ) {
        loop {
            changed.wait().await;

            for attribute in attributes {
                ctx.notify_attr_changed(self.endpoint, cluster, *attribute);
            }

            // A transition makes many changes a second
            Timer::after(Duration::from_secs(1)).await;
        }
    }
}

impl AsyncHandler for Reports<'_> {
    async fn read(&self, _ctx: impl ReadContext, _reply: impl ReadReply) -> Result<(), Error> {
        Err(ErrorCode::AttributeNotFound.into())
    }

    fn bump_dataver(&self, _ctx: impl MatchContext) {}

    async fn run(&self, ctx: impl HandlerContext) -> Result<(), Error> {
        let level = pin!(self.report(
            &ctx,
            &self.light.level_changed,
            lc::FULL_CLUSTER.id,
            &[lc::AttributeId::CurrentLevel as _],
        ));
        let color = pin!(self.report(
            &ctx,
            &self.light.color_changed,
            cc::FULL_CLUSTER.id,
            &[
                cc::AttributeId::CurrentHue as _,
                cc::AttributeId::EnhancedCurrentHue as _,
                cc::AttributeId::CurrentSaturation as _,
                cc::AttributeId::CurrentX as _,
                cc::AttributeId::CurrentY as _,
                cc::AttributeId::ColorTemperatureMireds as _,
                cc::AttributeId::ColorMode as _,
                cc::AttributeId::EnhancedColorMode as _,
            ],
        ));

        select(level, color).await;

        Ok(())
    }
}
