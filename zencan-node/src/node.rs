//! Implements the core Node object
//!

use core::{convert::Infallible, marker::PhantomData, sync::atomic::Ordering};

use zencan_common::{
    can::{CanId, CanMessage},
    object_model::object_ids,
    protocol::{Heartbeat, LssIdentity, NmtCommandSpecifier, NmtState, SyncObject, LSS_RESP_ID},
    NodeId,
};

use crate::{
    emcy::{EmcySupport, NoEmcy},
    lss_slave::{LssConfig, LssSlave},
    node_frame::NodeFrame,
    node_mbox::NodeMbox,
    node_state::NmtStateAccess as _,
    object_dict::{ODEntry, ObjectDictionary, ObjectLookup},
    pdo::{MappingEntry, Pdo, N_MAPPING_PARAMS},
    sdo_server::SdoServer,
    NodeState,
};

use defmt_or_log::{debug, info};

pub type StoreNodeConfigFn<'a> = dyn FnMut(NodeId) + 'a;
pub type StoreObjectsFn<'a> = dyn Fn(&mut dyn embedded_io::Read<Error = Infallible>, usize) + 'a;
pub type StateChangeFn<'a> = dyn FnMut(&[ODEntry<'static>]) + 'a;
pub type SyncReceiveFn<'a> = dyn FnMut(SyncObject) + 'a;
pub type PdoReceiveFn<'a> = dyn for<'b> FnMut(u8, &'b [MappingEntry<'a>]);

/// Collection of callbacks events which Node object can call.
///
/// Most are optional, and may be implemented by the application or not.
#[allow(missing_debug_implementations)]
#[derive(Default)]
pub struct Callbacks<'a> {
    /// Store node config to flash
    ///
    /// An application should implement this callback in order to support storing a configured node
    /// ID persistently. It is triggered when the LSS StoreConfiguration command is received. The
    /// passed NodeId should be stored, and used when creating the [`Node`] object on the next boot.
    pub store_node_config: Option<&'a mut StoreNodeConfigFn<'a>>,

    /// Store object data to persistent flash
    ///
    /// The bytes read from the provided reader (arg 1) should be stored. The total number of bytes
    /// in the stream is given in the second arg.
    pub store_objects: Option<&'a mut StoreObjectsFn<'a>>,

    /// The RESET_APP NMT state has been entered
    ///
    /// If the application supported storing persistent object values, it should restore them now
    /// using the [`restore_stored_objects`](crate::restore_stored_objects) method. The application
    /// must reset its own state here as well, including values for any runtime-registered callback
    /// object handlers. The global default reset runs before this callback, so default values will
    /// be loaded into all storage objects.
    pub reset_app: Option<&'a mut StateChangeFn<'a>>,

    /// The RESET_COMMS NMT state has been entered
    ///
    /// During RESET COMMS, communications objects (i.e. 0x1000-0x1fff) are reset to their boot up
    /// values. Application which store persistent object values should restore ONLY THE COMM
    /// OBJECTS now, using the [`restore_stored_comm_objects`](crate::restore_stored_comm_objects)
    /// function.
    ///
    /// This event will only be triggered by an NMT RESET_COMMS command -- when a RESET_APP event
    /// occurs, only the reset_app callback is called.
    pub reset_comms: Option<&'a mut StateChangeFn<'a>>,

    /// The node is entering OPERATIONAL state
    pub enter_operational: Option<&'a mut StateChangeFn<'a>>,

    /// The node is entering the STOPPED state
    pub enter_stopped: Option<&'a mut StateChangeFn<'a>>,

    /// The node is entering the PRE-OPERATIONAL state
    pub enter_preoperational: Option<&'a mut StateChangeFn<'a>>,

    /// The node has received a SYNC object
    pub sync_received: Option<&'a mut SyncReceiveFn<'a>>,

    /// The node has received a PDO
    pub pdo_received: Option<&'a mut PdoReceiveFn<'a>>,
}

impl<'a> Callbacks<'a> {
    /// Create a new Callbacks struct with the provided send_message callback
    pub const fn new() -> Self {
        Self {
            store_node_config: None,
            store_objects: None,
            reset_app: None,
            reset_comms: None,
            enter_operational: None,
            enter_stopped: None,
            enter_preoperational: None,
            sync_received: None,
            pdo_received: None,
        }
    }
}

/// Events which a [`Node`] reports to the application
///
/// Every method has an empty default, so an implementation only overrides the events it handles.
/// [`Callbacks`] implements it from a set of optional closures, and `()` implements it with no
/// callbacks at all.
///
/// A [`Node`] is `Send` when its callbacks are, so it can be built in one context and run in
/// another, e.g. moved into an RTIC task. [`Callbacks`] holds plain closure references and is not
/// `Send`; implement this trait on a `Send` type, or use `()`, for that.
pub trait NodeCallbacks {
    /// Whether [`store_node_config`](Self::store_node_config) is implemented
    ///
    /// The node only accepts the LSS StoreConfiguration command when it is.
    fn store_node_config_supported(&self) -> bool {
        false
    }

    /// Store node config to flash; see [`Callbacks::store_node_config`]
    fn store_node_config(&mut self, _node_id: NodeId) {}

    /// Whether [`store_objects`](Self::store_objects) is implemented
    ///
    /// The node only accepts the object save command when it is.
    fn store_objects_supported(&self) -> bool {
        false
    }

    /// Store object data to persistent flash; see [`Callbacks::store_objects`]
    fn store_objects(
        &mut self,
        _reader: &mut dyn embedded_io::Read<Error = Infallible>,
        _len: usize,
    ) {
    }

    /// The RESET_APP NMT state has been entered; see [`Callbacks::reset_app`]
    fn reset_app(&mut self, _od: &[ODEntry<'static>]) {}

    /// The RESET_COMMS NMT state has been entered; see [`Callbacks::reset_comms`]
    fn reset_comms(&mut self, _od: &[ODEntry<'static>]) {}

    /// The node is entering OPERATIONAL state
    fn enter_operational(&mut self, _od: &[ODEntry<'static>]) {}

    /// The node is entering the STOPPED state
    fn enter_stopped(&mut self, _od: &[ODEntry<'static>]) {}

    /// The node is entering the PRE-OPERATIONAL state
    fn enter_preoperational(&mut self, _od: &[ODEntry<'static>]) {}

    /// The node has received a SYNC object
    fn sync_received(&mut self, _sync: SyncObject) {}

    /// The node has received a PDO
    fn pdo_received(&mut self, _pdo: u8, _mapping: &[MappingEntry<'static>]) {}
}

impl NodeCallbacks for () {}

impl NodeCallbacks for Callbacks<'_> {
    fn store_node_config_supported(&self) -> bool {
        self.store_node_config.is_some()
    }

    fn store_node_config(&mut self, node_id: NodeId) {
        if let Some(cb) = &mut self.store_node_config {
            cb(node_id)
        }
    }

    fn store_objects_supported(&self) -> bool {
        self.store_objects.is_some()
    }

    fn store_objects(
        &mut self,
        reader: &mut dyn embedded_io::Read<Error = Infallible>,
        len: usize,
    ) {
        if let Some(cb) = &mut self.store_objects {
            cb(reader, len)
        }
    }

    fn reset_app(&mut self, od: &[ODEntry<'static>]) {
        if let Some(cb) = &mut self.reset_app {
            cb(od)
        }
    }

    fn reset_comms(&mut self, od: &[ODEntry<'static>]) {
        if let Some(cb) = &mut self.reset_comms {
            cb(od)
        }
    }

    fn enter_operational(&mut self, od: &[ODEntry<'static>]) {
        if let Some(cb) = &mut self.enter_operational {
            cb(od)
        }
    }

    fn enter_stopped(&mut self, od: &[ODEntry<'static>]) {
        if let Some(cb) = &mut self.enter_stopped {
            cb(od)
        }
    }

    fn enter_preoperational(&mut self, od: &[ODEntry<'static>]) {
        if let Some(cb) = &mut self.enter_preoperational {
            cb(od)
        }
    }

    fn sync_received(&mut self, sync: SyncObject) {
        if let Some(cb) = &mut self.sync_received {
            cb(sync)
        }
    }

    fn pdo_received(&mut self, pdo: u8, mapping: &[MappingEntry<'static>]) {
        if let Some(cb) = &mut self.pdo_received {
            cb(pdo, mapping)
        }
    }
}

fn read_identity(od: &[ODEntry<'static>]) -> Option<LssIdentity> {
    let obj = od.find_object(object_ids::IDENTITY)?;
    let vendor_id = obj.read_u32(1).ok()?;
    let product_code = obj.read_u32(2).ok()?;
    let revision = obj.read_u32(3).ok()?;
    let serial = obj.read_u32(4).ok()?;
    Some(LssIdentity {
        vendor_id,
        product_code,
        revision,
        serial,
    })
}

fn read_heartbeat_period(od: &dyn ObjectLookup<'_>) -> Option<u16> {
    let obj = od.find_object(object_ids::HEARTBEAT_PRODUCER_TIME)?;
    obj.read_u16(0).ok()
}

fn read_autostart(od: &dyn ObjectLookup<'_>) -> Option<bool> {
    let obj = od.find_object(object_ids::AUTO_START)?;
    Some(obj.read_u8(0).unwrap() != 0)
}

/// The main object representing a node
///
/// # Operation
///
/// The node is run by polling the [`Node::process`] method in your application. It is safe to call
/// this method as frequently as you like. There is no hard minimum for call frequency, but calling
/// your node's responses to messages will be delayed until process is called, and this will slow
/// down communication to your node. It is recommended to register a callback using
/// [`NodeMbox::set_process_notify_callback`], and use this callback to trigger an immediate call to
/// process, e.g. by waking a task or signaling the processing thread.
///
/// `C` receives the events the node reports: see [`NodeCallbacks`]. `F` is the CAN frame type
/// exchanged with the driver through the [`NodeMbox`]: [`CanMessage`] (classic CAN, the default) or
/// [`CanFdMessage`](zencan_common::can::CanFdMessage) (CAN FD). `E` is the EMCY support of the node,
/// taken from its [`NodeState`]: [`NoEmcy`] (the default) for a node which does not produce EMCY
/// messages, which costs nothing, or [`Emcy`](crate::emcy::Emcy) for a node which has EMCY enabled
/// in its device config. [`Node::process`] then sends the EMCY messages for the errors the
/// application raises and clears; see the [`emcy`](crate::emcy) module. `M` is the number of
/// mapping entries of the node's PDOs, [`N_MAPPING_PARAMS`] by default. `F`, `E` and `M` are those
/// of the [`NodeMbox`] and [`NodeState`] the node is created with.
#[allow(missing_debug_implementations)]
pub struct Node<
    'a,
    C = Callbacks<'a>,
    F: NodeFrame = CanMessage,
    E: EmcySupport = NoEmcy,
    const M: usize = N_MAPPING_PARAMS,
> {
    node_id: NodeId,
    sdo_server: SdoServer<'static>,
    lss_slave: LssSlave,
    message_count: u32,
    od: &'static dyn ObjectDictionary<'static>,
    mbox: &'static NodeMbox<F, M>,
    state: &'static NodeState<'static, F, E, M>,
    reassigned_node_id: Option<NodeId>,
    next_heartbeat_time_us: u64,
    heartbeat_period_ms: u16,
    auto_start: bool,
    last_process_time_us: u64,
    callbacks: C,
    transmit_flag: bool,
    _callbacks_lifetime: PhantomData<&'a ()>,
}

impl<C: NodeCallbacks, F: NodeFrame, E: EmcySupport, const M: usize> Node<'_, C, F, E, M> {
    /// Create a new [`Node`]
    ///
    /// # Arguments
    ///
    /// * `node_id` - Initial node ID assignment
    /// * `mbox` - The `NODE_MBOX` object created by `zencan-build`
    /// * `state` - The `NODE_STATE` state object created by `zencan-build`
    /// * `od` - The `OD_TABLE` object containing the object dictionary created by `zencan-build`
    pub fn new(
        node_id: NodeId,
        callbacks: C,
        mbox: &'static NodeMbox<F, M>,
        state: &'static NodeState<'static, F, E, M>,
        od: &'static dyn ObjectDictionary,
    ) -> Self {
        let message_count = 0;
        let sdo_server = SdoServer::new();
        let lss_slave = LssSlave::new(LssConfig {
            identity: read_identity(od.od_table()).unwrap_or_default(),
            node_id,
            store_supported: false,
        });
        let reassigned_node_id = None;

        // Storage command is supported if the application provides a callback
        state
            .storage_context()
            .store_supported
            .store(callbacks.store_objects_supported(), Ordering::Relaxed);

        let heartbeat_period_ms = read_heartbeat_period(od).unwrap_or(0);
        let next_heartbeat_time_us = 0;
        let auto_start = read_autostart(od).unwrap_or(false);
        let last_process_time_us = 0;
        let transmit_flag = false;

        for pdo in state.rpdos().iter().chain(state.tpdos()) {
            pdo.set_node_id(node_id);
        }
        mbox.set_node_id(node_id);

        let mut node = Self {
            node_id,
            callbacks,
            sdo_server,
            lss_slave,
            message_count,
            od,
            mbox,
            state,
            reassigned_node_id,
            next_heartbeat_time_us,
            heartbeat_period_ms,
            auto_start,
            last_process_time_us,
            transmit_flag,
            _callbacks_lifetime: PhantomData,
        };

        node.reset_app();
        node
    }

    /// Manually set the node ID. Changing the node id will cause an NMT comm reset to occur,
    /// resetting communication parameter defaults and triggering a bootup heartbeat message if the
    /// ID is valid. Setting the node ID to 255 will put the node into unconfigured mode.
    /// The assignment and PDO IDs are updated together on the next process call.
    pub fn set_node_id(&mut self, node_id: NodeId) {
        self.reassigned_node_id = Some(node_id);
    }

    /// Run periodic processing
    ///
    /// This should be called periodically by the application so that the node can update it's
    /// state, send periodic messages, process received messages, etc.
    ///
    /// It is sufficient to call this based on a timer, but the [NodeMbox] object also provides a
    /// notification callback, which can be used by an application to accelerate the call to process
    /// when an action is required.
    ///
    /// # Arguments
    /// - `now_us`: A monotonic time in microseconds. This is used for measuring time and triggering
    ///   time-based actions such as heartbeat transmission or SDO timeout
    ///
    /// # Returns
    ///
    /// A boolean indicating if objects were updated. This will be true when an SDO download has
    /// been completed, or when one or more RPDOs have been received.
    // Node is generic over its callbacks, so process is compiled in the application crate, where
    // inlining it into the caller grows the binary.
    #[inline(never)]
    pub fn process(&mut self, now_us: u64) -> bool {
        let elapsed = (now_us - self.last_process_time_us) as u32;
        self.last_process_time_us = now_us;

        self.transmit_flag = false;

        let mut update_flag = false;
        if let Some(new_node_id) = self.reassigned_node_id.take() {
            self.node_id = new_node_id;
            for pdo in self.state.rpdos().iter().chain(self.state.tpdos()) {
                pdo.set_node_id(new_node_id);
            }
            self.mbox.set_node_id(new_node_id);
            self.reset_comm();
        }

        let booting = self.nmt_state() == NmtState::Bootup;
        if booting {
            // The boot-up message tells that the node is in PreOperational
            self.enter_preoperational();
            self.boot_up();
        }

        // If auto start is set on boot, and we already have an ID, we make the first transition to
        // Operational automatically
        if self.auto_start && self.node_id.is_configured() {
            // Clear flag so that we will not automatically enter operational again until reboot
            self.auto_start = false;
            // Unlike with an NMT command, everything received so far came before the transition
            self.mbox.discard_rpdos_unless_operational();
            self.enter_operational();
        }

        // Process SDO server
        let (message_sent, updated_index) =
            self.sdo_server
                .process(self.mbox.sdo_comms(), elapsed, self.od);

        self.transmit_flag |= message_sent;
        if updated_index.is_some() {
            update_flag = true;
        }

        // Read and clear the store command flag
        if self
            .state
            .storage_context()
            .store_flag
            .swap(false, Ordering::Relaxed)
        {
            // If the flag is set, and the user has provided a callback, call it
            if self.callbacks.store_objects_supported() {
                let callbacks = &mut self.callbacks;
                crate::persist::serialize(self.od.od_table(), &mut |reader, len| {
                    callbacks.store_objects(reader, len)
                });
            }
        }

        // Process NMT
        if let Some(cmd) = self.mbox.read_nmt_mbox() {
            // The mailbox only holds commands for this node
            self.message_count += 1;
            debug!("Received NMT command: {:?}", cmd);
            self.handle_nmt_command(cmd);
        }

        // A request waits in the mailbox while the transmit queue is full: once it is processed, its
        // response must go out, as the LSS master only expects one
        let lss_response = if self.mbox.transmit_queue_is_full() {
            None
        } else {
            self.lss_slave
                .process(self.mbox.lss_receiver())
                .unwrap_or(None)
        };
        if let Some(resp) = lss_response {
            self.send_message(resp.to_can_message(LSS_RESP_ID));

            if let Some(event) = self.lss_slave.pending_event() {
                info!("LSS Slave Event: {:?}", event);
                match event {
                    crate::lss_slave::LssEvent::StoreConfiguration => {
                        self.callbacks.store_node_config(self.node_id)
                    }
                    crate::lss_slave::LssEvent::ActivateBitTiming {
                        table: _,
                        index: _,
                        delay: _,
                    } => (),
                    crate::lss_slave::LssEvent::ConfigureNodeId { node_id } => {
                        self.set_node_id(node_id)
                    }
                }
            }
        }

        // A node which was just reset sends nothing until its boot-up message, on the next call
        let nmt_state = self.nmt_state();
        if self.heartbeat_period_ms != 0
            && nmt_state != NmtState::Bootup
            && now_us >= self.next_heartbeat_time_us
        {
            self.send_heartbeat(nmt_state);
            // Perform catchup if we are behind, e.g. if we have not send a heartbeat in a long
            // time because we have not been configured
            if self.next_heartbeat_time_us < now_us {
                self.next_heartbeat_time_us = now_us;
            }
        }

        // Send the EMCY messages of the errors raised or cleared by the application. Without EMCY
        // support this is compiled out, arguments included. Nothing is sent by the call which
        // boots the node: the EMCY ID has a higher priority than the boot-up message, and would
        // overtake it in the transmit queue.
        if E::ENABLED {
            let mbox = self.mbox;
            // Passing Bootup on that call sends nothing, but lets the producer learn the node ID,
            // which the default value of object 0x1014 depends on
            let nmt_state = if booting {
                NmtState::Bootup
            } else {
                self.nmt_state()
            };
            let sent = self
                .state
                .emcy()
                .process(
                    self.node_id,
                    nmt_state,
                    now_us,
                    &mut |msg| match F::try_from(msg) {
                        Ok(msg) => mbox.queue_transmit_message(msg).is_ok(),
                        Err(_) => false,
                    },
                );
            if sent {
                self.transmit_flag = true;
            }
        }

        // check if a sync has been received
        let sync = self.mbox.read_sync_flag();

        if self.nmt_state() == NmtState::Operational {
            // TODO Process RPDO when sync received

            // Swap the active TPDO flag set. Returns true if any object flags were set since last
            // toggle. Tracking the global trigger is a performance boost, at least in the frequent
            // case when no events have been triggered. The goal is for `process` to be as fast as
            // possible when it has nothing to do, so it can be called frequently with little cost.
            let global_trigger = self.state.object_flag_sync().toggle();

            for pdo in self.state.tpdos() {
                if !(pdo.valid()) {
                    continue;
                }
                let transmission_type = pdo.transmission_type();
                if transmission_type >= 254 {
                    if global_trigger && pdo.read_events() {
                        pdo.send_pdo();
                        self.transmit_flag = true;
                    }
                } else if sync.is_some() && pdo.sync_update() {
                    pdo.send_pdo();
                    self.transmit_flag = true;
                }
            }

            for pdo in self.state.tpdos() {
                pdo.clear_events();
            }

            for (i, rpdo) in self.state.rpdos().iter().enumerate() {
                if !rpdo.valid() {
                    continue;
                }
                if let Some(new_data) = rpdo.data.buffered_value.take() {
                    let accepted = rpdo.store_pdo_data(&new_data);
                    if E::ENABLED {
                        self.state
                            .emcy()
                            .rpdo_received(i as u8, new_data.len() as u8, accepted);
                    }
                    if !accepted {
                        debug!("RPDO {} ignored: {} bytes is too short", i, new_data.len());
                        continue;
                    }
                    // The copy of the mappings made for the callback grows with M. Nodes with more
                    // mapping entries than the default make it out of line, so that it is only on
                    // the stack during the callback. Nodes with the default keep it inline, which
                    // is smaller on thumbv6m.
                    if M > N_MAPPING_PARAMS {
                        self.notify_pdo_received_outlined(i as u8, rpdo);
                    } else {
                        self.notify_pdo_received(i as u8, rpdo);
                    }
                    update_flag = true;
                }
            }
        }

        // Sync callback active when in operational or preop states. It is called after PDO
        // processing, so that any pending RPDOs which are transferred on SYNC are transferred
        // before the callback is run
        if matches!(
            self.nmt_state(),
            NmtState::Operational | NmtState::PreOperational
        ) {
            if let Some(obj) = sync {
                self.callbacks.sync_received(obj);
            }
        }

        if self.transmit_flag {
            self.mbox.transmit_notify();
        }

        update_flag
    }

    /// Report a received RPDO, with its active mappings, to the callbacks
    #[inline(always)]
    fn notify_pdo_received(&mut self, index: u8, rpdo: &Pdo<'static, F, M>) {
        let mapping: heapless::Vec<MappingEntry<'static>, M> = rpdo.active_entries().collect();
        self.callbacks.pdo_received(index, mapping.as_slice());
    }

    #[inline(never)]
    fn notify_pdo_received_outlined(&mut self, index: u8, rpdo: &Pdo<'static, F, M>) {
        self.notify_pdo_received(index, rpdo);
    }

    fn handle_nmt_command(&mut self, cmd: NmtCommandSpecifier) {
        let prev_state = self.nmt_state();

        match cmd {
            NmtCommandSpecifier::Start => self.enter_operational(),
            NmtCommandSpecifier::Stop => self.enter_stopped(),
            NmtCommandSpecifier::EnterPreOp => self.enter_preoperational(),
            NmtCommandSpecifier::ResetApp => self.reset_app(),
            NmtCommandSpecifier::ResetComm => self.reset_comm(),
        }

        debug!(
            "NMT state changed from {:?} to {:?}",
            prev_state,
            self.nmt_state()
        );
    }

    /// Get the current Node ID
    pub fn node_id(&self) -> u8 {
        self.node_id.into()
    }

    /// Get the current NMT state of the node
    pub fn nmt_state(&self) -> NmtState {
        self.state.nmt_state()
    }

    /// Get the number of NMT commands received for this node
    pub fn rx_message_count(&self) -> u32 {
        self.message_count
    }

    fn sdo_tx_cob_id(&self) -> CanId {
        let node_id: u8 = self.node_id.into();
        CanId::Std(0x580 + node_id as u16)
    }

    fn sdo_rx_cob_id(&self) -> CanId {
        let node_id: u8 = self.node_id.into();
        CanId::Std(0x600 + node_id as u16)
    }

    /// Queue a message for transmission
    ///
    /// Returns false if the transmit queue is full. The message is lost then, unless the caller
    /// sends it again later.
    fn send_message(&mut self, msg: CanMessage) -> bool {
        self.transmit_flag = true;
        F::try_from(msg).is_ok_and(|msg| self.mbox.queue_transmit_message(msg).is_ok())
    }

    fn enter_operational(&mut self) {
        self.state.set_nmt_state(NmtState::Operational);
        self.callbacks.enter_operational(self.od.od_table());
    }

    fn enter_stopped(&mut self) {
        self.state.set_nmt_state(NmtState::Stopped);
        self.callbacks.enter_stopped(self.od.od_table());
    }

    fn enter_preoperational(&mut self) {
        self.state.set_nmt_state(NmtState::PreOperational);
        self.callbacks.enter_preoperational(self.od.od_table());
    }

    fn reset_object_values(&self, scope: crate::ResetScope) {
        self.od.reset_objects(scope);
    }

    fn prepare_reset(&mut self) {
        self.state.set_nmt_state(NmtState::PreOperational);
        self.sdo_server = SdoServer::new();
        self.mbox.reset();
        self.state
            .storage_context()
            .store_flag
            .store(false, Ordering::Relaxed);
    }

    fn finish_reset(&mut self) {
        self.heartbeat_period_ms = read_heartbeat_period(self.od).unwrap_or(0);
        self.next_heartbeat_time_us = self.last_process_time_us;
        self.state.set_nmt_state(NmtState::Bootup);
    }

    fn reset_app(&mut self) {
        self.prepare_reset();
        self.reset_object_values(crate::ResetScope::Application);
        self.state.set_nmt_state(NmtState::Bootup);

        self.callbacks.reset_app(self.od.od_table());
        self.finish_reset();
    }

    fn reset_comm(&mut self) {
        self.prepare_reset();
        self.reset_object_values(crate::ResetScope::Communication);

        self.state.set_nmt_state(NmtState::Bootup);

        self.callbacks.reset_comms(self.od.od_table());
        self.finish_reset();
    }

    fn boot_up(&mut self) {
        // Reset the LSS slave with the new ID
        self.lss_slave.update_config(LssConfig {
            identity: read_identity(self.od.od_table()).unwrap_or_default(),
            node_id: self.node_id,
            store_supported: self.callbacks.store_node_config_supported(),
        });

        if let NodeId::Configured(node_id) = self.node_id {
            info!("Booting node with ID {}", node_id.raw());
            for pdo in self.state.rpdos().iter().chain(self.state.tpdos()) {
                pdo.set_node_id(node_id.into());
            }
            self.mbox.set_sdo_rx_cob_id(Some(self.sdo_rx_cob_id()));
            self.mbox.set_sdo_tx_cob_id(Some(self.sdo_tx_cob_id()));
            // CiA 301 has the boot-up message count as the first heartbeat
            self.next_heartbeat_time_us = self.last_process_time_us;
            self.send_heartbeat(NmtState::Bootup);
        }
    }

    /// Send a heartbeat with the given state. With the state `Bootup`, it is the boot-up message.
    fn send_heartbeat(&mut self, state: NmtState) {
        if let NodeId::Configured(node_id) = self.node_id {
            let heartbeat = Heartbeat {
                node: node_id.raw(),
                toggle: false,
                state,
            };
            // While the transmit queue is full, the heartbeat stays due: the next call of process
            // sends it
            if self.send_message(heartbeat.into()) {
                self.next_heartbeat_time_us += (self.heartbeat_period_ms as u64) * 1000;
            }
        }
    }
}

// A node is built in one context and often run in another, so it must be `Send` when its
// callbacks are.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Node<'static, ()>>();
    assert_send::<Node<'static, (), CanMessage, crate::emcy::Emcy<'static>>>();
};

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use zencan_common::{
        can::{CanFdMessage, CanFrame, CanId, CanMessage},
        object_model::ObjectCode,
        protocol::{
            emcy_code, error_register, EmcyMessage, NmtCommand, NmtCommandSpecifier, NmtState,
            NodeId, ZencanMessage,
        },
    };

    use crate::{
        emcy::{Emcy, EmcyStorage, NoEmcy},
        object_dict::{
            ODEntry, ObjectAccess, ObjectDictionary, ObjectLookup, ProvidesSubObjects,
            ScalarFieldU16, ScalarFieldU8, SubInfo, SubObjectAccess,
        },
        priority_queue::PriorityQueue,
        Callbacks, Node, NodeCallbacks, NodeMbox, NodeState,
    };

    struct AutoStartObject {
        value: ScalarFieldU8,
    }

    impl AutoStartObject {
        pub fn new(value: u8) -> Self {
            Self {
                value: ScalarFieldU8::new(value),
            }
        }
    }
    impl ProvidesSubObjects for AutoStartObject {
        fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
            match sub {
                0 => Some((SubInfo::new_u8(), &self.value)),
                _ => None,
            }
        }

        fn object_code(&self) -> ObjectCode {
            ObjectCode::Var
        }
    }

    /// A read-write u8 VAR
    struct WritableObject(ScalarFieldU8);

    impl ProvidesSubObjects for WritableObject {
        fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
            (sub == 0).then_some((SubInfo::new_u8().rw_access(), &self.0))
        }

        fn object_code(&self) -> ObjectCode {
            ObjectCode::Var
        }
    }

    struct TestOd {
        entries: &'static [ODEntry<'static>],
    }

    impl ObjectLookup<'static> for TestOd {
        fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> {
            self.entries.find_object(index)
        }
    }

    impl ObjectDictionary<'static> for TestOd {
        fn od_table(&self) -> &'static [ODEntry<'static>] {
            self.entries
        }
        fn reset_objects(&self, _scope: crate::ResetScope) {}
    }

    #[test]
    fn test_node_autostart_enabled() {
        let object5000 = Box::leak(Box::new(AutoStartObject::new(1)));
        let entries = Box::leak(Box::new([ODEntry {
            index: 0x5000,
            object: object5000,
        }]));
        let od = Box::leak(Box::new(TestOd { entries }));

        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, CanMessage>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new(&[], &[], tx_queue, sdo_buffer)));
        let state = Box::leak(Box::new(NodeState::new(&[], &[])));

        let mut node = Node::new(
            NodeId::new(1).unwrap(),
            Callbacks::default(),
            mbox,
            state,
            od,
        );

        node.process(0);
        assert_eq!(NmtState::Operational, node.nmt_state());

        mbox.store_message(
            NmtCommand {
                cs: NmtCommandSpecifier::ResetApp,
                node: 1,
            }
            .into(),
        )
        .unwrap();

        node.process(0);
        node.process(0);

        assert_eq!(NmtState::PreOperational, node.nmt_state());
    }

    #[test]
    fn test_node_autostart_disabled() {
        let object5000 = Box::leak(Box::new(AutoStartObject::new(0)));
        let entries = Box::leak(Box::new([ODEntry {
            index: 0x5000,
            object: object5000,
        }]));
        let od = Box::leak(Box::new(TestOd { entries }));

        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, CanMessage>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new(&[], &[], tx_queue, sdo_buffer)));
        let state = Box::leak(Box::new(NodeState::new(&[], &[])));

        let mut node = Node::new(
            NodeId::new(1).unwrap(),
            Callbacks::default(),
            mbox,
            state,
            od,
        );

        node.process(0);
        assert_eq!(NmtState::PreOperational, node.nmt_state());
    }

    /// Build a node with an EMCY producer on the frame type `F`, with an empty object dictionary
    fn emcy_node<F: crate::NodeFrame>(
        node_id: NodeId,
    ) -> (
        Node<'static, (), F, Emcy<'static>>,
        &'static NodeMbox<F>,
        &'static Emcy<'static>,
    ) {
        let od = Box::leak(Box::new(TestOd { entries: &[] }));
        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, F>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new(&[], &[], tx_queue, sdo_buffer)));
        let storage = Box::leak(Box::new(EmcyStorage::<4, 4>::new()));
        let state = Box::leak(Box::new(NodeState::with_emcy(
            &[],
            &[],
            Emcy::new(storage, 0),
        )));
        let node = Node::new(node_id, (), mbox, state, od);
        (node, mbox, state.emcy())
    }

    #[test]
    fn test_node_sends_emcy() {
        let (mut node, mbox, emcy) = emcy_node::<CanMessage>(NodeId::new(5).unwrap());

        // An error raised before the node has booted is reported after the boot-up message, by the
        // process call which follows the one which boots the node
        emcy.raise(
            emcy_code::TEMPERATURE | 0x01,
            error_register::TEMPERATURE,
            [1, 2, 3, 4, 5],
        )
        .unwrap();
        node.process(0);
        assert_eq!(NmtState::PreOperational, node.nmt_state());
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(CanId::Std(0x705), &[0]))
        );
        assert_eq!(mbox.next_transmit_message(), None);
        node.process(100);
        let mut frames = Vec::new();
        while let Some(msg) = mbox.next_transmit_message() {
            frames.push(msg);
        }
        assert_eq!(
            frames,
            [CanMessage::new(
                CanId::Std(0x85),
                &[0x01, 0x40, 0x09, 1, 2, 3, 4, 5]
            )]
        );
        match ZencanMessage::try_from(frames[0]).unwrap() {
            ZencanMessage::Emcy(msg) => assert_eq!(
                msg,
                EmcyMessage {
                    node: 5,
                    error_code: 0x4001,
                    error_register: 0x09,
                    data: [1, 2, 3, 4, 5],
                }
            ),
            other => panic!("Expected EMCY, got {other:?}"),
        }

        // Nothing more until the error is cleared
        node.process(1000);
        assert_eq!(mbox.next_transmit_message(), None);
        assert!(emcy.clear(emcy_code::TEMPERATURE | 0x01));
        node.process(2000);
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(CanId::Std(0x85), &[0; 8]))
        );
        assert_eq!(mbox.next_transmit_message(), None);
    }

    #[test]
    fn test_node_notifies_emcy_transmission() {
        static NOTIFIED: AtomicUsize = AtomicUsize::new(0);
        let (mut node, mbox, emcy) = emcy_node::<CanMessage>(NodeId::new(5).unwrap());
        mbox.set_transmit_notify_callback(&|| {
            NOTIFIED.fetch_add(1, Ordering::Relaxed);
        });
        node.process(0);
        while mbox.next_transmit_message().is_some() {}
        let notified = NOTIFIED.load(Ordering::Relaxed);

        node.process(1);
        assert_eq!(NOTIFIED.load(Ordering::Relaxed), notified);
        emcy.raise(0x1000, 0, [0; 5]).unwrap();
        node.process(2);
        assert_eq!(NOTIFIED.load(Ordering::Relaxed), notified + 1);
    }

    #[test]
    fn test_node_keeps_emcy_while_transmit_queue_is_full() {
        let (mut node, mbox, emcy) = emcy_node::<CanMessage>(NodeId::new(5).unwrap());
        node.process(0);
        while mbox.next_transmit_message().is_some() {}

        // Fill the transmit queue of 4 frames, with frames of a higher priority
        for i in 0..4 {
            mbox.queue_transmit_message(CanMessage::new(CanId::Std(0x10), &[i]))
                .unwrap();
        }
        emcy.raise(0x1000, 0, [0; 5]).unwrap();
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        node.process(1);
        for _ in 0..3 {
            assert_eq!(mbox.next_transmit_message().unwrap().id(), CanId::Std(0x10));
        }
        // There is room for three frames now: both EMCY frames go out, in order
        node.process(2);
        assert_eq!(mbox.next_transmit_message().unwrap().id(), CanId::Std(0x10));
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(
                CanId::Std(0x85),
                &[0x00, 0x10, 0x01, 0, 0, 0, 0, 0]
            ))
        );
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(
                CanId::Std(0x85),
                &[0x01, 0x10, 0x01, 0, 0, 0, 0, 0]
            ))
        );
        assert_eq!(mbox.next_transmit_message(), None);
    }

    /// A heartbeat which is due while the transmit queue is full is delayed, not lost
    #[test]
    fn test_heartbeat_waits_for_room_in_transmit_queue() {
        const PERIOD_US: u64 = 100_000;
        const HEARTBEAT: CanMessage = CanMessage {
            data: [0x7F, 0, 0, 0, 0, 0, 0, 0],
            dlc: 1,
            rtr: false,
            id: CanId::Std(0x705),
        };

        struct HeartbeatPeriod(ScalarFieldU16);
        impl ProvidesSubObjects for HeartbeatPeriod {
            fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
                (sub == 0).then_some((SubInfo::new_u16(), &self.0))
            }

            fn object_code(&self) -> ObjectCode {
                ObjectCode::Var
            }
        }

        let period = ScalarFieldU16::new((PERIOD_US / 1000) as u16);
        let entries = Box::leak(Box::new([ODEntry {
            index: 0x1017,
            object: Box::leak(Box::new(HeartbeatPeriod(period))),
        }]));
        let od = Box::leak(Box::new(TestOd { entries }));
        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, CanMessage>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new(&[], &[], tx_queue, sdo_buffer)));
        let state = Box::leak(Box::new(NodeState::new(&[], &[])));
        let mut node = Node::new(NodeId::new(5).unwrap(), (), mbox, state, od);
        // The boot-up message is the first heartbeat, so the next one is due at PERIOD_US
        node.process(0);
        while mbox.next_transmit_message().is_some() {}
        node.process(PERIOD_US - 1);
        assert_eq!(None, mbox.next_transmit_message());

        // The queue is full of more urgent frames when the heartbeat is due, for several calls
        for i in 0..4 {
            mbox.queue_transmit_message(CanMessage::new(CanId::Std(0x85), &[i]))
                .unwrap();
        }
        node.process(PERIOD_US);
        node.process(PERIOD_US + 10);
        // As soon as one of them leaves, the heartbeat takes its place, once
        assert_eq!(CanId::Std(0x85), mbox.next_transmit_message().unwrap().id());
        node.process(PERIOD_US + 20);
        node.process(PERIOD_US + 30);
        for _ in 0..3 {
            assert_eq!(CanId::Std(0x85), mbox.next_transmit_message().unwrap().id());
        }
        assert_eq!(Some(HEARTBEAT), mbox.next_transmit_message());
        node.process(2 * PERIOD_US - 1);
        assert_eq!(None, mbox.next_transmit_message());
        node.process(2 * PERIOD_US + 20);
        assert_eq!(Some(HEARTBEAT), mbox.next_transmit_message());

        // A reset is followed by a single boot-up message, then by heartbeats
        let boot_up = CanMessage::new(CanId::Std(0x705), &[0]);
        let reset = NmtCommand {
            cs: NmtCommandSpecifier::ResetComm,
            node: 5,
        };
        const RESET_US: u64 = 7 * PERIOD_US;
        mbox.store_message(reset.into()).unwrap();
        while mbox.next_transmit_message().is_some() {}
        node.process(RESET_US);
        assert_eq!(None, mbox.next_transmit_message());
        node.process(RESET_US + 10);
        assert_eq!(Some(boot_up), mbox.next_transmit_message());
        assert_eq!(None, mbox.next_transmit_message());
        node.process(RESET_US + PERIOD_US);
        assert_eq!(None, mbox.next_transmit_message());
        node.process(RESET_US + PERIOD_US + 10);
        assert_eq!(Some(HEARTBEAT), mbox.next_transmit_message());
    }

    /// A node which starts on its own does not apply an RPDO received before that
    #[test]
    fn test_autostart_discards_rpdo_received_before() {
        use crate::pdo::{Pdo, PdoData, PdoDefaults};

        let object2000 = Box::leak(Box::new(WritableObject(ScalarFieldU8::new(1))));
        let entries = Box::leak(Box::new([
            ODEntry {
                index: 0x2000,
                object: &*object2000,
            },
            ODEntry {
                index: 0x5000,
                object: Box::leak(Box::new(AutoStartObject::new(1))),
            },
        ]));
        let od = Box::leak(Box::new(TestOd { entries }));
        // The PDOs read the NMT state of the node, as in the generated code
        struct NodeNmtState(std::sync::OnceLock<&'static NodeState<'static>>);
        impl crate::NmtStateAccess for NodeNmtState {
            fn nmt_state(&self) -> NmtState {
                self.0.get().unwrap().nmt_state()
            }
        }
        let nmt_state = Box::leak(Box::new(NodeNmtState(Default::default())));
        let data = Box::leak(Box::new(PdoData::new()));
        let defaults = Box::leak(Box::new(PdoDefaults::new(
            0x200,
            false,
            true,
            true,
            true,
            254,
            &[(0x2000 << 16) | 8],
        )));
        let rpdos = Box::leak(Box::new([Pdo::new(&*od, nmt_state, data, defaults)]));
        let state = Box::leak(Box::new(NodeState::new(rpdos, &[])));
        nmt_state.0.set(state).ok();
        rpdos[0].init_defaults();
        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, CanMessage>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new(rpdos, &[], tx_queue, sdo_buffer)));
        let mut node = Node::new(NodeId::new(1).unwrap(), (), mbox, state, od);

        let rpdo = |value| CanMessage::new(CanId::Std(0x201), &[value]);
        mbox.store_message(rpdo(2)).unwrap();
        assert!(!node.process(0));
        assert_eq!(NmtState::Operational, node.nmt_state());
        assert_eq!(1, object2000.0.load());

        mbox.store_message(rpdo(3)).unwrap();
        assert!(node.process(1));
        assert_eq!(3, object2000.0.load());
    }

    #[test]
    fn test_node_holds_emcy_until_configured_and_started() {
        let (mut node, mbox, emcy) = emcy_node::<CanMessage>(NodeId::Unconfigured);
        emcy.raise(0x1000, 0, [0; 5]).unwrap();
        node.process(0);
        assert_eq!(mbox.next_transmit_message(), None);

        // The node gets an ID: it boots, and the EMCY goes out on the matching COB-ID on the call
        // after the one which sends the boot-up message
        node.set_node_id(NodeId::new(9).unwrap());
        node.process(1);
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(CanId::Std(0x709), &[0]))
        );
        assert_eq!(mbox.next_transmit_message(), None);
        node.process(1);
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(
                CanId::Std(0x89),
                &[0x00, 0x10, 0x01, 0, 0, 0, 0, 0]
            ))
        );
        assert_eq!(mbox.next_transmit_message(), None);

        // Nothing is sent while stopped
        mbox.store_message(
            NmtCommand {
                cs: NmtCommandSpecifier::Stop,
                node: 9,
            }
            .into(),
        )
        .unwrap();
        node.process(2);
        assert_eq!(NmtState::Stopped, node.nmt_state());
        emcy.clear(0x1000);
        node.process(3);
        assert_eq!(mbox.next_transmit_message(), None);

        mbox.store_message(
            NmtCommand {
                cs: NmtCommandSpecifier::Start,
                node: 9,
            }
            .into(),
        )
        .unwrap();
        node.process(4);
        assert_eq!(
            mbox.next_transmit_message(),
            Some(CanMessage::new(CanId::Std(0x89), &[0; 8]))
        );
        assert_eq!(mbox.next_transmit_message(), None);
    }

    #[test]
    fn test_fd_node_sends_emcy_as_8_byte_fd_frame() {
        let (mut node, mbox, emcy) = emcy_node::<CanFdMessage>(NodeId::new(5).unwrap());
        node.process(0);
        while mbox.next_transmit_message().is_some() {}

        emcy.raise(emcy_code::VOLTAGE, error_register::VOLTAGE, [1, 2, 3, 4, 5])
            .unwrap();
        node.process(1);
        let frame: CanFdMessage = mbox.next_transmit_message().unwrap();
        assert_eq!(frame.id(), CanId::Std(0x85));
        assert_eq!(frame.data(), [0x00, 0x30, 0x05, 1, 2, 3, 4, 5]);
        assert_eq!(frame.len(), 8);
        assert_eq!(frame.on_wire_len(), 8);
        assert_eq!(mbox.next_transmit_message(), None);
    }

    #[test]
    fn test_node_state_without_emcy_has_no_overhead() {
        use core::mem::size_of;
        // NodeState and Node are no bigger than the same structs without the `emcy` field: the
        // field is a zero sized type
        assert_eq!(size_of::<NoEmcy>(), 0);
        assert!(
            size_of::<NodeState<'static>>()
                < size_of::<NodeState<'static, CanMessage, Emcy<'static>>>()
        );
        assert_eq!(
            size_of::<Node<'static, ()>>(),
            size_of::<Node<'static, (), CanMessage, Emcy<'static>>>()
        );
        let state: &'static NodeState<'static> = Box::leak(Box::new(NodeState::new(&[], &[])));
        let _: &NoEmcy = state.emcy();
    }

    /// Records the events a node reports, as an application's own callbacks type would
    #[derive(Default)]
    struct EventRecorder {
        events: Vec<&'static str>,
    }

    impl NodeCallbacks for EventRecorder {
        fn reset_app(&mut self, _od: &[ODEntry<'static>]) {
            self.events.push("reset_app");
        }

        fn enter_operational(&mut self, _od: &[ODEntry<'static>]) {
            self.events.push("enter_operational");
        }

        fn enter_preoperational(&mut self, _od: &[ODEntry<'static>]) {
            self.events.push("enter_preoperational");
        }
    }

    #[test]
    fn test_node_calls_custom_callbacks() {
        let object5000 = Box::leak(Box::new(AutoStartObject::new(1)));
        let entries = Box::leak(Box::new([ODEntry {
            index: 0x5000,
            object: object5000,
        }]));
        let od = Box::leak(Box::new(TestOd { entries }));

        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, CanMessage>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new(&[], &[], tx_queue, sdo_buffer)));
        let state = Box::leak(Box::new(NodeState::new(&[], &[])));

        let mut node = Node::new(
            NodeId::new(1).unwrap(),
            EventRecorder::default(),
            mbox,
            state,
            od,
        );
        node.process(0);

        mbox.store_message(
            NmtCommand {
                cs: NmtCommandSpecifier::ResetApp,
                node: 1,
            }
            .into(),
        )
        .unwrap();
        node.process(0);
        node.process(0);

        assert_eq!(
            node.callbacks.events,
            [
                "reset_app",
                "enter_preoperational",
                "enter_operational",
                "reset_app",
                "enter_preoperational",
            ]
        );
    }

    /// Records the RPDOs a node reports, as (PDO number, mapped (index, sub, length))
    #[derive(Default)]
    struct PdoRecorder {
        received: Vec<(u8, Vec<(u16, u8, u8)>)>,
    }

    impl NodeCallbacks for PdoRecorder {
        fn pdo_received(&mut self, pdo: u8, mapping: &[crate::pdo::MappingEntry<'static>]) {
            let mapping = mapping
                .iter()
                .map(|entry| (entry.index, entry.sub, entry.length))
                .collect();
            self.received.push((pdo, mapping));
        }
    }

    /// A CAN FD node whose PDOs hold 64 mapping entries reports all of them for a received RPDO
    #[test]
    fn test_node_reports_rpdo_with_64_mappings() {
        use crate::pdo::{Pdo, PdoData, PdoDefaults};
        use zencan_common::{
            can::{CanFdMessage, CanId},
            AtomicCell,
        };

        // 64 one-byte mappings of the same object: the last byte of the PDO wins
        const MAPPINGS: [u32; 64] = [(0x2000 << 16) | 8; 64];

        let object2000 = Box::leak(Box::new(WritableObject(ScalarFieldU8::new(0))));
        let entries = Box::leak(Box::new([ODEntry {
            index: 0x2000,
            object: &*object2000,
        }]));
        let od = Box::leak(Box::new(TestOd { entries }));

        let pdo_nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)));
        let data = Box::leak(Box::new(PdoData::<CanFdMessage, 64>::default()));
        let defaults = Box::leak(Box::new(PdoDefaults::new(
            0x200, false, true, true, true, 254, &MAPPINGS,
        )));
        let rpdos = Box::leak(Box::new([Pdo::new(&*od, pdo_nmt_state, data, defaults)]));
        rpdos[0].init_defaults();

        let tx_queue = Box::leak(Box::new(PriorityQueue::<4, CanFdMessage>::new()));
        let sdo_buffer = Box::leak(Box::new([0u8; 100]));
        let mbox = Box::leak(Box::new(NodeMbox::new_generic(
            rpdos,
            &[],
            tx_queue,
            sdo_buffer,
        )));
        let state = Box::leak(Box::new(NodeState::new(rpdos, &[])));
        // The frame type and the number of mapping entries are inferred from the mailbox
        let mut node = Node::new(
            NodeId::new(1).unwrap(),
            PdoRecorder::default(),
            mbox,
            state,
            od,
        );
        node.process(0);

        let start: CanMessage = NmtCommand {
            cs: NmtCommandSpecifier::Start,
            node: 1,
        }
        .into();
        mbox.store_message(start.try_into().unwrap()).unwrap();
        node.process(0);
        assert_eq!(NmtState::Operational, node.nmt_state());

        let payload: Vec<u8> = (1..=64).collect();
        mbox.store_message(CanFdMessage::new(CanId::Std(0x201), &payload))
            .unwrap();
        assert!(node.process(0));

        assert_eq!(vec![(0, vec![(0x2000, 0, 1); 64])], node.callbacks.received);
        assert_eq!(64, object2000.0.load());
    }
}
