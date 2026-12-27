//! The BOOT button: a short press selects the next mode, a long one asks for a factory reset.

use effects::Mode;

use esp_idf_svc::hal::gpio::{Input, PinDriver};

use log::{error, info};

use rs_matter_espidf::matter::dm::clusters::mode_select::{ModeSelectHandler, ModeSelectHooks};
use rs_matter_espidf::matter::dm::{
    AsyncHandler, HandlerContext, MatchContext, ReadContext, ReadReply,
};
use rs_matter_espidf::matter::error::{Error, ErrorCode};
use rs_matter_espidf::matter::utils::sync::Notification;
use rs_matter_espidf::matter::utils::timers::{Duration, Instant, Timer};

const POLL: Duration = Duration::from_millis(20);
const DEBOUNCE: Duration = Duration::from_millis(40);
const RESET_HOLD: Duration = Duration::from_secs(5);

/// Serves no cluster: it is in the handler chain for the `run` hook alone, whose context is
/// what reports the new mode to the subscribers.
pub struct Button<'a, H> {
    pub pin: PinDriver<'a, Input>,
    pub endpoint: u16,
    pub mode_select: &'a ModeSelectHandler<H>,
    pub factory_reset: &'a Notification,
}

impl<H: ModeSelectHooks> AsyncHandler for Button<'_, H> {
    async fn read(&self, _ctx: impl ReadContext, _reply: impl ReadReply) -> Result<(), Error> {
        Err(ErrorCode::AttributeNotFound.into())
    }

    fn bump_dataver(&self, _ctx: impl MatchContext) {}

    async fn run(&self, ctx: impl HandlerContext) -> Result<(), Error> {
        // Still down from the hold that caused the restart
        while self.pin.is_low() {
            Timer::after(POLL).await;
        }

        loop {
            while self.pin.is_high() {
                Timer::after(POLL).await;
            }

            let pressed = Instant::now();

            while self.pin.is_low() {
                if pressed.elapsed() >= RESET_HOLD {
                    info!("button: factory reset");
                    self.factory_reset.notify();
                    core::future::pending::<()>().await;
                }

                Timer::after(POLL).await;
            }

            if pressed.elapsed() >= DEBOUNCE {
                self.next_mode(&ctx);
            }
        }
    }
}

impl<H: ModeSelectHooks> Button<'_, H> {
    fn next_mode(&self, ctx: impl HandlerContext) {
        let Some(mode) = Mode::from_u8(self.mode_select.current_mode()) else {
            return;
        };

        if let Err(e) = self
            .mode_select
            .apply_mode(mode.next() as u8, self.endpoint, ctx)
        {
            error!("button: mode change failed: {e}");
        }
    }
}
