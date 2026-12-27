//! Matter-over-Thread RGB garland for ESP32-C6.

#![recursion_limit = "256"]

use core::pin::pin;

use alloc::sync::Arc;

use rs_matter_espidf::init_async_io;
use rs_matter_espidf::matter::crypto::{default_crypto, Crypto};
use rs_matter_espidf::matter::dm::clusters::app::on_off::{
    self, EffectVariantEnum, OnOffHandler, OnOffHooks,
};
use rs_matter_espidf::matter::dm::clusters::decl::on_off as on_off_cluster;
use rs_matter_espidf::matter::dm::clusters::desc::{self, ClusterHandler as _, DescHandler};
use rs_matter_espidf::matter::dm::devices::test::{
    DAC_PRIVKEY, TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET,
};
use rs_matter_espidf::matter::dm::devices::DEV_TYPE_ON_OFF_LIGHT;
use rs_matter_espidf::matter::dm::endpoints::ROOT_ENDPOINT_ID;
use rs_matter_espidf::matter::dm::{Async, Cluster, Dataver, EmptyHandler, Endpoint, Node};
use rs_matter_espidf::matter::persist::VENDOR_KEYS_START;
use rs_matter_espidf::matter::stack::wireless::BTP_BUMP_SIZE;
use rs_matter_espidf::matter::stack::MatterStack;
use rs_matter_espidf::matter::utils::init::InitMaybeUninit;
use rs_matter_espidf::matter::{clusters, devices, root_endpoint, with};
use rs_matter_espidf::persist::EspKvBlobStore;
use rs_matter_espidf::sw_diag::EspSwDiag;
use rs_matter_espidf::wireless::{EspMatterThread, EspThreadNetwork};

use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::hal::task::block_on;
use esp_idf_svc::hal::task::thread::ThreadSpawnConfiguration;
use esp_idf_svc::io::vfs::MountedEventfs;
use esp_idf_svc::nvs::EspDefaultNvsPartition;

use log::{error, info};

use std::sync::Mutex;

use static_cell::StaticCell;

extern crate alloc;

mod ws2812;

use ws2812::Strip;

/// Pixels on the strip. The data line is GPIO8, see where the strip is created.
const PIXELS: usize = 1;

const STACK_SIZE: usize = 10 * 1024;
const BUMP_SIZE: usize = 20000 + BTP_BUMP_SIZE;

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

async fn matter() -> Result<(), anyhow::Error> {
    let stack = MATTER_STACK.uninit().init_with(MatterStack::init(
        &TEST_DEV_DET,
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

    let light = Light(Mutex::new(Strip::new(peripherals.pins.gpio8)?));

    let on_off = OnOffHandler::new_standalone(
        Dataver::new_rand(&mut weak_rand),
        LIGHT_ENDPOINT_ID,
        VENDOR_KEYS_START,
        light,
    );

    let handler = EmptyHandler
        // The stack adds the operational network clusters (Network Commissioning,
        // General Commissioning, General Diagnostics and Wifi/Thread/Ethernet
        // Diagnostics) on top, because only it knows the network driver state.
        .chain(
            |e, _| e == ROOT_ENDPOINT_ID,
            Async(MatterStack::<0, EspThreadNetwork>::root_handler(
                stack.matter(),
                &EspSwDiag,
                &mut weak_rand,
            )),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == Light::CLUSTER.id,
            Async(on_off::HandlerAdaptor(&on_off)),
        )
        .chain(
            |e, c| e == LIGHT_ENDPOINT_ID && c == DescHandler::CLUSTER.id,
            Async(desc::DescHandler::new(Dataver::new_rand(&mut weak_rand)).adapt()),
        );

    let mut store = EspKvBlobStore::new_default(nvs.clone())?;
    stack.startup(&crypto, &mut store).await?;

    let kv = stack.kv(store);

    let matter = pin!(stack.run_thread(
        EspMatterThread::new(peripherals.modem, sysloop, nvs, mounted_event_fs, stack),
        &crypto,
        (NODE, handler),
        &kv,
        (),
    ));

    info!("Async Matter task runner initialized");

    info!("About to run Matter");

    matter.await?;

    Ok(())
}

/// Static, as it is too big for a thread stack.
static MATTER_STACK: StaticCell<MatterStack<BUMP_SIZE, EspThreadNetwork>> = StaticCell::new();

/// Endpoint 0 (the root endpoint) always runs
/// the hidden Matter system clusters, so we pick ID=1
const LIGHT_ENDPOINT_ID: u16 = 1;

const NODE: Node = Node {
    endpoints: &[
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
            devices!(DEV_TYPE_ON_OFF_LIGHT),
            clusters!(DescHandler::CLUSTER, Light::CLUSTER),
        ),
    ],
};

struct Light(Mutex<Strip<'static, PIXELS>>);

impl OnOffHooks for Light {
    const CLUSTER: Cluster<'static> = on_off_cluster::FULL_CLUSTER
        .with_revision(6)
        .with_attrs(with!(required; on_off_cluster::AttributeId::OnOff))
        .with_cmds(with!(
            on_off_cluster::CommandId::Off
                | on_off_cluster::CommandId::On
                | on_off_cluster::CommandId::Toggle
        ));

    const ON_OFF: bool = true;

    fn set_on_off(&self, on: bool) {
        let channel = if on { 64 } else { 0 };

        if let Err(e) = self.0.lock().unwrap().write(&[[channel; 3]; PIXELS]) {
            error!("Strip write failed: {e}");
        }
    }

    async fn handle_off_with_effect(&self, _effect: EffectVariantEnum) {}
}
