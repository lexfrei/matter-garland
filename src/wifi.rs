//! A station on the access point given at build time.

use esp_idf_svc::eventloop::{EspSystemEventLoop, EspSystemSubscription};
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::handle::RawHandle;
use esp_idf_svc::netif::EspNetif;
use esp_idf_svc::sys::{esp, esp_netif_create_ip6_linklocal, esp_netif_t, esp_wifi_connect};
use esp_idf_svc::wifi::{ClientConfiguration, Configuration, EspWifi, WifiEvent};

use log::{error, info};

const SSID: &str = env!("GARLAND_WIFI_SSID");
const PASS: &str = env!("GARLAND_WIFI_PASS");

pub struct Station {
    wifi: EspWifi<'static>,
    _events: EspSystemSubscription<'static>,
}

impl Station {
    /// Connect in the background, and again after every disconnect.
    pub fn start(
        modem: Modem<'static>,
        sysloop: EspSystemEventLoop,
    ) -> Result<Self, anyhow::Error> {
        // Without the NVS partition the driver does not store the credentials
        let mut wifi = EspWifi::new(modem, sysloop.clone(), None)?;

        wifi.set_configuration(&Configuration::Client(ClientConfiguration {
            ssid: SSID
                .try_into()
                .map_err(|_| anyhow::anyhow!("The SSID is too long"))?,
            password: PASS
                .try_into()
                .map_err(|_| anyhow::anyhow!("The Wi-Fi password is too long"))?,
            ..Default::default()
        }))?;

        let netif = wifi.sta_netif().handle() as usize;
        let events = sysloop.subscribe::<WifiEvent, _>(move |event| {
            let result = match event {
                WifiEvent::StaStarted => esp!(unsafe { esp_wifi_connect() }),
                WifiEvent::StaConnected(_) => {
                    info!("wifi: connected");
                    // Matter needs an IPv6 address, and a disconnect removes it
                    esp!(unsafe { esp_netif_create_ip6_linklocal(netif as *mut esp_netif_t) })
                }
                WifiEvent::StaDisconnected(event) => {
                    info!("wifi: disconnected, reason {}", event.reason());
                    esp!(unsafe { esp_wifi_connect() })
                }
                _ => Ok(()),
            };

            if let Err(e) = result {
                error!("wifi: {e}");
            }
        })?;

        wifi.start()?;

        Ok(Self {
            wifi,
            _events: events,
        })
    }

    pub fn netif(&self) -> &EspNetif {
        self.wifi.sta_netif()
    }
}
