//! The clusters of the light with the real handlers of rs-matter, on a simulated clock.
//!
//! Every [`Rig::check`] compares the light, the attributes and what a subscriber was told.

use core::cell::RefCell;
use core::future::Future;
use core::num::NonZeroU8;
use core::pin::{pin, Pin};
use core::task::{Context, Poll, Waker};

use std::sync::{mpsc, Mutex, PoisonError};
use std::time::Instant;

use effects::{Mode, Rgb};

use embassy_futures::join::join;
use embassy_futures::yield_now;

use embassy_time::{with_timeout, Duration, MockDriver, Timer};

use light::{ColorCommands, LevelCommands, Light, Reports};

use rs_matter::crypto::{test_only_crypto, Crypto};
use rs_matter::dm::clusters::app::color_control::{
    self, ClusterHandler as _, ColorControlHandler, RgbGamma, SetDeviceColor,
};
use rs_matter::dm::clusters::app::level_control::{self, ClusterHandler as _, LevelControlHandler};
use rs_matter::dm::clusters::app::on_off::{self, ClusterHandler as _, OnOffHandler};
use rs_matter::dm::clusters::decl::color_control as cc;
use rs_matter::dm::clusters::decl::level_control as lc;
use rs_matter::dm::clusters::decl::on_off as oo;
use rs_matter::dm::clusters::decl::scenes_management::{self as sm, ExtensionFieldSetStruct};
use rs_matter::dm::clusters::identify::{
    self, EffectIdentifierEnum, IdentifyAction, IdentifyHooks,
};
use rs_matter::dm::clusters::mode_select::ModeSelectHooks;
use rs_matter::dm::clusters::scenes::SceneClusters;
use rs_matter::dm::{
    Async, AsyncHandler, AttrChangeNotifier, AttrDetails, AttrId, ClusterId, CmdDetails, Dataver,
    DeviceLoad, EmptyHandler, EndptId, EventEmitter, EventNumber, EventTLVWrite, HandlerContext,
    ImStats, InvokeContext, InvokeReply, InvokeReplyInstance, LifecycleOp, MatchContext, Metadata,
    Node, NodeId, OperationContext, OwnAttrChangeNotifier, OwnEventEmitter, ReadContext, ReadReply,
    TransactionId, WriteContext,
};
use rs_matter::error::{Error, ErrorCode};
use rs_matter::im::EventPriority;
use rs_matter::persist::{DummyKvBlobStore, KvBlobStoreAccess, SharedKvBlobStore};
use rs_matter::tlv::{TLVElement, TLVSequence, TLVTag, TLVWrite, TLVWriteParent};
use rs_matter::transport::MatterBuffers;
use rs_matter::utils::cell::RefCell as MatterRefCell;
use rs_matter::utils::epoch::UtcTime;
use rs_matter::utils::storage::pooled::ByteBuffers;
use rs_matter::utils::storage::WriteBuf;
use rs_matter::utils::sync::blocking::Mutex as MatterMutex;

const ENDPOINT: EndptId = 1;

const UP: Field = U8(0);
const DOWN: Field = U8(1);

/// The clock is global, so the tests take turns.
static CLOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
enum Field {
    U8(u8),
    U16(u16),
    I16(i16),
}

use Field::{I16, U16, U8};

/// The context the stack passes to the handlers, recording the reports.
struct Ctx {
    kv: MatterMutex<MatterRefCell<[u8; 1024]>>,
    buffers: MatterBuffers<1>,
    reports: RefCell<Vec<(ClusterId, AttrId)>>,
}

struct Stats;

impl ImStats for Stats {
    fn device_load(&self, _: Option<NonZeroU8>) -> DeviceLoad {
        Default::default()
    }

    fn has_subscription_for(&self, _: NonZeroU8, _: NodeId) -> bool {
        false
    }

    async fn wait_report_failed(&self) {
        core::future::pending().await
    }

    fn next_keep_alive_at(&self) -> Option<rs_matter::utils::timers::Instant> {
        None
    }
}

impl AttrChangeNotifier for Ctx {
    fn notify_attr_changed(&self, _: EndptId, cluster: ClusterId, attribute: AttrId) {
        self.reports.borrow_mut().push((cluster, attribute));
    }

    fn notify_cluster_changed(&self, _: EndptId, _: ClusterId) {}

    fn notify_endpoint_changed(&self, _: EndptId) {}

    fn notify_all_changed(&self) {}
}

impl EventEmitter for Ctx {
    fn emit_event<F>(
        &self,
        _: EndptId,
        _: ClusterId,
        _: u32,
        _: EventPriority,
        _: F,
    ) -> Result<EventNumber, Error>
    where
        F: FnOnce(EventTLVWrite<'_>) -> Result<(), Error>,
    {
        Ok(0)
    }
}

impl HandlerContext for Ctx {
    fn utc_time(&self) -> UtcTime {
        UtcTime::LastKnown(0)
    }

    fn crypto(&self) -> impl Crypto + '_ {
        test_only_crypto()
    }

    fn kv(&self) -> impl KvBlobStoreAccess + '_ {
        SharedKvBlobStore::new(DummyKvBlobStore, &self.kv)
    }

    fn metadata(&self) -> impl Metadata + '_ {
        Node { endpoints: &[] }
    }

    fn handler(&self) -> impl AsyncHandler + '_ {
        EmptyHandler
    }

    fn buffers(&self) -> impl ByteBuffers + '_ {
        &self.buffers
    }

    fn im_stats(&self) -> impl ImStats + '_ {
        Stats
    }

    fn notify_fabric_removed(&self, _: NonZeroU8) {}

    fn broadcast_lifecycle(&self, _: LifecycleOp) -> Result<(), Error> {
        Ok(())
    }
}

/// One command, or a read of an attribute.
struct Operation<'a> {
    ctx: &'a Ctx,
    command: CmdDetails,
    data: TLVElement<'a>,
}

impl AttrChangeNotifier for Operation<'_> {
    fn notify_attr_changed(&self, endpoint: EndptId, cluster: ClusterId, attribute: AttrId) {
        self.ctx.notify_attr_changed(endpoint, cluster, attribute);
    }

    fn notify_cluster_changed(&self, _: EndptId, _: ClusterId) {}

    fn notify_endpoint_changed(&self, _: EndptId) {}

    fn notify_all_changed(&self) {}
}

impl OwnAttrChangeNotifier for Operation<'_> {
    fn notify_own_attr_changed(&self, attribute: AttrId) {
        self.ctx
            .notify_attr_changed(ENDPOINT, self.command.cluster_id, attribute);
    }

    fn notify_own_cluster_changed(&self) {}

    fn notify_own_endpoint_changed(&self) {}
}

impl EventEmitter for Operation<'_> {
    fn emit_event<F>(
        &self,
        _: EndptId,
        _: ClusterId,
        _: u32,
        _: EventPriority,
        _: F,
    ) -> Result<EventNumber, Error>
    where
        F: FnOnce(EventTLVWrite<'_>) -> Result<(), Error>,
    {
        Ok(0)
    }
}

impl OwnEventEmitter for Operation<'_> {
    fn emit_own_event<F>(&self, _: u32, _: EventPriority, _: F) -> Result<EventNumber, Error>
    where
        F: FnOnce(EventTLVWrite<'_>) -> Result<(), Error>,
    {
        Ok(0)
    }
}

impl HandlerContext for Operation<'_> {
    fn utc_time(&self) -> UtcTime {
        self.ctx.utc_time()
    }

    fn crypto(&self) -> impl Crypto + '_ {
        self.ctx.crypto()
    }

    fn kv(&self) -> impl KvBlobStoreAccess + '_ {
        self.ctx.kv()
    }

    fn metadata(&self) -> impl Metadata + '_ {
        self.ctx.metadata()
    }

    fn handler(&self) -> impl AsyncHandler + '_ {
        self.ctx.handler()
    }

    fn buffers(&self) -> impl ByteBuffers + '_ {
        self.ctx.buffers()
    }

    fn im_stats(&self) -> impl ImStats + '_ {
        self.ctx.im_stats()
    }

    fn notify_fabric_removed(&self, _: NonZeroU8) {}

    fn broadcast_lifecycle(&self, _: LifecycleOp) -> Result<(), Error> {
        Ok(())
    }
}

impl MatchContext for Operation<'_> {
    fn endpt(&self) -> Option<EndptId> {
        Some(ENDPOINT)
    }

    fn cluster(&self) -> Option<ClusterId> {
        Some(self.command.cluster_id)
    }
}

impl OperationContext for Operation<'_> {
    fn transaction_id(&self) -> TransactionId {
        TransactionId::from_raw(0)
    }
}

impl InvokeContext for Operation<'_> {
    fn cmd(&self) -> &CmdDetails {
        &self.command
    }

    fn data(&self) -> &TLVElement<'_> {
        &self.data
    }
}

impl WriteContext for Operation<'_> {
    fn attr(&self) -> &AttrDetails {
        unreachable!("only the default notify_changed reads it")
    }

    fn data(&self) -> &TLVElement<'_> {
        &self.data
    }

    fn notify_changed(&self) {}
}

impl ReadContext for Operation<'_> {
    fn attr(&self) -> &AttrDetails {
        unreachable!("the handlers read plain attributes without it")
    }
}

/// The attributes that describe the light.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Attributes {
    on: bool,
    level: u8,
    enhanced_hue: u16,
    hue: u8,
    saturation: u8,
    x: u16,
    y: u16,
    mireds: u16,
    mode: cc::EnhancedColorModeEnum,
}

impl Attributes {
    fn color(&self) -> Rgb {
        let (r, g, b) = match self.mode {
            cc::EnhancedColorModeEnum::CurrentXAndCurrentY => SetDeviceColor::Xy {
                x: self.x,
                y: self.y,
            },
            cc::EnhancedColorModeEnum::ColorTemperatureMireds => SetDeviceColor::ColorTemperature {
                mireds: self.mireds,
            },
            _ => SetDeviceColor::HueSaturation {
                enhanced_hue: self.enhanced_hue,
                saturation: self.saturation,
            },
        }
        .to_rgb(RgbGamma::Linear);

        Rgb { r, g, b }
    }
}

type OnOff<'a> = OnOffHandler<'a, &'a Light, &'a Light>;
type Level<'a> = LevelControlHandler<'a, &'a Light, &'a Light>;
type Color<'a> = ColorControlHandler<'a, &'a Light, &'a Light, &'a Light>;

struct Rig<'a> {
    ctx: &'a Ctx,
    light: &'a Light,
    on_off: &'a OnOff<'a>,
    level: &'a Level<'a>,
    color: &'a Color<'a>,
    /// What a subscriber that reads every reported attribute knows.
    subscriber: RefCell<Attributes>,
}

impl<'a> Rig<'a> {
    fn attribute_access(&self) -> Operation<'_> {
        Operation {
            ctx: self.ctx,
            command: CmdDetails::new(ENDPOINT, 0, 0, 1, false, None),
            data: TLVElement::new(&[]),
        }
    }

    fn attributes(&self) -> Attributes {
        let read = || self.attribute_access();

        Attributes {
            on: self.on_off.on_off(),
            level: self
                .level
                .current_level(read())
                .unwrap()
                .into_option()
                .unwrap(),
            enhanced_hue: self.color.enhanced_current_hue(read()).unwrap(),
            hue: self.color.current_hue(read()).unwrap(),
            saturation: self.color.current_saturation(read()).unwrap(),
            x: self.color.current_x(read()).unwrap(),
            y: self.color.current_y(read()).unwrap(),
            mireds: self.color.color_temperature_mireds(read()).unwrap(),
            mode: self.color.enhanced_color_mode(read()).unwrap(),
        }
    }

    fn off_wait_time(&self) -> u16 {
        self.on_off.off_wait_time(self.attribute_access()).unwrap()
    }

    fn deliver_reports(&self) {
        const LEVEL: AttrId = lc::AttributeId::CurrentLevel as _;
        const ENHANCED_HUE: AttrId = cc::AttributeId::EnhancedCurrentHue as _;
        const HUE: AttrId = cc::AttributeId::CurrentHue as _;
        const SATURATION: AttrId = cc::AttributeId::CurrentSaturation as _;
        const X: AttrId = cc::AttributeId::CurrentX as _;
        const Y: AttrId = cc::AttributeId::CurrentY as _;
        const MIREDS: AttrId = cc::AttributeId::ColorTemperatureMireds as _;
        const MODE: AttrId = cc::AttributeId::EnhancedColorMode as _;

        let now = self.attributes();
        let mut known = self.subscriber.borrow_mut();

        for (cluster, attribute) in self.ctx.reports.borrow_mut().drain(..) {
            if cluster == oo::FULL_CLUSTER.id && attribute == oo::AttributeId::OnOff as AttrId {
                known.on = now.on;
            } else if cluster == lc::FULL_CLUSTER.id && attribute == LEVEL {
                known.level = now.level;
            } else if cluster == cc::FULL_CLUSTER.id {
                match attribute {
                    ENHANCED_HUE => known.enhanced_hue = now.enhanced_hue,
                    HUE => known.hue = now.hue,
                    SATURATION => known.saturation = now.saturation,
                    X => known.x = now.x,
                    Y => known.y = now.y,
                    MIREDS => known.mireds = now.mireds,
                    MODE => known.mode = now.mode,
                    _ => (),
                }
            }
        }
    }

    /// Let everything settle, then compare the light, the attributes and the subscriber.
    #[track_caller]
    fn check(&self, on: bool, level: u8) -> impl Future<Output = ()> + use<'_, 'a> {
        let caller = core::panic::Location::caller();

        async move {
            sleep(2500).await;

            let light = self.light.state();
            let attributes = self.attributes();
            let subscriber = *self.subscriber.borrow();

            assert_eq!((light.on, light.level), (on, level), "light, {caller}");
            assert_eq!(
                (attributes.on, attributes.level),
                (on, level),
                "attributes, {caller}"
            );
            assert_eq!(light.color, attributes.color(), "colour, {caller}");
            assert_eq!(subscriber, attributes, "reports, {caller}");
        }
    }

    async fn try_invoke(
        &self,
        handler: impl AsyncHandler,
        cluster: ClusterId,
        command: u32,
        fields: &[Field],
    ) -> Result<(), ErrorCode> {
        let mut request = [0; 64];
        let mut writer = WriteBuf::new(&mut request);
        writer.start_struct(&TLVTag::Anonymous).unwrap();
        for (tag, field) in (0..).zip(fields) {
            match field {
                U8(value) => writer.u8(&TLVTag::Context(tag), *value),
                U16(value) => writer.u16(&TLVTag::Context(tag), *value),
                I16(value) => writer.i16(&TLVTag::Context(tag), *value),
            }
            .unwrap();
        }
        writer.end_container().unwrap();
        let len = writer.get_tail();

        let details = || CmdDetails::new(ENDPOINT, cluster, command, 1, false, None);
        let mut response = [0; 128];
        let mut writer = WriteBuf::new(&mut response);
        let details_for_reply = details();

        handler
            .invoke(
                Operation {
                    ctx: self.ctx,
                    command: details(),
                    data: TLVElement::new(&request[..len]),
                },
                InvokeReplyInstance::new(&details_for_reply, &mut writer),
            )
            .await
            .map_err(|e| e.code())?;

        sleep(100).await;

        Ok(())
    }

    async fn on_off(&self, command: oo::CommandId, fields: &[Field]) {
        let handler = Async(on_off::HandlerAdaptor(self.on_off));

        self.try_invoke(handler, oo::FULL_CLUSTER.id, command as _, fields)
            .await
            .unwrap();
    }

    async fn on(&self) {
        self.on_off(oo::CommandId::On, &[]).await;
    }

    async fn off(&self) {
        self.on_off(oo::CommandId::Off, &[]).await;
    }

    async fn toggle(&self) {
        self.on_off(oo::CommandId::Toggle, &[]).await;
    }

    async fn off_with_effect(&self) {
        self.on_off(oo::CommandId::OffWithEffect, &[U8(0), U8(0)])
            .await;
    }

    async fn on_with_timed_off(&self, on_time: u16, off_wait_time: u16) {
        self.on_off(
            oo::CommandId::OnWithTimedOff,
            &[U8(0), U16(on_time), U16(off_wait_time)],
        )
        .await;
    }

    async fn try_level(&self, command: lc::CommandId, fields: &[Field]) -> Result<(), ErrorCode> {
        let handler = LevelCommands {
            handler: Async(level_control::HandlerAdaptor(self.level)),
        };

        // Every command ends in OptionsMask and OptionsOverride
        let fields = [fields, &[U8(0), U8(0)]].concat();

        self.try_invoke(handler, lc::FULL_CLUSTER.id, command as _, &fields)
            .await
    }

    async fn level(&self, command: lc::CommandId, fields: &[Field]) {
        self.try_level(command, fields).await.unwrap();
    }

    async fn fade_with_on_off(&self, level: u8, tenths: u16) {
        self.level(
            lc::CommandId::MoveToLevelWithOnOff,
            &[U8(level), U16(tenths)],
        )
        .await;
    }

    async fn move_with_on_off(&self, direction: Field, rate: u8) {
        self.level(lc::CommandId::MoveWithOnOff, &[direction, U8(rate)])
            .await;
    }

    async fn step_with_on_off(&self, direction: Field, size: u8) {
        self.level(lc::CommandId::StepWithOnOff, &[direction, U8(size), U16(0)])
            .await;
    }

    async fn stop(&self) {
        self.level(lc::CommandId::StopWithOnOff, &[]).await;
    }

    async fn try_color(&self, command: cc::CommandId, fields: &[Field]) -> Result<(), ErrorCode> {
        let handler = ColorCommands {
            handler: Async(color_control::HandlerAdaptor(self.color)),
        };
        let fields = [fields, &[U8(0), U8(0)]].concat();

        self.try_invoke(handler, cc::FULL_CLUSTER.id, command as _, &fields)
            .await
    }

    async fn color(&self, command: cc::CommandId, fields: &[Field]) {
        self.try_color(command, fields).await.unwrap();
    }

    async fn hue(&self, hue: u8) {
        self.color(
            cc::CommandId::MoveToHueAndSaturation,
            &[U8(hue), U8(254), U16(0)],
        )
        .await;
    }

    async fn mireds(&self, mireds: u16) {
        self.color(
            cc::CommandId::MoveToColorTemperature,
            &[U16(mireds), U16(0)],
        )
        .await;
    }

    async fn step_mireds(
        &self,
        step: Field,
        size: u16,
        bounds: (u16, u16),
    ) -> Result<(), ErrorCode> {
        self.try_color(
            cc::CommandId::StepColorTemperature,
            &[step, U16(size), U16(0), U16(bounds.0), U16(bounds.1)],
        )
        .await
    }

    fn scene_clusters(&self) -> impl SceneClusters + use<'_, 'a> {
        (self.on_off, (self.level, (self.color, ())))
    }

    /// What StoreScene keeps.
    fn store_scene(&self) -> Vec<u8> {
        let mut scene = [0; 128];
        let mut writer = WriteBuf::new(&mut scene);
        let _ = self
            .scene_clusters()
            .capture(ENDPOINT, TLVWriteParent::new("scene", &mut writer))
            .unwrap();
        writer.end_container().unwrap();
        let len = writer.get_tail();

        scene[..len].to_vec()
    }

    async fn recall_scene(&self, scene: &[u8]) {
        self.recall_sets(TLVSequence(scene).iter().map(Result::unwrap).collect())
            .await;
    }

    /// AddScene keeps the clusters in the order of the command.
    async fn recall_scene_backwards(&self, scene: &[u8]) {
        let mut sets: Vec<_> = TLVSequence(scene).iter().map(Result::unwrap).collect();
        sets.reverse();

        self.recall_sets(sets).await;
    }

    async fn recall_sets(&self, sets: Vec<TLVElement<'_>>) {
        let handler = Recall {
            clusters: self.scene_clusters(),
            sets,
        };

        self.try_invoke(
            handler,
            sm::FULL_CLUSTER.id,
            sm::CommandId::RecallScene as _,
            &[],
        )
        .await
        .unwrap();
    }
}

/// Applies a scene like `ScenesHandler`, which needs a whole `Matter` to find it.
struct Recall<'t, S> {
    clusters: S,
    sets: Vec<TLVElement<'t>>,
}

impl<S: SceneClusters> AsyncHandler for Recall<'_, S> {
    async fn read(&self, _ctx: impl ReadContext, _reply: impl ReadReply) -> Result<(), Error> {
        unreachable!()
    }

    async fn invoke(&self, ctx: impl InvokeContext, _reply: impl InvokeReply) -> Result<(), Error> {
        for set in &self.sets {
            let set = ExtensionFieldSetStruct::new(set.clone());

            self.clusters
                .apply(
                    &ctx,
                    ENDPOINT,
                    set.cluster_id()?,
                    &set.attribute_value_list()?,
                    0,
                )
                .await?;
        }

        Ok(())
    }

    fn bump_dataver(&self, _ctx: impl MatchContext) {}
}

async fn sleep(ms: u64) {
    Timer::after(Duration::from_millis(ms)).await;
}

async fn after_polls(polls: usize, command: impl Future<Output = ()>) {
    for _ in 0..polls {
        yield_now().await;
    }
    command.await;
}

/// Run `script` next to the handlers, on at level 60.
///
/// The script stands for the responders: like them it is polled before the handlers, and those
/// in the order of the chain in the firmware.
fn run(script: impl AsyncFnOnce(&Rig<'_>)) {
    let _turn = CLOCK.lock().unwrap_or_else(PoisonError::into_inner);
    MockDriver::get().reset();

    let ctx = Ctx {
        kv: MatterMutex::new(MatterRefCell::new([0; 1024])),
        buffers: MatterBuffers::new(),
        reports: RefCell::new(Vec::new()),
    };
    let light = Light::new();
    let on_off = OnOffHandler::new(Dataver::new(1), ENDPOINT, 1, &light);
    let level = LevelControlHandler::new(Dataver::new(2), ENDPOINT, 2, &light);
    let color = ColorControlHandler::new(Dataver::new(3), ENDPOINT, 3, &light);
    on_off.init(Some(&level));
    level.init(Some(&on_off));
    color.init(Some(&on_off));
    on_off.lifecycle(&ctx, LifecycleOp::Startup).unwrap();
    level.lifecycle(&ctx, LifecycleOp::Startup).unwrap();
    color.lifecycle(&ctx, LifecycleOp::Startup).unwrap();

    let reports = Reports {
        light: &light,
        endpoint: ENDPOINT,
    };
    let mut rig = Rig {
        ctx: &ctx,
        light: &light,
        on_off: &on_off,
        level: &level,
        color: &color,
        subscriber: RefCell::new(Attributes {
            on: false,
            level: 0,
            enhanced_hue: 0,
            hue: 0,
            saturation: 0,
            x: 0,
            y: 0,
            mireds: 0,
            mode: cc::EnhancedColorModeEnum::CurrentXAndCurrentY,
        }),
    };
    *rig.subscriber.get_mut() = rig.attributes();
    let rig = &rig;

    let mut handlers: [Pin<Box<dyn Future<Output = ()> + '_>>; 5] = [
        Box::pin(async { color.run(&ctx).await.unwrap() }),
        Box::pin(async { level.run(&ctx).await.unwrap() }),
        Box::pin(async { on_off.run(&ctx).await.unwrap() }),
        Box::pin(async { reports.run(&ctx).await.unwrap() }),
        Box::pin(async { light.sync_level(&&level).await }),
    ];
    let mut script = pin!(async {
        rig.fade_with_on_off(60, 0).await;
        rig.check(true, 60).await;
        script(rig).await;
    });
    let mut cx = Context::from_waker(Waker::noop());

    loop {
        // A signal goes through several handlers within one instant
        for _ in 0..8 {
            if let Poll::Ready(()) = script.as_mut().poll(&mut cx) {
                return;
            }
            for handler in &mut handlers {
                assert!(handler.as_mut().poll(&mut cx).is_pending());
            }
            rig.deliver_reports();
        }

        MockDriver::get().advance(Duration::from_millis(10));
    }
}

#[test]
fn off_and_on_keep_the_level() {
    run(async |rig| {
        rig.off().await;
        rig.check(false, 60).await;
        rig.on().await;
        rig.check(true, 60).await;
        rig.toggle().await;
        rig.check(false, 60).await;
        rig.toggle().await;
        rig.check(true, 60).await;
    });
}

#[test]
fn level_commands_with_on_off_turn_the_light_on() {
    run(async |rig| {
        rig.off().await;
        rig.fade_with_on_off(60, 0).await;
        rig.check(true, 60).await;

        rig.off().await;
        rig.fade_with_on_off(40, 15).await;
        rig.check(true, 40).await;

        rig.off().await;
        rig.step_with_on_off(UP, 10).await;
        rig.check(true, 50).await;

        rig.off().await;
        rig.step_with_on_off(DOWN, 10).await;
        rig.check(true, 40).await;

        rig.fade_with_on_off(254, 0).await;
        rig.off().await;
        rig.step_with_on_off(UP, 10).await;
        rig.check(true, 254).await;
    });
}

#[test]
fn level_commands_to_the_minimum_turn_the_light_off() {
    run(async |rig| {
        rig.step_with_on_off(DOWN, 200).await;
        rig.check(false, 1).await;
        rig.on().await;
        rig.check(true, 1).await;

        rig.fade_with_on_off(60, 0).await;
        rig.move_with_on_off(DOWN, 50).await;
        rig.check(false, 1).await;

        rig.fade_with_on_off(60, 0).await;
        rig.fade_with_on_off(1, 0).await;
        rig.check(false, 1).await;

        rig.fade_with_on_off(1, 0).await;
        rig.check(false, 1).await;
    });
}

#[test]
fn stopped_moves_are_reported() {
    run(async |rig| {
        rig.move_with_on_off(UP, 20).await;
        sleep(1000).await;
        rig.stop().await;
        let level = rig.light.state().level;
        assert!((75..90).contains(&level), "{level}");
        rig.check(true, level).await;

        rig.move_with_on_off(DOWN, 20).await;
        sleep(1000).await;
        rig.stop().await;
        let lower = rig.light.state().level;
        assert!(lower < level, "{lower}");
        rig.check(true, lower).await;
    });
}

#[test]
fn level_commands_without_on_off_need_execute_if_off() {
    run(async |rig| {
        rig.off().await;
        rig.level(lc::CommandId::MoveToLevel, &[U8(90), U16(0)])
            .await;
        rig.check(false, 60).await;

        rig.on().await;
        rig.level(lc::CommandId::MoveToLevel, &[U8(90), U16(0)])
            .await;
        rig.check(true, 90).await;
        rig.level(lc::CommandId::MoveToLevel, &[U8(1), U16(0)])
            .await;
        rig.check(true, 1).await;
    });
}

#[test]
fn commands_change_the_dark_light_with_execute_if_off() {
    run(async |rig| {
        rig.level
            .set_options(rig.attribute_access(), lc::OptionsBitmap::EXECUTE_IF_OFF)
            .unwrap();
        rig.color
            .set_options(rig.attribute_access(), cc::OptionsBitmap::EXECUTE_IF_OFF)
            .unwrap();
        rig.off().await;

        rig.level(lc::CommandId::MoveToLevel, &[U8(90), U16(0)])
            .await;
        rig.check(false, 90).await;
        rig.level(lc::CommandId::Step, &[UP, U8(20), U16(10)]).await;
        rig.check(false, 110).await;
        rig.mireds(200).await;
        rig.check(false, 110).await;
        assert_eq!(rig.attributes().mireds, 200);

        rig.on().await;
        rig.check(true, 110).await;
    });
}

#[test]
fn a_level_out_of_range_is_refused() {
    run(async |rig| {
        for command in [
            lc::CommandId::MoveToLevel,
            lc::CommandId::MoveToLevelWithOnOff,
        ] {
            let result = rig.try_level(command, &[U8(255), U16(0)]).await;
            assert_eq!(result, Err(ErrorCode::ConstraintError));
        }
        rig.check(true, 60).await;
    });
}

#[test]
fn an_off_scene_restores_the_level_with_execute_if_off() {
    run(async |rig| {
        rig.level
            .set_options(rig.attribute_access(), lc::OptionsBitmap::EXECUTE_IF_OFF)
            .unwrap();
        rig.fade_with_on_off(90, 0).await;
        rig.off().await;
        let off = rig.store_scene();

        rig.on().await;
        rig.fade_with_on_off(60, 0).await;
        rig.recall_scene(&off).await;
        rig.check(false, 90).await;

        rig.fade_with_on_off(60, 0).await;
        rig.fade_with_on_off(200, 50).await;
        rig.recall_scene(&off).await;
        rig.check(false, 90).await;
        sleep(5000).await;
        rig.check(false, 90).await;
    });
}

#[test]
fn an_off_scene_restores_the_level_when_it_comes_first() {
    run(async |rig| {
        rig.off().await;
        let off = rig.store_scene();

        rig.fade_with_on_off(90, 0).await;
        rig.recall_scene_backwards(&off).await;
        rig.check(false, 60).await;

        rig.off().await;
        rig.fade_with_on_off(90, 0).await;
        rig.fade_with_on_off(200, 50).await;
        rig.recall_scene_backwards(&off).await;
        rig.check(false, 60).await;
        sleep(5000).await;
        rig.check(false, 60).await;
    });
}

#[test]
fn a_level_command_right_after_off_with_effect_is_kept() {
    run(async |rig| {
        // In the same poll the two would race inside of rs-matter
        for polls in 1..4 {
            rig.fade_with_on_off(60, 0).await;
            let late = after_polls(polls, rig.fade_with_on_off(150, 0));
            join(rig.off_with_effect(), late).await;
            rig.check(true, 150).await;
        }
    });
}

#[test]
fn overlapping_recalls_both_complete() {
    run(async |rig| {
        let on = rig.store_scene();
        rig.off().await;
        let off = rig.store_scene();

        for polls in 0..4 {
            rig.fade_with_on_off(200, 50).await;
            let late = after_polls(polls, rig.recall_scene(&on));
            let both = join(rig.recall_scene(&off), late);
            with_timeout(Duration::from_secs(1), both).await.unwrap();
            rig.check(true, 60).await;
        }
    });
}

#[test]
fn overlapping_recalls_leave_one_scene_as_a_whole() {
    run(async |rig| {
        rig.fade_with_on_off(200, 0).await;
        rig.mireds(200).await;
        let on = rig.store_scene();
        rig.fade_with_on_off(90, 0).await;
        rig.mireds(300).await;
        rig.off().await;
        let off = rig.store_scene();

        for options in [
            lc::OptionsBitmap::empty(),
            lc::OptionsBitmap::EXECUTE_IF_OFF,
        ] {
            rig.level
                .set_options(rig.attribute_access(), options)
                .unwrap();

            for (first, second) in [(&off, &on), (&on, &off)] {
                for (polls, swapped) in (0..5).flat_map(|polls| [(polls, false), (polls, true)]) {
                    rig.fade_with_on_off(100, 0).await;
                    rig.mireds(250).await;
                    rig.fade_with_on_off(150, 50).await;

                    let early = rig.recall_scene(first);
                    let late = after_polls(polls, rig.recall_scene(second));
                    if swapped {
                        join(late, early).await;
                    } else {
                        join(early, late).await;
                    }
                    sleep(2500).await;

                    let Attributes {
                        on, level, mireds, ..
                    } = rig.attributes();
                    // The level of an off scene is applied with ExecuteIfOff only
                    let whole = if on {
                        (level, mireds) == (200, 200)
                    } else {
                        mireds == 300 && (options.is_empty() || level == 90)
                    };
                    assert!(
                        whole,
                        "{on} {level} {mireds}, {polls} {swapped} {options:?}"
                    );
                    rig.check(on, level).await;
                }
            }
        }
    });
}

#[test]
fn a_scene_level_out_of_range_is_limited() {
    run(async |rig| {
        rig.fade_with_on_off(77, 0).await;
        let mut scene = rig.store_scene();
        let level: Vec<_> = (0..scene.len()).filter(|i| scene[*i] == 77).collect();
        assert_eq!(level.len(), 1);
        scene[level[0]] = 255;

        rig.recall_scene(&scene).await;
        rig.check(true, 254).await;
    });
}

#[test]
fn on_with_timed_off_runs_its_course() {
    run(async |rig| {
        rig.on_with_timed_off(20, 20).await;
        assert!(rig.light.state().on);
        rig.check(false, 60).await;

        rig.on_with_timed_off(10, 0).await;
        rig.fade_with_on_off(50, 0).await;
        rig.check(false, 50).await;
        rig.on().await;
        rig.check(true, 50).await;
    });
}

#[test]
fn a_scene_that_does_not_switch_the_light_leaves_the_timer_running() {
    run(async |rig| {
        let on = rig.store_scene();

        rig.on_with_timed_off(20, 0).await;
        rig.recall_scene(&on).await;
        rig.check(false, 60).await;
    });
}

#[test]
fn scenes_restore_every_colour_mode() {
    run(async |rig| {
        rig.hue(85).await;
        let hue = rig.store_scene();
        rig.color(
            cc::CommandId::MoveToColor,
            &[U16(41943), U16(21627), U16(0)],
        )
        .await;
        let xy = rig.store_scene();
        rig.mireds(200).await;
        let mireds = rig.store_scene();
        rig.color(
            cc::CommandId::EnhancedMoveToHueAndSaturation,
            &[U16(12345), U8(200), U16(0)],
        )
        .await;
        let enhanced = rig.store_scene();
        let shown = |scene| async move {
            rig.recall_scene(scene).await;
            rig.check(true, 60).await;
            rig.attributes()
        };

        let attributes = shown(&hue).await;
        assert_eq!((attributes.hue, attributes.saturation), (85, 254));
        let attributes = shown(&xy).await;
        assert_eq!((attributes.x, attributes.y), (41943, 21627));
        assert_eq!(shown(&mireds).await.mireds, 200);
        let attributes = shown(&enhanced).await;
        assert_eq!(
            (attributes.enhanced_hue, attributes.saturation),
            (12345, 200)
        );

        rig.off().await;
        assert_eq!(shown(&mireds).await.mireds, 200);
    });
}

#[test]
fn colour_moves_are_shown_and_reported() {
    run(async |rig| {
        use cc::CommandId as Command;

        const UP: Field = U8(1);
        const DOWN: Field = U8(3);

        rig.hue(10).await;
        rig.check(true, 60).await;

        for (command, fields) in [
            (Command::MoveHue, &[UP, U8(30)][..]),
            (Command::StepHue, &[UP, U8(20), U8(0)]),
            (Command::MoveSaturation, &[DOWN, U8(40)]),
            (Command::StepSaturation, &[DOWN, U8(20), U8(0)]),
            (Command::EnhancedMoveHue, &[UP, U16(5000)]),
            (Command::EnhancedStepHue, &[UP, U16(5000), U16(0)]),
            (Command::StepColor, &[I16(-2000), I16(2000), U16(0)]),
            (Command::MoveColor, &[I16(-3000), I16(3000)]),
            (
                Command::MoveColorTemperature,
                &[UP, U16(60), U16(0), U16(0)],
            ),
            (
                Command::StepColorTemperature,
                &[DOWN, U16(50), U16(0), U16(0), U16(0)],
            ),
        ] {
            let before = rig.attributes();
            rig.color(command, fields).await;
            sleep(1000).await;
            rig.color(Command::StopMoveStep, &[]).await;
            assert_ne!(rig.attributes(), before, "{}", command as u32);
            rig.check(true, 60).await;
        }
    });
}

#[test]
fn colour_temperature_steps_stay_within_the_bounds() {
    run(async |rig| {
        const UP: Field = U8(1);
        const DOWN: Field = U8(3);

        rig.mireds(300).await;
        rig.step_mireds(UP, 50, (0, 0)).await.unwrap();
        assert_eq!(rig.attributes().mireds, 350);
        rig.step_mireds(UP, 100, (0, 400)).await.unwrap();
        assert_eq!(rig.attributes().mireds, 400);
        rig.step_mireds(DOWN, 300, (250, 0)).await.unwrap();
        assert_eq!(rig.attributes().mireds, 250);
        rig.step_mireds(DOWN, 300, (0, 0)).await.unwrap();
        assert_eq!(rig.attributes().mireds, 153);
        rig.step_mireds(UP, 10, (200, 200)).await.unwrap();
        assert_eq!(rig.attributes().mireds, 200);
        rig.check(true, 60).await;
    });
}

#[test]
fn colour_temperature_steps_with_crossed_bounds_are_refused() {
    run(async |rig| {
        rig.mireds(300).await;

        // The physical range is 153 to 500
        for bounds in [(600, 0), (0, 100), (400, 200), (501, 501)] {
            let result = rig.step_mireds(U8(1), 10, bounds).await;
            assert_eq!(result, Err(ErrorCode::ConstraintError), "{bounds:?}");
        }
        assert_eq!(rig.attributes().mireds, 300);
        rig.check(true, 60).await;
    });
}

#[test]
fn an_unknown_effect_is_refused() {
    let light = Light::new();

    light.change_to_mode(Mode::Jump as u8).unwrap();
    let result = light.change_to_mode(Mode::Jump as u8 + 1);

    assert_eq!(result.unwrap_err().code(), ErrorCode::ConstraintError);
    assert!(light.state().mode == Mode::Jump);
}

// From here to the Identify test: known limitations of rs-matter that the README lists.

#[test]
fn a_switch_by_a_scene_needs_another_command_before_the_opposite_one() {
    run(async |rig| {
        let on = rig.store_scene();
        rig.off().await;
        let off = rig.store_scene();

        for command in [oo::CommandId::On, oo::CommandId::Toggle] {
            rig.recall_scene(&on).await;
            rig.off().await;
            rig.off_with_effect().await;
            rig.check(true, 60).await;
            rig.on_off(command, &[]).await;
            rig.check(true, 60).await;
            rig.off().await;
            rig.check(false, 60).await;
        }

        for command in [oo::CommandId::Off, oo::CommandId::Toggle] {
            rig.on().await;
            rig.recall_scene(&off).await;
            rig.on().await;
            rig.fade_with_on_off(90, 0).await;
            rig.fade_with_on_off(60, 0).await;
            rig.check(false, 60).await;
            rig.on_off(command, &[]).await;
            rig.check(false, 60).await;
            rig.on().await;
            rig.check(true, 60).await;
        }
    });
}

#[test]
#[should_panic(expected = "CoupledClusterOn should not be reachable")]
fn a_level_command_after_an_off_scene_during_on_time_panics() {
    run(async |rig| {
        rig.off().await;
        let off = rig.store_scene();

        rig.on_with_timed_off(100, 0).await;
        // Between two ticks of OnTime, the next one updates the cluster
        sleep(50).await;
        let late = after_polls(3, rig.fade_with_on_off(90, 0));
        join(rig.recall_scene(&off), late).await;
    });
}

#[test]
fn off_with_effect_and_an_off_scene_leave_a_fade_running() {
    run(async |rig| {
        rig.off().await;
        let off = rig.store_scene();
        rig.on().await;

        rig.fade_with_on_off(200, 20).await;
        rig.off_with_effect().await;
        assert!(!rig.light.state().on);
        sleep(2000).await;
        rig.check(true, 200).await;

        rig.fade_with_on_off(60, 20).await;
        rig.recall_scene(&off).await;
        assert!(!rig.light.state().on);
        sleep(2000).await;
        rig.check(false, 60).await;
    });
}

#[test]
fn a_move_upwards_turns_the_light_on_at_the_end_of_the_range() {
    run(async |rig| {
        rig.off().await;
        rig.move_with_on_off(UP, 50).await;
        sleep(1000).await;
        assert!(!rig.light.state().on);
        sleep(5000).await;
        rig.check(true, 254).await;

        rig.off().await;
        rig.move_with_on_off(UP, 50).await;
        rig.check(false, 254).await;
    });
}

#[test]
fn level_commands_leave_the_light_off_during_off_wait_time() {
    run(async |rig| {
        rig.on_with_timed_off(100, 600).await;
        rig.off().await;
        assert!(rig.off_wait_time() > 0);
        rig.fade_with_on_off(90, 0).await;
        rig.check(false, 90).await;
        rig.on().await;
        rig.check(true, 90).await;
    });
}

#[test]
fn identify_blinks_over_the_light() {
    let light: &Light = Box::leak(Box::new(Light::new()));
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || light.render::<1, _>(400, |pixels| sender.send(pixels[0])));

    // Whether the light, which is off, is seen lit and dark
    let seen = |ms| {
        let from = Instant::now();
        frames.try_iter().for_each(drop);
        // One frame can be on its way
        let _ = frames.recv();

        let mut seen = (false, false);
        while from.elapsed().as_millis() < ms {
            match frames.recv().unwrap() {
                Rgb { r: 0, g: 0, b: 0 } => seen.1 = true,
                _ => seen.0 = true,
            }
        }
        seen
    };
    let effect = |effect| IdentifyAction::Effect(effect, identify::EffectVariantEnum::Default);

    assert_eq!(seen(600), (false, true));

    light.identify(effect(EffectIdentifierEnum::Blink));
    assert_eq!(seen(950), (true, true));
    std::thread::sleep(core::time::Duration::from_millis(100));
    assert_eq!(seen(600), (false, true));

    light.identify(IdentifyAction::Time(60));
    light.identify(effect(EffectIdentifierEnum::Blink));
    std::thread::sleep(core::time::Duration::from_millis(1100));
    assert_eq!(seen(1100), (true, true));

    for stop in [
        IdentifyAction::Cancel,
        effect(EffectIdentifierEnum::FinishEffect),
        effect(EffectIdentifierEnum::StopEffect),
    ] {
        light.identify(IdentifyAction::Time(60));
        light.identify(stop);
        assert_eq!(seen(600), (false, true));
    }
}
