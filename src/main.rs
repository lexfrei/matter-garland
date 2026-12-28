//! Matter-over-Thread RGB garland for ESP32-C6.

#![recursion_limit = "256"]

use core::pin::pin;

use alloc::sync::Arc;

use rs_matter_espidf::init_async_io;
use rs_matter_espidf::matter::crypto::{default_crypto, Crypto};
use rs_matter_espidf::matter::dm::clusters::app::color_control::{
    self, ColorControlHandler, ColorControlHooks,
};
use rs_matter_espidf::matter::dm::clusters::app::level_control::{
    self, LevelControlHandler, LevelControlHooks,
};
use rs_matter_espidf::matter::dm::clusters::app::on_off::{self, OnOffHandler, OnOffHooks};
use rs_matter_espidf::matter::dm::clusters::basic_info::BasicInfoConfig;
use rs_matter_espidf::matter::dm::clusters::decl::scenes_management::FULL_CLUSTER as SCENES_CLUSTER;
use rs_matter_espidf::matter::dm::clusters::desc::{self, ClusterHandler as _, DescHandler};
use rs_matter_espidf::matter::dm::clusters::groups::{ClusterHandler as _, GroupsHandler};
use rs_matter_espidf::matter::dm::clusters::identify::{self, IdentifyHandler};
use rs_matter_espidf::matter::dm::clusters::mode_select::{
    self, ModeSelectHandler, ModeSelectHooks,
};
use rs_matter_espidf::matter::dm::clusters::scenes::{ScenesHandler, ScenesState};
use rs_matter_espidf::matter::dm::devices::test::{
    DAC_PRIVKEY, TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET,
};
use rs_matter_espidf::matter::dm::devices::DEV_TYPE_EXTENDED_COLOR_LIGHT;
use rs_matter_espidf::matter::dm::endpoints::ROOT_ENDPOINT_ID;
use rs_matter_espidf::matter::dm::{Async, Dataver, EmptyHandler, Endpoint, Node};
use rs_matter_espidf::matter::persist::VENDOR_KEYS_START;
use rs_matter_espidf::matter::stack::MatterStack;
use rs_matter_espidf::matter::utils::futures::{select3, Either3};
use rs_matter_espidf::matter::utils::init::InitMaybeUninit;
use rs_matter_espidf::matter::utils::sync::Notification;
use rs_matter_espidf::matter::{clusters, devices, root_endpoint};
use rs_matter_espidf::persist::EspKvBlobStore;
use rs_matter_espidf::sw_diag::EspSwDiag;

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::gpio::{OutputPin, PinDriver, Pull};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::reset::restart;
use esp_idf_svc::hal::task::block_on;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::{esp, esp_mac_type_t_ESP_MAC_EFUSE_FACTORY, esp_read_mac, EspError};

use effects::Rgb;

use light::{ColorCommands, LevelCommands, Light, Reports};

use log::{error, info};

use static_cell::StaticCell;

#[cfg(not(feature = "wifi"))]
use {
    rs_matter_espidf::matter::stack::wireless::BTP_BUMP_SIZE,
    rs_matter_espidf::wireless::{EspMatterThread, EspThreadNetwork},
};

#[cfg(feature = "wifi")]
use {
    rs_matter_espidf::matter::dm::clusters::gen_diag::InterfaceTypeEnum,
    rs_matter_espidf::matter::dm::networks::eth::EthNetwork,
    rs_matter_espidf::matter::stack::eth::PreexistingEthernet,
    rs_matter_espidf::matter::transport::network::mdns::builtin::BuiltinMdns,
    rs_matter_espidf::netif::{EspMatterNetStack, EspMatterNetif},
};

extern crate alloc;

mod button;
#[cfg(feature = "wifi")]
mod wifi;
mod ws2812;

use button::Button;
use ws2812::{ColorOrder, Strip};

/// The vendor and product IDs stay those of the test credentials.
fn device(serial_no: &str) -> BasicInfoConfig<'_> {
    BasicInfoConfig {
        vendor_name: "lexfrei",
        product_name: "Matter Garland",
        device_name: "Matter Garland",
        serial_no,
        ..TEST_DEV_DET
    }
}

/// Pixels on the strip.
const PIXELS: usize = 100;

const COLOR_ORDER: ColorOrder = |Rgb { r, g, b }| [g, r, b];

/// What the strip may draw. A USB 2.0 port gives 500 mA, and the board needs its share.
const STRIP_BUDGET_MA: u32 = 400;

const SCENES: usize = 16;

// The keys the handlers persist their attributes under: they must not change between releases
const ON_OFF_KEY: u16 = VENDOR_KEYS_START;
const LEVEL_KEY: u16 = VENDOR_KEYS_START + 1;
const COLOR_KEY: u16 = VENDOR_KEYS_START + 2;
const MODE_KEY: u16 = VENDOR_KEYS_START + 3;

const STACK_SIZE: usize = 32 * 1024;
// The frame and the strip buffer live there
const RENDER_STACK_SIZE: usize = 4 * 1024 + 16 * PIXELS;

#[cfg(not(feature = "wifi"))]
type Network = EspThreadNetwork;
#[cfg(not(feature = "wifi"))]
const BUMP_SIZE: usize = 24000 + BTP_BUMP_SIZE;

// To Matter, an interface that is already on the network is Ethernet
#[cfg(feature = "wifi")]
type Network = EthNetwork<'static>;
#[cfg(feature = "wifi")]
const BUMP_SIZE: usize = 24000;

fn main() -> Result<(), anyhow::Error> {
    esp_idf_svc::log::init_from_env();

    info!("Starting...");

    ThreadSpawnConfiguration::set(&ThreadSpawnConfiguration {
        name: Some(c"matter"),
        ..Default::default()
    })?;

    // Run in a higher-prio thread to avoid issues with `async-io` getting
    // confused by the low priority of the ESP IDF main task
    let thread = std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(run)
        .unwrap();

    thread.join().unwrap()
}

#[inline(never)]
#[cold]
fn run() -> Result<(), anyhow::Error> {
    // `pin!` keeps the future in this frame: passed by value, `block_on` would copy it into its own
    let result = block_on(pin!(matter()));

    if let Err(e) = &result {
        error!("Matter aborted execution with error: {e:?}");
    }

    result
}

/// The factory MAC address, which is unique to the chip.
fn serial_no() -> Result<String, EspError> {
    // Not `esp_efuse_mac_get_default`: it writes 8 bytes on chips with IEEE 802.15.4
    let mut mac = [0; 6];
    esp!(unsafe { esp_read_mac(mac.as_mut_ptr(), esp_mac_type_t_ESP_MAC_EFUSE_FACTORY) })?;

    Ok(mac.iter().map(|byte| format!("{byte:02X}")).collect())
}

async fn matter() -> Result<(), anyhow::Error> {
    let serial_no = SERIAL_NO.init(serial_no()?);
    info!("Serial number: {serial_no}");

    let stack = MATTER_STACK.uninit().init_with(MatterStack::init(
        DEVICE.init(device(serial_no)),
        TEST_DEV_COMM,
        &TEST_DEV_ATT,
    ));

    info!("Matter initialized");

    let sysloop = EspSystemEventLoop::take()?;
    let nvs = EspDefaultNvsPartition::take()?;
    let peripherals = Peripherals::take()?;

    let mounted_event_fs = Arc::new(MountedEventfs::mount(6)?);
    init_async_io(mounted_event_fs.clone())?;

    let crypto = default_crypto(rand::rng(), DAC_PRIVKEY);

    let mut weak_rand = crypto.weak_rand()?;

    let strip_data_pin = peripherals.pins.gpio10;
    spawn_render(strip_data_pin)?;

    let scenes_state = SCENES_STATE.uninit().init_with(ScenesState::init());

    let on_off = OnOffHandler::new(
        Dataver::new_rand(&mut weak_rand),
        LIGHT_ENDPOINT_ID,
        ON_OFF_KEY,
        &LIGHT,
    )
    .with_scene_invalidator(scenes_state);
    let level = LevelControlHandler::new(
        Dataver::new_rand(&mut weak_rand),
        LIGHT_ENDPOINT_ID,
        LEVEL_KEY,
        &LIGHT,
    )
    .with_scene_invalidator(scenes_state);
    let color = ColorControlHandler::new(
        Dataver::new_rand(&mut weak_rand),
        LIGHT_ENDPOINT_ID,
        COLOR_KEY,
        &LIGHT,
    )
    .with_scene_invalidator(scenes_state);

    on_off.init(Some(&level));
    level.init(Some(&on_off));
    color.init(Some(&on_off));

    let mode_select = ModeSelectHandler::new(Dataver::new_rand(&mut weak_rand), MODE_KEY, &LIGHT);
    let identify = IdentifyHandler::new_with(Dataver::new_rand(&mut weak_rand), &LIGHT);
    let scenes = ScenesHandler::new(
        Dataver::new_rand(&mut weak_rand),
        stack.matter(),
        scenes_state,
        (&on_off, (&level, (&color, ()))),
    );

    let factory_reset = Notification::new();
    let button = Button {
        pin: PinDriver::input(peripherals.pins.gpio9, Pull::Up)?,
        endpoint: LIGHT_ENDPOINT_ID,
        mode_select: &mode_select,
        factory_reset: &factory_reset,
    };

    let handler = EmptyHandler
        .chain(|_, _| false, button)
        .chain(
            |_, _| false,
            Reports {
                light: &LIGHT,
                endpoint: LIGHT_ENDPOINT_ID,
            },
        )
        // The stack adds the operational network clusters (Network Commissioning,
        // General Commissioning, General Diagnostics and Wifi/Thread/Ethernet
        // Diagnostics) on top, because only it knows the network driver state.
        .chain(
            |e, _| e == ROOT_ENDPOINT_ID,
            Async(MatterStack::<0, Network>::root_handler(
                stack.matter(),
                &EspSwDiag,
                &mut weak_rand,
            )),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == <Light as OnOffHooks>::CLUSTER.id,
            Async(on_off::HandlerAdaptor(&on_off)),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == <Light as LevelControlHooks>::CLUSTER.id,
            LevelCommands {
                handler: Async(level_control::HandlerAdaptor(&level)),
            },
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == <Light as ColorControlHooks>::CLUSTER.id,
            ColorCommands {
                handler: Async(color_control::HandlerAdaptor(&color)),
            },
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == <Light as ModeSelectHooks>::CLUSTER.id,
            Async(mode_select::HandlerAdaptor(&mode_select)),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == identify::CLUSTER.id,
            Async(identify::HandlerAdaptor(&identify)),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == GroupsHandler::CLUSTER.id,
            Async(
                GroupsHandler::new_with_identify(
                    Dataver::new_rand(&mut weak_rand),
                    stack.matter(),
                    &identify,
                )
                .adapt(),
            ),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == SCENES_CLUSTER.id,
            scenes.adapt(),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == DescHandler::CLUSTER.id,
            Async(desc::DescHandler::new(Dataver::new_rand(&mut weak_rand)).adapt()),
        );

    let mut store = EspKvBlobStore::new_default(nvs.clone())?;
    stack.startup(&crypto, &mut store).await?;

    #[cfg(feature = "wifi")]
    let station = wifi::Station::start(peripherals.modem, sysloop.clone())?;
    #[cfg(feature = "wifi")]
    let mdns = MDNS.uninit().init_with(BuiltinMdns::init());

    {
        let kv = stack.kv(store);

        #[cfg(feature = "wifi")]
        let mut matter = pin!(stack.run_eth(
            PreexistingEthernet::new(
                EspMatterNetStack::new(),
                EspMatterNetif::new(station.netif(), InterfaceTypeEnum::WiFi, sysloop),
                &(),
                mdns,
            ),
            &crypto,
            (NODE, &handler),
            &kv,
            (),
        ));
        #[cfg(not(feature = "wifi"))]
        let mut matter = pin!(stack.run_thread(
            EspMatterThread::new(
                peripherals.modem,
                sysloop,
                nvs.clone(),
                mounted_event_fs,
                stack,
            ),
            &crypto,
            (NODE, &handler),
            &kv,
            (),
        ));
        let mut reset = pin!(factory_reset.wait());
        let mut sync_level = pin!(LIGHT.sync_level(&level));

        info!("About to run Matter");

        if let Either3::First(result) = select3(&mut matter, &mut reset, &mut sync_level).await {
            return Ok(result?);
        }
    }

    // Only now: the running stack holds the networks store that the reset clears
    let result: Result<(), anyhow::Error> = async {
        let store = EspKvBlobStore::new_default(nvs)?;
        Ok(stack.reset(&crypto, (NODE, &handler), store).await?)
    }
    .await;

    match result {
        Ok(()) => info!("Factory reset done, restarting"),
        Err(e) => error!("Factory reset failed, restarting: {e}"),
    }

    restart()
}

/// Render in a thread above the Matter one, so that crypto does not stall the effects.
fn spawn_render(data: impl OutputPin + 'static) -> Result<(), anyhow::Error> {
    ThreadSpawnConfiguration::set(&ThreadSpawnConfiguration {
        name: Some(c"render"),
        priority: 10,
        ..Default::default()
    })?;

    std::thread::Builder::new()
        .stack_size(RENDER_STACK_SIZE)
        .spawn(|| match Strip::<PIXELS>::new(data, COLOR_ORDER) {
            Ok(mut strip) => LIGHT.render(STRIP_BUDGET_MA, |pixels| strip.write(pixels)),
            Err(e) => error!("Strip init failed: {e}"),
        })?;

    ThreadSpawnConfiguration::set(&Default::default())?;

    Ok(())
}

static LIGHT: Light = Light::new();

static SCENES_STATE: StaticCell<ScenesState<SCENES>> = StaticCell::new();

static SERIAL_NO: StaticCell<String> = StaticCell::new();

static DEVICE: StaticCell<BasicInfoConfig> = StaticCell::new();

/// Static, as it is too big for a thread stack.
static MATTER_STACK: StaticCell<MatterStack<BUMP_SIZE, Network>> = StaticCell::new();

#[cfg(feature = "wifi")]
static MDNS: StaticCell<BuiltinMdns> = StaticCell::new();

/// Endpoint 0 (the root endpoint) always runs
/// the hidden Matter system clusters, so we pick ID=1
const LIGHT_ENDPOINT_ID: u16 = 1;

const NODE: Node = Node {
    endpoints: &[
        #[cfg(feature = "wifi")]
        root_endpoint!(eth, sw_diag(heap, watermarks, thread)),
        #[cfg(not(feature = "wifi"))]
        root_endpoint!(
            thread,
            sw_diag(heap, watermarks, thread),
            thread_diag(
                mle_counts,
                mac_counts,
                active_timestamp,
                pending_timestamp,
                delay
            )
        ),
        Endpoint::new(
            LIGHT_ENDPOINT_ID,
            devices!(DEV_TYPE_EXTENDED_COLOR_LIGHT),
            clusters!(
                DescHandler::CLUSTER,
                identify::CLUSTER,
                GroupsHandler::CLUSTER,
                <Light as OnOffHooks>::CLUSTER,
                <Light as LevelControlHooks>::CLUSTER,
                <Light as ColorControlHooks>::CLUSTER,
                SCENES_CLUSTER,
                <Light as ModeSelectHooks>::CLUSTER,
            ),
        ),
    ],
};
