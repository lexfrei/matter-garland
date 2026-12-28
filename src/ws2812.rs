//! WS2812 strip driver on top of the RMT peripheral.

use core::time::Duration;

use effects::Rgb;

use esp_idf_svc::hal::gpio::OutputPin;
use esp_idf_svc::hal::rmt::config::{TransmitConfig, TxChannelConfig};
use esp_idf_svc::hal::rmt::encoder::{BytesEncoder, BytesEncoderConfig};
use esp_idf_svc::hal::rmt::{PinState, Symbol, TxChannelDriver};
use esp_idf_svc::hal::units::Hertz;
use esp_idf_svc::sys::EspError;

const RESOLUTION: Hertz = Hertz(10_000_000);
const SHORT: Duration = Duration::from_nanos(300);
const LONG: Duration = Duration::from_nanos(900);

/// The bytes of a pixel in the order they go down the wire.
pub type ColorOrder = fn(Rgb) -> [u8; 3];

/// The LEDs latch a frame once the line has been low for 280 us, so calls to
/// [`Strip::write`] have to be further apart than that.
pub struct Strip<'d, const N: usize> {
    tx: TxChannelDriver<'d>,
    encoder: BytesEncoder,
    order: ColorOrder,
    wire: [[u8; 3]; N],
}

impl<'d, const N: usize> Strip<'d, N> {
    pub fn new(pin: impl OutputPin + 'd, order: ColorOrder) -> Result<Self, EspError> {
        let tx = TxChannelDriver::new(
            pin,
            &TxChannelConfig {
                resolution: RESOLUTION,
                ..Default::default()
            },
        )?;

        let encoder = BytesEncoder::with_config(&BytesEncoderConfig {
            bit0: Symbol::new_with(RESOLUTION, PinState::High, SHORT, PinState::Low, LONG)?,
            bit1: Symbol::new_with(RESOLUTION, PinState::High, LONG, PinState::Low, SHORT)?,
            msb_first: true,
            ..Default::default()
        })?;

        Ok(Self {
            tx,
            encoder,
            order,
            wire: [[0; 3]; N],
        })
    }

    pub fn write(&mut self, pixels: &[Rgb; N]) -> Result<(), EspError> {
        for (wire, pixel) in self.wire.iter_mut().zip(pixels) {
            *wire = (self.order)(*pixel);
        }

        self.tx.send_and_wait(
            &mut self.encoder,
            self.wire.as_flattened(),
            &TransmitConfig::default(),
        )
    }
}
