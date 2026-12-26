//! Implementation of PDO configuration objects and PDO transmission
//!
//! ## PDO Default Configuration
//!
//! PDO default configuration can be controlled in the device config, so that PDOs may be mapped to
//! certain object and enabled by default in a device. This is done in the `[pdos]` section of the
//! config, which is defined by the
//! [`PdoDefaultConfig`](https://docs.rs/zencan-build/latest/zencan_build/device_config/struct.PdoDefaultConfig.html)
//! struct.
//!
//! The default PDO COB ID may be specified as an absolute value, or it may be offset by the node ID
//! at runtime.
//!
//! An object can only be mapped, by default or at runtime, if its `pdo_mapping` in the device config
//! allows it for the direction of the PDO, and if its access type does: an RPDO writes the object, a
//! TPDO reads it. An RPDO must map the whole object, unless it is a string; a TPDO may map only the
//! first bytes of any object.
//!
//! Each PDO maps up to 8 objects by default ([`N_MAPPING_PARAMS`]). `max_mappings` sets another
//! limit, from 1 to 64, for all the PDOs of the device.
//!
//! Example default PDO config:
//!
//! ```toml
//! [pdos]
//! num_rpdo = 4
//! num_tpdo = 4
//! # The maximum number of mapping entries per PDO. 8 is the default.
//! max_mappings = 8
//!
//! # Enable TPDO1 to send on 0x200 + NODE_ID
//! [pdos.tpdo.1]
//! enabled = true
//! cob_id = 0x200
//! add_node_id = true
//! transmission_type = 254
//! mappings = [
//!     { index=0x2000, sub=1, size=32 },
//! ]
//!
//! # Configure RPDO0 to receive on extended ID 0x5000
//! [pdos.rpdo.0]
//! enabled = true
//! extended = true
//! rtr_disabled = false
//! cob_id = 0x5000
//! add_node_id = false
//! transmission_type = 254
//! mappings = [
//!     { index = 0x2000, sub=2, size=32 },
//! ]
//! ```

use crate::{
    node_frame::{NodeFrame, PdoPayload},
    node_state::NmtStateAccess,
    object_dict::{
        ConstField, ObjectAccess, ObjectLookup, ProvidesSubObjects, SubInfo, SubObjectAccess,
    },
};
use zencan_common::{
    can::{CanId, CanMessage},
    object_model::{AccessType, DataType, ObjectCode, PdoMappable, PdoMapping},
    protocol::{AbortCode, NmtState, NodeId},
    AtomicCell,
};

/// The default number of mapping parameters supported per PDO
///
/// The number of mapping parameters is the const parameter `M` of [`PdoData`], [`Pdo`],
/// [`PdoCommObject`], [`PdoMappingObject`], [`NodeMbox`](crate::NodeMbox),
/// [`NodeState`](crate::NodeState) and [`Node`](crate::Node), which defaults to this value. A node
/// selects another value, from 1 to [`MAX_MAPPING_PARAMS`], with `max_mappings` in the `[pdos]`
/// section of its device config; the generated code exports it as `MAX_PDO_MAPPINGS`.
///
/// `M` bounds the number of mapped objects, not the PDO length: the mapped objects may span up to
/// [`CanFrame::MAX_LEN`](zencan_common::can::CanFrame::MAX_LEN) bytes, i.e. 8 bytes in classic CAN
/// and 64 bytes in CAN FD. As only byte-aligned mappings are supported, 8 entries are always enough
/// to fill a classic frame, and 8 entries of up to 8 bytes fill a CAN FD frame. A CAN FD PDO made
/// of smaller objects needs more entries to fill its frame. Every PDO stores `M` entries, so
/// raising it costs RAM on every PDO.
pub const N_MAPPING_PARAMS: usize = 8;

/// The largest number of mapping parameters a PDO can be built for
///
/// This is the CiA 301 limit of 0x40 mapped objects, which fills a CAN FD frame with one-byte
/// objects.
pub const MAX_MAPPING_PARAMS: usize = 64;

#[allow(missing_debug_implementations)]
#[derive(Clone, Copy)]
/// A validated PDO object mapping passed to receive callbacks.
pub struct MappingEntry<'a> {
    /// A reference to the object which is mapped
    pub object: &'a dyn ObjectAccess,
    /// The index of the mapped object
    pub index: u16,
    /// The index of the sub object mapped
    pub sub: u8,
    /// The length of the mapping in bytes
    pub length: u8,
}

#[derive(Clone, Copy)]
/// Data structure for storing a PDO object mapping
pub(crate) struct StoredMappingEntry<'a> {
    /// A reference to the object which is mapped
    pub object: Option<&'a dyn ObjectAccess>,
    /// The index of the mapped object
    pub index: u16,
    /// The index of the sub object mapped
    pub sub: u8,
    /// The length of the mapping in bytes
    pub length: u8,
}

impl<'a> StoredMappingEntry<'a> {
    /// Return a MappingEntry if this StoredMappingEntry is configured
    pub fn try_get_valid_entry(&self) -> Option<MappingEntry<'a>> {
        if self.object.is_some() {
            Some(MappingEntry {
                object: self.object.unwrap(),
                index: self.index,
                sub: self.sub,
                length: self.length,
            })
        } else {
            None
        }
    }

    pub const fn empty() -> Self {
        Self {
            object: None,
            index: 0,
            sub: 0,
            length: 0,
        }
    }
}

#[allow(missing_debug_implementations)]
/// Initialization values for a PDO
#[derive(Copy, Clone)]
pub struct PdoDefaults<'a> {
    cob_id: u32,
    flags: u8,
    transmission_type: u8,
    mappings: &'a [u32],
}

impl Default for PdoDefaults<'_> {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[allow(missing_docs)]
impl<'a> PdoDefaults<'a> {
    const ADD_NODE_ID_FLAG: usize = 0;
    const VALID_FLAG: usize = 1;
    const RTR_DISABLED_FLAG: usize = 2;
    const IS_EXTENDED_FLAG: usize = 3;
    const RPDO_FLAG: usize = 4;
    const TPDO_FLAG: usize = 5;

    /// The PDO defaults used when no other defaults are configured
    pub const DEFAULT: PdoDefaults<'a> = Self {
        cob_id: 0,
        flags: 0,
        transmission_type: 0,
        mappings: &[],
    };

    /// Create a new PdoDefaults object
    pub const fn new(
        cob_id: u32,
        extended: bool,
        add_node_id: bool,
        valid: bool,
        rtr_disabled: bool,
        transmission_type: u8,
        mappings: &'static [u32],
    ) -> Self {
        // Store flags as a single field to save those precious few bytes
        let mut flags = 0u8;
        if valid {
            flags |= 1 << Self::VALID_FLAG;
        }
        if rtr_disabled {
            flags |= 1 << Self::RTR_DISABLED_FLAG;
        }
        if add_node_id {
            flags |= 1 << Self::ADD_NODE_ID_FLAG;
        }
        if extended {
            flags |= 1 << Self::IS_EXTENDED_FLAG;
        }

        Self {
            cob_id,
            flags,
            transmission_type,
            mappings,
        }
    }

    /// Mark these as the defaults of an RPDO, which only accepts objects an RPDO can write
    ///
    /// An RPDO must map the whole of an object, unless the object is a string (visible, octet or
    /// unicode), which can be written with less data than its size.
    ///
    /// The generated code marks all its PDOs. A PDO which is marked neither as an RPDO nor as a
    /// TPDO accepts any object, whatever its access type and its `pdo_mapping`, and any part of it.
    pub const fn for_rpdo(mut self) -> Self {
        self.flags |= 1 << Self::RPDO_FLAG;
        self
    }

    /// Mark these as the defaults of a TPDO, which only accepts objects a TPDO can read
    ///
    /// See [`for_rpdo`](Self::for_rpdo).
    pub const fn for_tpdo(mut self) -> Self {
        self.flags |= 1 << Self::TPDO_FLAG;
        self
    }

    /// Return true if these are marked as the defaults of an RPDO
    const fn is_rpdo(&self) -> bool {
        self.flags & (1 << Self::RPDO_FLAG) != 0
    }

    /// Return true if the sub object may be mapped to the PDO
    ///
    /// This is the check zencan-build makes on the default mappings.
    fn accepts(&self, sub_info: &SubInfo) -> bool {
        let SubInfo {
            pdo_mapping,
            access_type,
            ..
        } = sub_info;
        let rpdo_ok = pdo_mapping.supports_rpdo() && access_type.is_writable();
        let tpdo_ok = pdo_mapping.supports_tpdo() && access_type.is_readable();
        (!self.is_rpdo() || rpdo_ok) && (self.flags & (1 << Self::TPDO_FLAG) == 0 || tpdo_ok)
    }

    pub const fn valid(&self) -> bool {
        self.flags & (1 << Self::VALID_FLAG) != 0
    }

    pub const fn rtr_disabled(&self) -> bool {
        self.flags & (1 << Self::RTR_DISABLED_FLAG) != 0
    }

    pub const fn add_node_id(&self) -> bool {
        self.flags & (1 << Self::ADD_NODE_ID_FLAG) != 0
    }

    pub const fn extended(&self) -> bool {
        self.flags & (1 << Self::IS_EXTENDED_FLAG) != 0
    }

    pub const fn can_id(&self, node_id: u8) -> CanId {
        let id = if self.add_node_id() {
            self.cob_id + node_id as u32
        } else {
            self.cob_id
        };
        if self.extended() {
            CanId::Extended(id)
        } else {
            CanId::Std(id as u16)
        }
    }
}

/// Mutable PDO storage, constructed once and reset through its cells.
///
/// `F` is the CAN frame type the PDO is exchanged in, [`CanMessage`] by default. `M` is the number
/// of mapping entries the PDO can hold, [`N_MAPPING_PARAMS`] by default and at most
/// [`MAX_MAPPING_PARAMS`]; the storage grows with it.
#[allow(missing_debug_implementations)]
pub struct PdoData<'a, F: NodeFrame = CanMessage, const M: usize = N_MAPPING_PARAMS> {
    /// Current node ID assignment; Unconfigured after default reset.
    node_id: AtomicCell<NodeId>,
    /// The COB-ID used to send or receive this PDO
    cob_id: AtomicCell<Option<CanId>>,
    /// Indicates if the PDO is enabled
    valid: AtomicCell<bool>,
    /// If set, this PDO cannot be requested via RTR
    ///
    /// Always reported as set for CAN FD, which has no remote frames.
    rtr_disabled: AtomicCell<bool>,
    /// Transmission type field (subindex 0x2)
    /// Determines when the PDO is sent/received
    ///
    /// 0 (unused): PDO is sent on receipt of SYNC, but only if the event has been triggered
    /// 1 - 240: PDO is sent on receipt of every Nth SYNC message
    /// 254: PDO is sent asynchronously on application request
    transmission_type: AtomicCell<u8>,
    /// Tracks the number of sync signals since this was last sent or received
    sync_counter: AtomicCell<u8>,
    /// The last received payload for an RPDO, or the payload ready to transmit for a TPDO
    ///
    /// This is a [`PdoBuffer<8>`](crate::PdoBuffer) for classic CAN, and a
    /// [`PdoBuffer<64>`](crate::PdoBuffer) for CAN FD.
    pub buffered_value: AtomicCell<Option<F::PdoPayload>>,
    /// Indicates how many of the values in mapping_params are valid
    ///
    /// This represents sub0 for the mapping object
    pub valid_maps: AtomicCell<u8>,
    /// The mapping parameters
    ///
    /// These specify which objects are mapped into the PDO
    pub(crate) mapping_params: [AtomicCell<StoredMappingEntry<'a>>; M],
}

impl<'a> PdoData<'a> {
    /// Construct disabled classic CAN PDO storage with no mappings or buffered frame, for the
    /// default number of mapping entries.
    ///
    /// Use [`PdoData::default`] to construct storage for another frame type or another number of
    /// mapping entries.
    pub fn new() -> Self {
        Self::default()
    }
}

impl<F: NodeFrame, const M: usize> Default for PdoData<'_, F, M> {
    /// Construct disabled PDO storage with no mappings or buffered frame.
    fn default() -> Self {
        Self::disabled()
    }
}

impl<F: NodeFrame, const M: usize> PdoData<'_, F, M> {
    // Not written in `default` itself: measured on the embedded examples, the generated code then
    // builds each PdoData on its stack and copies it, instead of clearing it in place
    fn disabled() -> Self {
        let cob_id = AtomicCell::new(None);
        let node_id = AtomicCell::new(NodeId::Unconfigured);
        let valid = AtomicCell::new(false);
        let rtr_disabled = AtomicCell::new(false);
        let transmission_type = AtomicCell::new(0);
        let sync_counter = AtomicCell::new(0);
        let buffered_value = AtomicCell::new(None);
        let valid_maps = AtomicCell::new(0);
        let mapping_params = [const { AtomicCell::new(StoredMappingEntry::empty()) }; M];
        Self {
            node_id,
            cob_id,
            valid,
            rtr_disabled,
            transmission_type,
            sync_counter,
            buffered_value,
            valid_maps,
            mapping_params,
        }
    }
}

/// Represents a single PDO state
///
/// `F` is the CAN frame type the PDO is exchanged in, [`CanMessage`] by default. `M` is the number
/// of mapping entries the PDO can hold, [`N_MAPPING_PARAMS`] by default. Both are those of the
/// [`PdoData`] the PDO is created with.
#[allow(missing_debug_implementations)]
pub struct Pdo<'a, F: NodeFrame = CanMessage, const M: usize = N_MAPPING_PARAMS> {
    /// The object dictionary
    ///
    /// PDOs have to access other objects and use this to do so
    pub od: &'a dyn ObjectLookup<'a>,
    /// Accessor for the node NMT state
    pub nmt_state: &'a dyn NmtStateAccess,
    /// The allocated storage for associated data
    pub data: &'a PdoData<'a, F, M>,
    /// The default data for the PDO
    pub defaults: &'a PdoDefaults<'a>,
}

impl<'a, F: NodeFrame, const M: usize> Pdo<'a, F, M> {
    /// Create a new PDO object
    ///
    /// The frame type and the number of mapping entries are those of `data`. Building a PDO for
    /// more than [`MAX_MAPPING_PARAMS`] mapping entries, or for none, fails to compile.
    pub const fn new(
        od: &'a dyn ObjectLookup<'a>,
        nmt_state: &'a dyn NmtStateAccess,
        data: &'a PdoData<'a, F, M>,
        defaults: &'a PdoDefaults<'a>,
    ) -> Self {
        const {
            assert!(
                M >= 1 && M <= MAX_MAPPING_PARAMS,
                "a PDO holds between 1 and 64 mapping entries"
            )
        };
        Self {
            od,
            nmt_state,
            data,
            defaults,
        }
    }

    /// Update the node ID assignment, preserving configured PDO parameters.
    pub(crate) fn set_node_id(&self, node_id: NodeId) {
        self.data.node_id.store(node_id);
    }

    /// Set the valid bit
    pub fn set_valid(&self, value: bool) {
        self.data.valid.store(value);
    }

    /// Get the valid bit value
    pub fn valid(&self) -> bool {
        self.data.valid.load()
    }

    /// Set the transmission type for this PDO
    pub fn set_transmission_type(&self, value: u8) {
        self.data.transmission_type.store(value);
    }

    /// Get the transmission type for this PDO
    pub fn transmission_type(&self) -> u8 {
        self.data.transmission_type.load()
    }

    /// Get the COB ID used for transmission of this PDO
    pub fn cob_id(&self) -> CanId {
        critical_section::with(|cs| self.cob_id_in(cs))
    }

    fn cob_id_in(&self, cs: critical_section::CriticalSection<'_>) -> CanId {
        self.data.cob_id.borrow(cs).get().unwrap_or_else(|| {
            if self.defaults.valid() {
                let id = match self.data.node_id.borrow(cs).get() {
                    NodeId::Unconfigured => 0,
                    NodeId::Configured(id) => id.raw(),
                };
                self.defaults.can_id(id)
            } else {
                CanId::std(0)
            }
        })
    }

    pub(crate) fn receive_frame(&self, msg: &F) -> bool {
        critical_section::with(|cs| {
            if self.data.valid.borrow(cs).get() && self.cob_id_in(cs) == msg.id() {
                self.data
                    .buffered_value
                    .borrow(cs)
                    .set(Some(F::PdoPayload::from_slice(msg.data())));
                true
            } else {
                false
            }
        })
    }

    /// Drop the received frame which waits to be processed, unless the node is Operational
    ///
    /// PDOs only exist in the Operational state. A frame received in another state must not be
    /// applied when the node becomes Operational, as its data may be long out of date by then.
    pub(crate) fn discard_frame_unless_operational(&self) {
        if self.nmt_state() != NmtState::Operational {
            self.data.buffered_value.store(None);
        }
    }

    pub(crate) fn take_frame(&self) -> Option<F> {
        critical_section::with(|cs| {
            let data = self.data.buffered_value.borrow(cs).take()?;
            // The payload never exceeds the frame's capacity, so this cannot fail
            F::try_new(self.cob_id_in(cs), &data).ok()
        })
    }

    /// Get the default COB ID for transmission of this PDO
    pub fn default_cob_id(&self) -> CanId {
        if !self.defaults.valid() {
            return CanId::std(0);
        }
        let defaults = self.defaults;
        let node_id = match self.data.node_id.load() {
            NodeId::Unconfigured => 0,
            NodeId::Configured(node_id) => node_id.raw(),
        };
        defaults.can_id(node_id)
    }

    /// This function should be called when a SYNC event occurs
    ///
    /// It will return true if the PDO should be sent in response to the SYNC event
    pub fn sync_update(&self) -> bool {
        if !self.data.valid.load() {
            return false;
        }

        let transmission_type = self.data.transmission_type.load();
        if transmission_type == 0 {
            // TODO: Figure out how to determine application "event" which triggers the PDO
            // For now, send every sync
            true
        } else if transmission_type <= 240 {
            // Atomically update this PDO's sync counter. If it has
            // reached the transmit threshold ("transmission_type"),
            // then reset it to zero.
            let r = self.data.sync_counter.fetch_update(|old| {
                let new = old + 1;
                if new >= transmission_type {
                    Some(0)
                } else {
                    Some(new)
                }
            });

            // We don't care if the update worked or not (because there's
            // nothing we can do about it). Just use whatever the old
            // value was.
            let cnt = match r {
                Ok(old) => old,
                Err(old) => old,
            } + 1;

            cnt == transmission_type
        } else {
            false
        }
    }

    /// Check mapped objects for TPDO event flag
    pub fn read_events(&self) -> bool {
        if !self.data.valid.load() {
            return false;
        }

        // The entries above the count, left over from an earlier mapping, do not trigger the PDO
        self.active_entries()
            .any(|param| param.object.read_event_flag(param.sub))
    }

    fn nmt_state(&self) -> NmtState {
        self.nmt_state.nmt_state()
    }

    pub(crate) fn clear_events(&self) {
        // This includes the entries above the count: an event of an object which is not mapped any
        // more must not trigger the PDO it is mapped to later
        for i in 0..self.data.mapping_params.len() {
            let param = self.data.mapping_params[i].load();
            if let Some(map_entry) = param.try_get_valid_entry() {
                map_entry.object.clear_events();
            }
        }
    }

    /// The active mapping entries
    ///
    /// The count may cover entries which were never written: this stops at the first of them.
    pub(crate) fn active_entries(&self) -> impl Iterator<Item = MappingEntry<'a>> + '_ {
        (0..M).map_while(|i| self.active_entry(i))
    }

    // Out of line, as it is used by all the loops over the mapping
    #[inline(never)]
    fn active_entry(&self, i: usize) -> Option<MappingEntry<'a>> {
        critical_section::with(|cs| {
            if i >= self.data.valid_maps.borrow(cs).get() as usize {
                return None;
            }
            let param = self.data.mapping_params.get(i)?;
            param.borrow(cs).get().try_get_valid_entry()
        })
    }

    /// Write the data of a received PDO to the mapped objects
    ///
    /// Returns false, and writes nothing, if there is less data than the mapped objects need: CiA
    /// 301 has such a PDO ignored as a whole. Data in excess is ignored, which includes the padding
    /// of a CAN FD frame.
    pub(crate) fn store_pdo_data(&self, data: &[u8]) -> bool {
        let mapped_len: usize = self
            .active_entries()
            .map(|entry| entry.length as usize)
            .sum();
        if data.len() < mapped_len {
            return false;
        }
        let mut rest = data;
        for entry in self.active_entries() {
            // The mapping cannot change while the node is Operational, so the length was checked
            let Some((value, next)) = rest.split_at_checked(entry.length as usize) else {
                break;
            };
            // validity of the mappings must be validated during write, so that error here is not
            // possible
            entry.object.write(entry.sub, value).ok();
            rest = next;
        }
        true
    }

    pub(crate) fn send_pdo(&self) {
        // The mapped objects are read straight into the payload buffer, which has room for one
        // full frame of the PDO's frame type
        let mut payload = F::PdoPayload::default();
        for entry in self.active_entries() {
            // The mapping is checked against the frame capacity when its count is written, and
            // cannot change while the count is not 0. This only guards against mapping state set by
            // other means.
            let Some(dest) = payload.extend_zeroed(entry.length as usize) else {
                break;
            };
            // validity of the mappings must be validated during write, so that error here is not
            // possible
            entry.object.read(entry.sub, 0, dest).ok();
        }
        // If there is an old value here which has not been sent yet, replace it with the latest
        // Data will be sent by mbox in message handling thread.
        self.data.buffered_value.store(Some(payload));
    }

    /// Return true if the first `count` mapping entries fit in one frame
    ///
    /// Unset entries count as 0 bytes.
    // A single out-of-line copy, reading every entry in one critical section, keeps this small
    #[inline(never)]
    fn mapping_fits(&self, count: usize) -> bool {
        count <= M
            && critical_section::with(|cs| {
                let mut len = 0usize;
                for param in self.data.mapping_params.iter().take(count) {
                    // At most M * 255, so this cannot wrap; wrapping_add spares an
                    // overflow check in builds with overflow-checks enabled
                    len = len.wrapping_add(param.borrow(cs).get().length as usize);
                }
                len <= F::MAX_LEN
            })
    }

    /// Lookup a PDO mapped object and create a StoredMappingEntry if it is valid
    ///
    /// The returned StoredMappingEntry can be stored in the Pdo mappings and includes
    /// a reference to the mapped object for faster access when
    /// sending/receiving PDOs.
    ///
    /// This function may fail if the mapped object doesn't exist, if it cannot be mapped to this
    /// PDO, or if the length of the mapping does not suit it.
    fn try_create_mapping_entry(
        &'a self,
        mapping: PdoMapping,
    ) -> Result<StoredMappingEntry<'a>, AbortCode> {
        let PdoMapping {
            index,
            sub,
            size: length,
        } = mapping;
        // length is in bits.
        if length == 0 || (length % 8) != 0 {
            // only support byte level access for now
            return Err(AbortCode::IncompatibleParameter);
        }
        let object = self.od.find_object(index).ok_or(AbortCode::NoSuchObject)?;
        let sub_info = object.sub_info(sub)?;
        if !self.defaults.accepts(&sub_info) {
            return Err(AbortCode::UnnallowedPdo);
        }
        let size = sub_info.size();
        let length = length / 8;
        // Only the strings can be written with less data than their size: an RPDO which maps a part
        // of another object would have its data refused each time it is received
        let whole_only = self.defaults.is_rpdo() && !sub_info.data_type.is_str();
        if size < length as usize || (whole_only && size != length as usize) {
            return Err(AbortCode::IncompatibleParameter);
        }
        Ok(StoredMappingEntry {
            object: Some(object),
            index,
            sub,
            length,
        })
    }

    /// Restore PDO defaults and clear the node ID to Unconfigured.
    pub fn init_defaults(&'a self) {
        let mut mappings = [StoredMappingEntry::empty(); M];
        let mut bytes = 0usize;
        let mut valid = self.defaults.mappings.len() <= M;
        for (slot, raw) in mappings.iter_mut().zip(self.defaults.mappings) {
            match self.try_create_mapping_entry(PdoMapping::from_object_value(*raw)) {
                Ok(entry) => {
                    bytes += entry.length as usize;
                    *slot = entry;
                }
                Err(_) => valid = false,
            }
        }
        valid &= bytes <= F::MAX_LEN;
        // Publish the complete configuration together; never retain mappings or
        // buffered data from the preceding configuration. Borrowing each cell
        // under this token avoids entering another critical section per field.
        critical_section::with(|cs| {
            self.data.valid.borrow(cs).set(false);
            self.data.cob_id.borrow(cs).set(None);
            self.data
                .rtr_disabled
                .borrow(cs)
                .set(self.defaults.rtr_disabled() || !F::SUPPORTS_RTR);
            self.data
                .transmission_type
                .borrow(cs)
                .set(self.defaults.transmission_type);
            self.data.sync_counter.borrow(cs).set(0);
            self.data.buffered_value.borrow(cs).set(None);
            // Iterating over `mappings` by value would hold a second copy of it on the stack
            for (cell, entry) in self.data.mapping_params.iter().zip(&mappings) {
                cell.borrow(cs).set(if valid {
                    *entry
                } else {
                    StoredMappingEntry::empty()
                });
            }
            self.data.valid_maps.borrow(cs).set(if valid {
                self.defaults.mappings.len() as u8
            } else {
                0
            });
            self.data
                .valid
                .borrow(cs)
                .set(valid && self.defaults.valid());
        });
    }
}

struct PdoCobSubObject<'a, F: NodeFrame, const M: usize> {
    pdo: &'a Pdo<'a, F, M>,
}

impl<'a, F: NodeFrame, const M: usize> PdoCobSubObject<'a, F, M> {
    pub const fn new(pdo: &'a Pdo<'a, F, M>) -> Self {
        Self { pdo }
    }

    /// Should the COB sub object be persisted
    ///
    /// The object is only persisted when a non-default COB ID has been assigned.
    pub fn should_persist(&self) -> bool {
        self.pdo.data.cob_id.load().is_some()
    }
}

impl<F: NodeFrame, const M: usize> SubObjectAccess for PdoCobSubObject<'_, F, M> {
    fn read(&self, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        let value = critical_section::with(|cs| {
            let cob_id = self.pdo.cob_id_in(cs);
            let mut value = cob_id.raw();
            if cob_id.is_extended() {
                value |= 1 << 29;
            }
            if self.pdo.data.rtr_disabled.borrow(cs).get() {
                value |= 1 << 30;
            }
            if !self.pdo.data.valid.borrow(cs).get() {
                value |= 1 << 31;
            }
            value
        });

        let bytes = value.to_le_bytes();
        if offset < bytes.len() {
            let read_len = buf.len().min(bytes.len() - offset);
            buf[0..read_len].copy_from_slice(&bytes[offset..offset + read_len]);
            Ok(read_len)
        } else {
            Ok(0)
        }
    }

    fn read_size(&self) -> usize {
        4
    }

    fn write(&self, data: &[u8]) -> Result<(), AbortCode> {
        // Changing PDO config is only allowed during PreOperational state, or Bootup when the
        // defaults are loaded (Bootup is a always a short-lived state).
        let nmt_state = self.pdo.nmt_state();
        if nmt_state != NmtState::PreOperational && nmt_state != NmtState::Bootup {
            return Err(AbortCode::GeneralError);
        }
        if data.len() < 4 {
            Err(AbortCode::DataTypeMismatchLengthLow)
        } else if data.len() > 4 {
            Err(AbortCode::DataTypeMismatchLengthHigh)
        } else {
            let value = u32::from_le_bytes(data.try_into().unwrap());
            let not_valid = (value & (1 << 31)) != 0;
            // CAN FD has no remote frames, so RTR stays disabled whatever is written
            let no_rtr = (value & (1 << 30)) != 0 || !F::SUPPORTS_RTR;
            let extended_id = (value & (1 << 29)) != 0;

            let can_id = if extended_id {
                CanId::Extended(value & 0x1FFFFFFF)
            } else {
                CanId::Std((value & 0x7FF) as u16)
            };
            critical_section::with(|cs| {
                self.pdo.data.cob_id.borrow(cs).set(Some(can_id));
                self.pdo.data.rtr_disabled.borrow(cs).set(no_rtr);
                self.pdo.data.valid.borrow(cs).set(!not_valid);
            });
            Ok(())
        }
    }
}

struct PdoTransmissionTypeSubObject<'a, F: NodeFrame, const M: usize> {
    pdo: &'a Pdo<'a, F, M>,
}

impl<'a, F: NodeFrame, const M: usize> PdoTransmissionTypeSubObject<'a, F, M> {
    pub const fn new(pdo: &'a Pdo<'a, F, M>) -> Self {
        Self { pdo }
    }
}

impl<F: NodeFrame, const M: usize> SubObjectAccess for PdoTransmissionTypeSubObject<'_, F, M> {
    fn read(&self, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        if offset > 1 {
            return Ok(0);
        }
        buf[0] = self.pdo.transmission_type();
        Ok(1)
    }

    fn read_size(&self) -> usize {
        1
    }

    fn write(&self, data: &[u8]) -> Result<(), AbortCode> {
        // Changing PDO config is only allowed during PreOperational state, or Bootup when the
        // defaults are loaded (Bootup is a always a short-lived state).
        let nmt_state = self.pdo.nmt_state();
        if nmt_state != NmtState::PreOperational && nmt_state != NmtState::Bootup {
            return Err(AbortCode::GeneralError);
        }
        if data.is_empty() {
            Err(AbortCode::DataTypeMismatchLengthLow)
        } else {
            self.pdo.set_transmission_type(data[0]);
            Ok(())
        }
    }
}

/// Implements a PDO communications config object for both RPDOs and TPDOs
///
/// `F` and `M` are the frame type and the number of mapping entries of the [`Pdo`] it configures.
#[allow(missing_debug_implementations)]
pub struct PdoCommObject<'a, F: NodeFrame = CanMessage, const M: usize = N_MAPPING_PARAMS> {
    cob: PdoCobSubObject<'a, F, M>,
    transmission_type: PdoTransmissionTypeSubObject<'a, F, M>,
}

impl<'a, F: NodeFrame, const M: usize> PdoCommObject<'a, F, M> {
    /// Create a new PdoCommObject
    pub const fn new(pdo: &'a Pdo<'a, F, M>) -> Self {
        let cob = PdoCobSubObject::new(pdo);
        let transmission_type = PdoTransmissionTypeSubObject::new(pdo);
        Self {
            cob,
            transmission_type,
        }
    }
}

impl<F: NodeFrame, const M: usize> ProvidesSubObjects for PdoCommObject<'_, F, M> {
    fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
        match sub {
            0 => Some((
                SubInfo::MAX_SUB_NUMBER,
                const { &ConstField::new(2u8.to_le_bytes()) },
            )),
            1 => Some((
                SubInfo::new_u32()
                    .rw_access()
                    .persist(self.cob.should_persist()),
                &self.cob,
            )),
            2 => Some((
                SubInfo::new_u8().rw_access().persist(true),
                &self.transmission_type,
            )),
            _ => None,
        }
    }

    fn object_code(&self) -> ObjectCode {
        ObjectCode::Record
    }
}

/// Implements a PDO mapping config object for both TPDOs and RPDOs
///
/// `F` and `M` are the frame type and the number of mapping entries of the [`Pdo`] it configures.
/// The object has sub 0, the number of active entries, and subs 1 to `M`, the entries. Writing a
/// count above `M`, or one whose entries do not fit in one frame, is refused with
/// [`AbortCode::PdoTooLong`].
#[allow(missing_debug_implementations)]
pub struct PdoMappingObject<'a, F: NodeFrame = CanMessage, const M: usize = N_MAPPING_PARAMS> {
    pdo: &'a Pdo<'a, F, M>,
}

impl<'a, F: NodeFrame, const M: usize> PdoMappingObject<'a, F, M> {
    /// Create a new PdoMappingObject
    pub const fn new(pdo: &'a Pdo<'a, F, M>) -> Self {
        Self { pdo }
    }
}

impl<F: NodeFrame, const M: usize> ObjectAccess for PdoMappingObject<'_, F, M> {
    fn read(&self, sub: u8, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        if sub == 0 {
            if offset < 1 && !buf.is_empty() {
                buf[0] = self.pdo.data.valid_maps.load();
                Ok(1)
            } else {
                Ok(0)
            }
        } else if sub <= self.pdo.data.mapping_params.len() as u8 {
            let value = if let Some(param) = self.pdo.data.mapping_params[(sub - 1) as usize]
                .load()
                .try_get_valid_entry()
            {
                ((param.index as u32) << 16) + ((param.sub as u32) << 8) + param.length as u32 * 8
            } else {
                0u32
            };
            let bytes = value.to_le_bytes();
            // An offset past the value reads nothing
            let bytes = bytes.get(offset..).unwrap_or(&[]);
            let read_len = buf.len().min(bytes.len());
            buf[..read_len].copy_from_slice(&bytes[..read_len]);
            Ok(read_len)
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    fn read_size(&self, sub: u8) -> Result<usize, AbortCode> {
        if sub == 0 {
            Ok(1)
        } else if sub <= M as u8 {
            Ok(4)
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    fn write(&self, sub: u8, data: &[u8]) -> Result<(), AbortCode> {
        // Changing PDO config is only allowed during PreOperational state, or Bootup when the
        // defaults are loaded (Bootup is a always a short-lived state).
        let nmt_state = self.pdo.nmt_state();
        if nmt_state != NmtState::PreOperational && nmt_state != NmtState::Bootup {
            return Err(AbortCode::GeneralError);
        }
        if sub == 0 {
            let &[count] = data else {
                return Err(if data.is_empty() {
                    AbortCode::DataTypeMismatchLengthLow
                } else {
                    AbortCode::DataTypeMismatchLengthHigh
                });
            };
            // The active entries must fit in one frame. Entries cannot change while the count is
            // not 0, so a count which was accepted stays valid.
            if !self.pdo.mapping_fits(count as usize) {
                return Err(AbortCode::PdoTooLong);
            }
            self.pdo.data.valid_maps.store(count);
            Ok(())
        } else if sub <= self.pdo.data.mapping_params.len() as u8 {
            // CiA 301 has the mapping count set to 0 before the entries are changed. Refusing the
            // write otherwise keeps the check made on the count true.
            if self.pdo.data.valid_maps.load() != 0 {
                return Err(AbortCode::UnsupportedAccess);
            }
            if data.len() != 4 {
                return Err(AbortCode::DataTypeMismatch);
            }
            let value = u32::from_le_bytes(data.try_into().unwrap());

            let mapping = PdoMapping::from_object_value(value);

            self.pdo.data.mapping_params[(sub - 1) as usize]
                .store(self.pdo.try_create_mapping_entry(mapping)?);
            Ok(())
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    fn object_code(&self) -> ObjectCode {
        ObjectCode::Record
    }

    fn sub_info(&self, sub: u8) -> Result<SubInfo, AbortCode> {
        if sub == 0 {
            Ok(SubInfo {
                data_type: DataType::UInt8,
                access_type: AccessType::Rw,
                pdo_mapping: PdoMappable::None,
                persist: true,
            })
        } else if sub <= self.pdo.data.mapping_params.len() as u8 {
            Ok(SubInfo {
                data_type: DataType::UInt32,
                access_type: AccessType::Rw,
                pdo_mapping: PdoMappable::None,
                persist: true,
            })
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_dict::{
        ByteField, CallbackSubObject, NullTermByteField, ODEntry, ScalarField, ScalarFieldBool,
        ScalarFieldF32, ScalarFieldF64, ScalarFieldI16, ScalarFieldI24, ScalarFieldI32,
        ScalarFieldI64, ScalarFieldI8, ScalarFieldU16, ScalarFieldU24, ScalarFieldU32,
        ScalarFieldU64, ScalarFieldU8,
    };
    use zencan_common::{
        can::{CanFdMessage, CanFrame},
        object_model::{TimeDifference, TimeOfDay},
    };

    #[derive(Default)]
    struct TestObject {
        value: ScalarFieldU32,
    }

    struct TestOd<'a> {
        object1000: &'a TestObject,
    }

    impl<'a> ObjectLookup<'a> for TestOd<'a> {
        fn find_object(&self, index: u16) -> Option<&'a dyn ObjectAccess> {
            match index {
                0x1000 => Some(self.object1000),
                _ => None,
            }
        }
    }

    impl ProvidesSubObjects for TestObject {
        fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
            match sub {
                0 => Some((SubInfo::new_u32(), &self.value)),
                _ => None,
            }
        }

        fn object_code(&self) -> ObjectCode {
            ObjectCode::Var
        }
    }

    #[test]
    /// Assert that attempts to update PDO comms or mapping parameters fail when in operational mode
    pub fn test_changes_denied_while_operational() {
        let object1000 = TestObject::default();
        let od = TestOd {
            object1000: &object1000,
        };
        let nmt_state = AtomicCell::new(NmtState::PreOperational);
        let pdo_data = PdoData::new();
        let pdo_defaults = PdoDefaults::default();

        let pdo = Pdo::new(&od, &nmt_state, &pdo_data, &pdo_defaults);

        let comm_obj = PdoCommObject::new(&pdo);
        let mapping_obj = PdoMappingObject::new(&pdo);

        // Setup initially
        mapping_obj
            .write(1, &((0x1000 << 16) | 32 as u32).to_le_bytes())
            .unwrap();
        mapping_obj.write(0, &[1]).unwrap();
        comm_obj.write(1, &(1u32 << 31).to_le_bytes()).unwrap();

        nmt_state.store(NmtState::Operational);

        // Changing now should error
        let result = mapping_obj.write(1, &0u32.to_le_bytes());
        assert_eq!(Err(AbortCode::GeneralError), result);
        let result = comm_obj.write(1, &0u32.to_le_bytes());
        assert_eq!(Err(AbortCode::GeneralError), result);
        let result = comm_obj.write(2, &0u32.to_le_bytes());
        assert_eq!(Err(AbortCode::GeneralError), result);
    }

    /// A VAR object holding a single scalar field, mappable to both RPDOs and TPDOs
    struct VarObject<T> {
        data_type: DataType,
        value: T,
    }

    impl<T: SubObjectAccess> ProvidesSubObjects for VarObject<T> {
        fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
            let info = SubInfo {
                data_type: self.data_type,
                access_type: AccessType::Rw,
                pdo_mapping: PdoMappable::Both,
                persist: false,
            };
            match sub {
                0 => Some((info, &self.value)),
                _ => None,
            }
        }

        fn object_code(&self) -> ObjectCode {
            ObjectCode::Var
        }
    }

    /// Eight u64 objects at 0x2000..=0x2007, one u16 object at 0x2100 and one 16-byte object at
    /// 0x2200
    struct WideOd {
        u64_objects: [&'static VarObject<ScalarFieldU64>; 8],
        u16_object: &'static VarObject<ScalarFieldU16>,
        bytes_object: &'static VarObject<ByteField<16>>,
    }

    impl WideOd {
        fn new() -> &'static Self {
            Box::leak(Box::new(Self {
                u64_objects: core::array::from_fn(|i| {
                    &*Box::leak(Box::new(VarObject {
                        data_type: DataType::UInt64,
                        value: ScalarFieldU64::new(0x0101_0101_0101_0101 * (i as u64 + 1)),
                    }))
                }),
                u16_object: Box::leak(Box::new(VarObject {
                    data_type: DataType::UInt16,
                    value: ScalarFieldU16::new(0xBEEF),
                })),
                bytes_object: Box::leak(Box::new(VarObject {
                    data_type: DataType::OctetString(16),
                    value: ByteField::new([0; 16]),
                })),
            }))
        }
    }

    impl ObjectLookup<'static> for WideOd {
        fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> {
            match index {
                0x2000..=0x2007 => Some(self.u64_objects[(index - 0x2000) as usize]),
                0x2100 => Some(self.u16_object),
                0x2200 => Some(self.bytes_object),
                _ => None,
            }
        }
    }

    const TPDO_COB_ID: u32 = 0x181;

    /// Build a valid PDO for frame type `F` with the given default mappings
    fn wide_pdo<F: NodeFrame>(
        od: &'static WideOd,
        mappings: &'static [u32],
    ) -> &'static Pdo<'static, F> {
        let nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)));
        wide_pdo_in(od, mappings, nmt_state)
    }

    /// Build a valid PDO for frame type `F`, which reads its NMT state from `nmt_state`
    fn wide_pdo_in<F: NodeFrame>(
        od: &'static WideOd,
        mappings: &'static [u32],
        nmt_state: &'static AtomicCell<NmtState>,
    ) -> &'static Pdo<'static, F> {
        let data = Box::leak(Box::new(PdoData::<F>::default()));
        let defaults = Box::leak(Box::new(PdoDefaults::new(
            TPDO_COB_ID,
            false,
            false,
            true,
            false,
            254,
            mappings,
        )));
        let pdo = Box::leak(Box::new(Pdo::new(od, nmt_state, data, defaults)));
        pdo.init_defaults();
        pdo
    }

    const fn mapping(index: u16, bits: u8) -> u32 {
        ((index as u32) << 16) | bits as u32
    }

    #[test]
    fn test_fd_tpdo_carries_64_bytes() {
        const MAPPINGS: [u32; 8] = [
            mapping(0x2000, 64),
            mapping(0x2001, 64),
            mapping(0x2002, 64),
            mapping(0x2003, 64),
            mapping(0x2004, 64),
            mapping(0x2005, 64),
            mapping(0x2006, 64),
            mapping(0x2007, 64),
        ];
        let od = WideOd::new();
        let pdo = wide_pdo::<CanFdMessage>(od, &MAPPINGS);
        assert!(pdo.valid());

        pdo.send_pdo();
        let frame = pdo.take_frame().unwrap();
        assert_eq!(CanId::Std(TPDO_COB_ID as u16), frame.id());
        assert_eq!(64, frame.len());
        assert_eq!(64, frame.on_wire_len());
        let expected: Vec<u8> = (1..=8u8).flat_map(|i| [i; 8]).collect();
        assert_eq!(expected.as_slice(), frame.data());
        // The frame was consumed
        assert!(pdo.take_frame().is_none());
    }

    #[test]
    fn test_fd_tpdo_is_padded_to_legal_length() {
        const MAPPINGS: [u32; 2] = [mapping(0x2000, 64), mapping(0x2100, 16)];
        let od = WideOd::new();
        let pdo = wide_pdo::<CanFdMessage>(od, &MAPPINGS);

        pdo.send_pdo();
        let frame = pdo.take_frame().unwrap();
        assert_eq!(10, frame.len());
        assert_eq!(12, frame.on_wire_len());
        assert_eq!(
            &[1, 1, 1, 1, 1, 1, 1, 1, 0xEF, 0xBE, 0, 0],
            frame.padded_data()
        );
    }

    #[test]
    fn test_fd_rpdo_ignores_padding() {
        const MAPPINGS: [u32; 2] = [mapping(0x2000, 64), mapping(0x2100, 16)];
        let od = WideOd::new();
        let pdo = wide_pdo::<CanFdMessage>(od, &MAPPINGS);

        // 10 mapped bytes arrive padded to 12; the padding must not reach any object
        let data = [9, 9, 9, 9, 9, 9, 9, 9, 0x34, 0x12, 0xAA, 0xAA];
        let frame = CanFdMessage::new(CanId::Std(TPDO_COB_ID as u16), &data);
        assert!(pdo.receive_frame(&frame));
        let payload = pdo.data.buffered_value.take().unwrap();
        pdo.store_pdo_data(&payload);

        assert_eq!(0x0909_0909_0909_0909, od.u64_objects[0].value.load());
        assert_eq!(0x1234, od.u16_object.value.load());
        assert_eq!(0x0202_0202_0202_0202, od.u64_objects[1].value.load());
    }

    #[test]
    fn test_classic_pdo_rejects_more_than_8_bytes() {
        const MAPPINGS: [u32; 2] = [mapping(0x2000, 64), mapping(0x2100, 16)];
        let od = WideOd::new();
        let pdo = wide_pdo::<CanMessage>(od, &MAPPINGS);
        assert!(!pdo.valid());
        assert_eq!(0, pdo.data.valid_maps.load());

        // The same mappings fit a CAN FD frame
        let pdo = wide_pdo::<CanFdMessage>(od, &MAPPINGS);
        assert!(pdo.valid());
        assert_eq!(2, pdo.data.valid_maps.load());
    }

    #[test]
    fn test_classic_tpdo_unchanged() {
        const MAPPINGS: [u32; 2] = [mapping(0x2000, 32), mapping(0x2100, 16)];
        let od = WideOd::new();
        let pdo = wide_pdo::<CanMessage>(od, &MAPPINGS);

        pdo.send_pdo();
        let frame = pdo.take_frame().unwrap();
        assert_eq!(
            CanMessage::new(CanId::Std(TPDO_COB_ID as u16), &[1, 1, 1, 1, 0xEF, 0xBE]),
            frame
        );
    }

    fn read_cob_id<F: NodeFrame>(pdo: &'static Pdo<'static, F>) -> u32 {
        let comm = PdoCommObject::new(pdo);
        let mut buf = [0; 4];
        comm.read(1, 0, &mut buf).unwrap();
        u32::from_le_bytes(buf)
    }

    #[test]
    fn test_fd_pdo_has_no_rtr() {
        const MAPPINGS: [u32; 1] = [mapping(0x2000, 64)];
        let od = WideOd::new();
        const RTR_DISABLED: u32 = 1 << 30;

        // Defaults leave RTR enabled: a classic PDO keeps it, a CAN FD PDO cannot
        let classic = wide_pdo::<CanMessage>(od, &MAPPINGS);
        assert_eq!(0, read_cob_id(classic) & RTR_DISABLED);
        let fd = wide_pdo::<CanFdMessage>(od, &MAPPINGS);
        assert_eq!(RTR_DISABLED, read_cob_id(fd) & RTR_DISABLED);

        // Writing a COB-ID with RTR enabled does not enable it on CAN FD
        let comm = PdoCommObject::new(fd);
        comm.write(1, &0x281u32.to_le_bytes()).unwrap();
        assert_eq!(RTR_DISABLED | 0x281, read_cob_id(fd));
    }

    /// Write mapping entry `sub` of `obj`
    fn write_entry<F: NodeFrame>(
        obj: &PdoMappingObject<'_, F>,
        sub: u8,
        value: u32,
    ) -> Result<(), AbortCode> {
        obj.write(sub, &value.to_le_bytes())
    }

    /// Read mapping entry `sub` of `obj`
    fn read_entry<F: NodeFrame>(obj: &PdoMappingObject<'_, F>, sub: u8) -> u32 {
        let mut buf = [0; 4];
        obj.read(sub, 0, &mut buf).unwrap();
        u32::from_le_bytes(buf)
    }

    /// Map `F::MAX_LEN` bytes, the last entry being the 16-byte object, and return the mapping
    /// object and the number of entries
    ///
    /// Entries 1..n-1 map 8-byte objects, entry n maps 8 bytes of the 16-byte object. First the
    /// last entry maps one byte more, which the sub 0 write refuses.
    fn map_full_frame<F: NodeFrame>(
        nmt_state: &'static AtomicCell<NmtState>,
    ) -> (PdoMappingObject<'static, F>, &'static Pdo<'static, F>, u8) {
        let od = WideOd::new();
        let pdo = wide_pdo_in::<F>(od, &[], nmt_state);
        let obj = PdoMappingObject::new(pdo);
        let n = (F::MAX_LEN / 8) as u8;
        for sub in 1..n {
            write_entry(&obj, sub, mapping(0x2000 + sub as u16, 64)).unwrap();
        }
        // Entries are not checked against the frame when written
        assert_eq!(Ok(()), write_entry(&obj, n, mapping(0x2200, 72)));
        // One byte over the frame capacity
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[n]));
        assert_eq!(0, pdo.data.valid_maps.load());
        // Exactly the frame capacity
        write_entry(&obj, n, mapping(0x2200, 64)).unwrap();
        assert_eq!(Ok(()), obj.write(0, &[n]));
        assert_eq!(n, pdo.data.valid_maps.load());
        (obj, pdo, n)
    }

    fn check_mapping_count<F: NodeFrame>() {
        let nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)));
        let (obj, pdo, n) = map_full_frame::<F>(nmt_state);

        // More entries than slots; the previous, non-zero count is kept
        let too_many = N_MAPPING_PARAMS as u8 + 1;
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[too_many]));
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[u8::MAX]));
        // Bad lengths, without panicking
        assert_eq!(Err(AbortCode::DataTypeMismatchLengthLow), obj.write(0, &[]));
        assert_eq!(
            Err(AbortCode::DataTypeMismatchLengthHigh),
            obj.write(0, &[1, 0])
        );
        assert_eq!(n, pdo.data.valid_maps.load());

        // Fewer entries always fit
        assert_eq!(Ok(()), obj.write(0, &[0]));
        assert_eq!(0, pdo.data.valid_maps.load());

        // The count is checked in Bootup too
        nmt_state.store(NmtState::Bootup);
        write_entry(&obj, n, mapping(0x2200, 72)).unwrap();
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[n]));
        assert_eq!(0, pdo.data.valid_maps.load());
    }

    #[test]
    fn test_classic_mapping_count_limited_to_frame() {
        check_mapping_count::<CanMessage>();
    }

    #[test]
    fn test_fd_mapping_count_limited_to_frame() {
        check_mapping_count::<CanFdMessage>();
    }

    /// An entry cannot be written while the mapping count is not 0, so an accepted mapping cannot
    /// grow past the frame
    fn check_entry_rewrite_refused<F: NodeFrame>() {
        let nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)));
        let (obj, pdo, n) = map_full_frame::<F>(nmt_state);

        // Refused whatever the entry: longer, identical, or another one
        for (sub, bits) in [(n, 72), (n, 64), (1, 8)] {
            assert_eq!(
                Err(AbortCode::UnsupportedAccess),
                write_entry(&obj, sub, mapping(0x2200, bits))
            );
        }
        assert_eq!(mapping(0x2200, 64), read_entry(&obj, n));
        assert_eq!(n, pdo.data.valid_maps.load());

        pdo.send_pdo();
        let frame = pdo.take_frame().unwrap();
        assert_eq!(F::MAX_LEN, frame.len());

        // With the count at 0 the entry can change, and the count is checked again
        assert_eq!(Ok(()), obj.write(0, &[0]));
        assert_eq!(Ok(()), write_entry(&obj, n, mapping(0x2200, 72)));
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[n]));
        assert_eq!(0, pdo.data.valid_maps.load());
    }

    #[test]
    fn test_classic_entry_rewrite_refused() {
        check_entry_rewrite_refused::<CanMessage>();
    }

    #[test]
    fn test_fd_entry_rewrite_refused() {
        check_entry_rewrite_refused::<CanFdMessage>();
    }

    /// Reading a mapping entry from an offset past its 4 bytes gives nothing
    #[test]
    fn test_mapping_entry_read_with_offset() {
        let od = WideOd::new();
        let pdo = wide_pdo::<CanMessage>(od, &[]);
        let obj = PdoMappingObject::new(pdo);
        write_entry(&obj, 1, mapping(0x2000, 32)).unwrap();

        let value = mapping(0x2000, 32).to_le_bytes();
        let mut buf = [0; 4];
        assert_eq!(Ok(2), obj.read(1, 2, &mut buf));
        assert_eq!(value[2..], buf[..2]);
        for offset in [4, 5, usize::MAX] {
            assert_eq!(Ok(0), obj.read(1, offset, &mut buf));
        }
    }

    #[test]
    fn test_classic_mapping_count_sums_all_entries() {
        let od = WideOd::new();
        let pdo = wide_pdo::<CanMessage>(od, &[]);
        let obj = PdoMappingObject::new(pdo);

        // 4 + 2 + 2 bytes
        write_entry(&obj, 1, mapping(0x2000, 32)).unwrap();
        write_entry(&obj, 2, mapping(0x2001, 16)).unwrap();
        write_entry(&obj, 3, mapping(0x2100, 16)).unwrap();
        assert_eq!(Ok(()), obj.write(0, &[3]));

        // 4 + 4 + 1 bytes: refused
        obj.write(0, &[0]).unwrap();
        write_entry(&obj, 2, mapping(0x2001, 32)).unwrap();
        write_entry(&obj, 3, mapping(0x2100, 8)).unwrap();
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[3]));
        assert_eq!(0, pdo.data.valid_maps.load());
        // The first two still fit
        assert_eq!(Ok(()), obj.write(0, &[2]));
    }

    /// Put `obj` at 0x1A00 in an object table, as the persistence code sees it
    fn od_table<F: NodeFrame>(obj: PdoMappingObject<'static, F>) -> &'static [ODEntry<'static>] {
        Box::leak(Box::new([ODEntry {
            index: 0x1A00,
            object: Box::leak(Box::new(obj)),
        }]))
    }

    /// Serialize the persisted objects of `table`
    fn save(table: &'static [ODEntry<'static>]) -> Vec<u8> {
        let mut data = Vec::new();
        crate::persist::serialize(table, &mut |reader, size| {
            data.resize(size, 0);
            reader.read_exact(&mut data).unwrap();
        });
        data
    }

    fn check_restore_round_trip(state: NmtState) {
        let nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)));
        let od = WideOd::new();
        let pdo = wide_pdo_in::<CanMessage>(od, &[], nmt_state);
        let table = od_table(PdoMappingObject::new(pdo));
        let obj = table[0].object;

        // Save 6 + 2 bytes
        obj.write(1, &mapping(0x2000, 48).to_le_bytes()).unwrap();
        obj.write(2, &mapping(0x2100, 16).to_le_bytes()).unwrap();
        obj.write(0, &[2]).unwrap();
        let saved = save(table);

        // Change to 4 + 4 bytes, the way a client does
        obj.write(0, &[0]).unwrap();
        obj.write(1, &mapping(0x2001, 32).to_le_bytes()).unwrap();
        obj.write(2, &mapping(0x2002, 32).to_le_bytes()).unwrap();
        obj.write(0, &[2]).unwrap();

        // Restoring writes sub 0, then the entries one by one
        nmt_state.store(state);
        crate::restore_stored_objects(table, &saved);
        assert_eq!(Ok(2), obj.read_u8(0));
        assert_eq!(Ok(mapping(0x2000, 48)), obj.read_u32(1));
        assert_eq!(Ok(mapping(0x2100, 16)), obj.read_u32(2));
    }

    #[test]
    fn test_restore_round_trip_in_bootup() {
        check_restore_round_trip(NmtState::Bootup);
    }

    #[test]
    fn test_restore_round_trip_in_preoperational() {
        check_restore_round_trip(NmtState::PreOperational);
    }

    /// A stored mapping whose entries exceed the frame, such as one saved by firmware which did not
    /// check mappings, is restored with a count of 0
    ///
    /// The stored count is written after the stored entries, and refused.
    #[test]
    fn test_restore_of_oversized_mapping_is_refused() {
        // Three 4-byte entries: 12 bytes, saved from a CAN FD PDO
        let od = WideOd::new();
        let fd_pdo = wide_pdo::<CanFdMessage>(od, &[]);
        let fd_table = od_table(PdoMappingObject::new(fd_pdo));
        for sub in 1..=3 {
            fd_table[0]
                .object
                .write(sub, &mapping(0x2000 + sub as u16, 32).to_le_bytes())
                .unwrap();
        }
        fd_table[0].object.write(0, &[3]).unwrap();
        let saved = save(fd_table);

        // Restored into a classic PDO whose defaults map 4 + 4 bytes
        const DEFAULTS: [u32; 2] = [mapping(0x2004, 32), mapping(0x2005, 32)];
        let nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::Bootup)));
        let pdo = wide_pdo_in::<CanMessage>(od, &DEFAULTS, nmt_state);
        assert_eq!(2, pdo.data.valid_maps.load());
        let table = od_table(PdoMappingObject::new(pdo));
        crate::restore_stored_objects(table, &saved);

        assert_eq!(0, pdo.data.valid_maps.load());
        for sub in 1..=3 {
            assert_eq!(
                Ok(mapping(0x2000 + sub as u16, 32)),
                table[0].object.read_u32(sub)
            );
        }
    }

    /// Restoring over a different active mapping, without a reset first, gives the stored mapping
    #[test]
    fn test_restore_over_a_different_mapping() {
        let od = WideOd::new();
        let nmt_state = Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)));
        let pdo = wide_pdo_in::<CanMessage>(od, &[], nmt_state);
        let obj = PdoMappingObject::new(pdo);
        // Stored: 2 + 2 + 2 bytes
        let stored = [
            mapping(0x2001, 16),
            mapping(0x2002, 16),
            mapping(0x2003, 16),
        ];
        for (i, entry) in stored.iter().enumerate() {
            write_entry(&obj, i as u8 + 1, *entry).unwrap();
        }
        obj.write(0, &[3]).unwrap();
        let table = od_table(obj);
        let saved = save(table);

        // Now 4 + 4 bytes; entry 3 is left over, and would not fit with them
        table[0].object.write(0, &[0]).unwrap();
        for sub in 1..=2 {
            table[0]
                .object
                .write(sub, &mapping(0x2003 + sub as u16, 32).to_le_bytes())
                .unwrap();
        }
        table[0].object.write(0, &[2]).unwrap();

        crate::restore_stored_objects(table, &saved);
        assert_eq!(3, pdo.data.valid_maps.load());
        for (i, entry) in stored.iter().enumerate() {
            assert_eq!(Ok(*entry), table[0].object.read_u32(i as u8 + 1));
        }
    }

    /// 64 one-byte objects at 0x3000..=0x303F; object `i` holds `i + 1`
    struct ByteOd {
        objects: [&'static VarObject<ScalarFieldU8>; 64],
    }

    impl ByteOd {
        fn new() -> &'static Self {
            Box::leak(Box::new(Self {
                objects: core::array::from_fn(|i| {
                    &*Box::leak(Box::new(VarObject {
                        data_type: DataType::UInt8,
                        value: ScalarFieldU8::new(i as u8 + 1),
                    }))
                }),
            }))
        }
    }

    impl ObjectLookup<'static> for ByteOd {
        fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> {
            match index {
                0x3000..=0x303F => Some(self.objects[(index - 0x3000) as usize]),
                _ => None,
            }
        }
    }

    /// One-byte mappings of the first `N` objects of a [`ByteOd`]
    const fn byte_mappings<const N: usize>() -> [u32; N] {
        let mut mappings = [0; N];
        let mut i = 0;
        while i < N {
            mappings[i] = mapping(0x3000 + i as u16, 8);
            i += 1;
        }
        mappings
    }

    /// Build a valid PDO for frame type `F` holding up to `M` mappings, with the given defaults
    fn sized_pdo<F: NodeFrame, const M: usize>(
        od: &'static dyn ObjectLookup<'static>,
        mappings: &'static [u32],
        nmt_state: &'static AtomicCell<NmtState>,
    ) -> &'static Pdo<'static, F, M> {
        let data = Box::leak(Box::new(PdoData::<F, M>::default()));
        let defaults = Box::leak(Box::new(PdoDefaults::new(
            TPDO_COB_ID,
            false,
            false,
            true,
            true,
            254,
            mappings,
        )));
        let pdo = Box::leak(Box::new(Pdo::new(od, nmt_state, data, defaults)));
        pdo.init_defaults();
        pdo
    }

    /// Write mapping entry `sub` of the mapping object `obj`, whatever its number of entries
    fn write_mapping(obj: &dyn ObjectAccess, sub: u8, value: u32) -> Result<(), AbortCode> {
        obj.write(sub, &value.to_le_bytes())
    }

    /// Read mapping entry `sub` of the mapping object `obj`, whatever its number of entries
    fn read_mapping(obj: &dyn ObjectAccess, sub: u8) -> u32 {
        let mut buf = [0; 4];
        obj.read(sub, 0, &mut buf).unwrap();
        u32::from_le_bytes(buf)
    }

    /// Put `object` at 0x1A00 in an object table, as the persistence code sees it
    fn od_table_of(object: &'static dyn ObjectAccess) -> &'static [ODEntry<'static>] {
        Box::leak(Box::new([ODEntry {
            index: 0x1A00,
            object,
        }]))
    }

    fn preoperational() -> &'static AtomicCell<NmtState> {
        Box::leak(Box::new(AtomicCell::new(NmtState::PreOperational)))
    }

    #[test]
    fn test_default_mapping_count_is_the_default_parameter() {
        use core::mem::{align_of, size_of};

        assert_eq!(8, N_MAPPING_PARAMS);
        // Naming the default explicitly names the same type
        let data: PdoData<'static, CanMessage, 8> = PdoData::new();
        let _: &PdoData<'static> = &data;
        assert_eq!(
            size_of::<PdoData<CanMessage>>(),
            size_of::<PdoData<CanMessage, 8>>()
        );
        assert_eq!(
            size_of::<PdoData<CanFdMessage>>(),
            size_of::<PdoData<CanFdMessage, 8>>()
        );
        assert_eq!(
            size_of::<Pdo<CanMessage>>(),
            size_of::<Pdo<CanMessage, 64>>()
        );

        // Each mapping entry costs one cell, whatever the frame type
        let entry = size_of::<AtomicCell<StoredMappingEntry>>();
        assert_eq!(
            size_of::<PdoData<CanMessage>>() - 4 * entry,
            size_of::<PdoData<CanMessage, 4>>()
        );
        assert_eq!(
            size_of::<PdoData<CanFdMessage>>() + 56 * entry,
            size_of::<PdoData<CanFdMessage, 64>>()
        );
        assert_eq!(
            align_of::<PdoData<CanMessage>>(),
            align_of::<PdoData<CanMessage, 4>>()
        );
    }

    #[test]
    fn test_fd_pdo_with_64_mappings_fills_a_frame() {
        const MAPPINGS: [u32; 64] = byte_mappings();
        let od = ByteOd::new();
        let pdo = sized_pdo::<CanFdMessage, 64>(od, &MAPPINGS, preoperational());
        assert!(pdo.valid());
        assert_eq!(64, pdo.data.valid_maps.load());

        // Transmit: one byte per object
        pdo.send_pdo();
        let frame = pdo.take_frame().unwrap();
        assert_eq!(CanId::Std(TPDO_COB_ID as u16), frame.id());
        assert_eq!(64, frame.len());
        let expected: Vec<u8> = (1..=64).collect();
        assert_eq!(expected.as_slice(), frame.data());

        // Receive: every object gets its byte
        let data: Vec<u8> = (0..64).map(|i| 200 - i).collect();
        let frame = CanFdMessage::new(CanId::Std(TPDO_COB_ID as u16), &data);
        assert!(pdo.receive_frame(&frame));
        let payload = pdo.data.buffered_value.take().unwrap();
        pdo.store_pdo_data(&payload);
        for (i, object) in od.objects.iter().enumerate() {
            assert_eq!(200 - i as u8, object.value.load());
        }

        // The mapping object exposes all 64 entries
        let obj = PdoMappingObject::new(pdo);
        assert_eq!(Ok(64), obj.read_u8(0));
        assert_eq!(mapping(0x303F, 8), read_mapping(&obj, 64));
        assert_eq!(Ok(4), obj.read_size(64));
        assert!(obj.sub_info(64).is_ok());
        assert_eq!(Err(AbortCode::NoSuchSubIndex), obj.sub_info(65).map(|_| ()));
    }

    #[test]
    fn test_fd_mapping_of_64_entries_written_at_runtime() {
        let od = ByteOd::new();
        let pdo = sized_pdo::<CanFdMessage, 64>(od, &[], preoperational());
        let obj = PdoMappingObject::new(pdo);
        for sub in 1..=64u8 {
            write_mapping(&obj, sub, mapping(0x3000 + (64 - sub) as u16, 8)).unwrap();
        }
        assert_eq!(Ok(()), obj.write(0, &[64]));
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[65]));
        assert_eq!(
            Err(AbortCode::NoSuchSubIndex),
            write_mapping(&obj, 65, mapping(0x3000, 8))
        );
        assert_eq!(64, pdo.data.valid_maps.load());

        pdo.send_pdo();
        let frame = pdo.take_frame().unwrap();
        let expected: Vec<u8> = (1..=64).rev().collect();
        assert_eq!(expected.as_slice(), frame.data());

        // One two-byte entry among 64 exceeds the frame
        obj.write(0, &[0]).unwrap();
        let wide_od = WideOd::new();
        let wide = sized_pdo::<CanFdMessage, 64>(wide_od, &[], preoperational());
        let wide_obj = PdoMappingObject::new(wide);
        for sub in 1..=64u8 {
            write_mapping(&wide_obj, sub, mapping(0x2100, 8)).unwrap();
        }
        assert_eq!(Ok(()), wide_obj.write(0, &[64]));
        wide_obj.write(0, &[0]).unwrap();
        write_mapping(&wide_obj, 64, mapping(0x2100, 16)).unwrap();
        assert_eq!(Err(AbortCode::PdoTooLong), wide_obj.write(0, &[64]));
        assert_eq!(Ok(()), wide_obj.write(0, &[63]));
    }

    #[test]
    fn test_classic_pdo_with_4_mappings() {
        let od = ByteOd::new();
        let pdo = sized_pdo::<CanMessage, 4>(od, &[], preoperational());
        let obj = PdoMappingObject::new(pdo);

        // Subs 1 to 4 exist, sub 5 does not
        for sub in 1..=4u8 {
            assert_eq!(
                Ok(()),
                write_mapping(&obj, sub, mapping(0x3000 + sub as u16, 8))
            );
            assert_eq!(mapping(0x3000 + sub as u16, 8), read_mapping(&obj, sub));
            assert_eq!(Ok(4), obj.read_size(sub));
            assert!(obj.sub_info(sub).is_ok());
        }
        assert_eq!(
            Err(AbortCode::NoSuchSubIndex),
            write_mapping(&obj, 5, mapping(0x3005, 8))
        );
        let mut buf = [0; 4];
        assert_eq!(Err(AbortCode::NoSuchSubIndex), obj.read(5, 0, &mut buf));
        assert_eq!(Err(AbortCode::NoSuchSubIndex), obj.read_size(5));
        assert_eq!(Err(AbortCode::NoSuchSubIndex), obj.sub_info(5).map(|_| ()));

        // The count is limited to the 4 entries
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[5]));
        assert_eq!(0, pdo.data.valid_maps.load());
        assert_eq!(Ok(()), obj.write(0, &[4]));

        pdo.send_pdo();
        assert_eq!(&[2, 3, 4, 5], pdo.take_frame().unwrap().data());
    }

    #[test]
    fn test_defaults_with_more_mappings_than_entries_are_rejected() {
        const FOUR: [u32; 4] = byte_mappings();
        const FIVE: [u32; 5] = byte_mappings();
        let od = ByteOd::new();

        let pdo = sized_pdo::<CanMessage, 4>(od, &FOUR, preoperational());
        assert!(pdo.valid());
        assert_eq!(4, pdo.data.valid_maps.load());

        // Five bytes fit the frame, but not the 4 entries
        let pdo = sized_pdo::<CanMessage, 4>(od, &FIVE, preoperational());
        assert!(!pdo.valid());
        assert_eq!(0, pdo.data.valid_maps.load());
        let obj = PdoMappingObject::new(pdo);
        for sub in 1..=4 {
            assert_eq!(0, read_mapping(&obj, sub));
        }
    }

    #[test]
    fn test_classic_pdo_with_16_mappings_is_limited_to_8_bytes() {
        const EIGHT: [u32; 8] = byte_mappings();
        const NINE: [u32; 9] = byte_mappings();
        let od = ByteOd::new();

        // Defaults: 8 one-byte entries fill the frame, 9 exceed it
        let pdo = sized_pdo::<CanMessage, 16>(od, &EIGHT, preoperational());
        assert!(pdo.valid());
        pdo.send_pdo();
        assert_eq!(&[1, 2, 3, 4, 5, 6, 7, 8], pdo.take_frame().unwrap().data());
        let pdo = sized_pdo::<CanMessage, 16>(od, &NINE, preoperational());
        assert!(!pdo.valid());
        assert_eq!(0, pdo.data.valid_maps.load());

        // At runtime: all 16 entries can be written, but only 8 bytes can be active
        let pdo = sized_pdo::<CanMessage, 16>(od, &[], preoperational());
        let obj = PdoMappingObject::new(pdo);
        for sub in 1..=16u8 {
            write_mapping(&obj, sub, mapping(0x3000 + sub as u16, 8)).unwrap();
        }
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[16]));
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[9]));
        assert_eq!(Ok(()), obj.write(0, &[8]));
        assert_eq!(Err(AbortCode::PdoTooLong), obj.write(0, &[17]));
        assert_eq!(8, pdo.data.valid_maps.load());
    }

    #[test]
    fn test_restore_round_trip_of_64_mappings() {
        let nmt_state = preoperational();
        let od = ByteOd::new();
        let pdo = sized_pdo::<CanFdMessage, 64>(od, &[], nmt_state);
        let table = od_table_of(Box::leak(Box::new(PdoMappingObject::new(pdo))));
        let obj = table[0].object;

        // Save 64 one-byte entries
        for sub in 1..=64u8 {
            obj.write(sub, &mapping(0x3000 + (sub - 1) as u16, 8).to_le_bytes())
                .unwrap();
        }
        obj.write(0, &[64]).unwrap();
        let saved = save(table);
        // Sub 0, then 64 entries, each with a 6-byte header
        assert_eq!(7 + 64 * 10, saved.len());

        // Change to 12 entries in another order, the way a client does
        obj.write(0, &[0]).unwrap();
        for sub in 1..=12u8 {
            obj.write(sub, &mapping(0x3000 + (40 - sub) as u16, 8).to_le_bytes())
                .unwrap();
        }
        obj.write(0, &[12]).unwrap();
        // A mapping with more than 8 entries, but not all of them, is saved up to its count
        assert_eq!(7 + 12 * 10, save(table).len());

        nmt_state.store(NmtState::Bootup);
        crate::restore_stored_objects(table, &saved);
        assert_eq!(Ok(64), obj.read_u8(0));
        for sub in 1..=64u8 {
            assert_eq!(Ok(mapping(0x3000 + (sub - 1) as u16, 8)), obj.read_u32(sub));
        }
        nmt_state.store(NmtState::PreOperational);
        pdo.set_valid(true);
        pdo.send_pdo();
        let expected: Vec<u8> = (1..=64).collect();
        assert_eq!(expected.as_slice(), pdo.take_frame().unwrap().data());
    }

    /// An RPDO with less data than its mapping needs writes nothing, one with more data is applied
    #[test]
    fn test_short_rpdo_is_not_applied() {
        const MAPPINGS: [u32; 2] = [mapping(0x2000, 64), mapping(0x2100, 16)];
        let od = WideOd::new();
        let pdo = wide_pdo::<CanFdMessage>(od, &MAPPINGS);
        let values = || {
            (
                od.u64_objects[0].value.load(),
                od.u16_object.value.load() as u64,
            )
        };
        let before = values();

        for len in 0..10 {
            assert!(!pdo.store_pdo_data(&[7; 64][..len]), "{len} bytes");
            assert_eq!(before, values());
        }
        assert!(pdo.store_pdo_data(&[7; 10]));
        assert_eq!((0x0707_0707_0707_0707, 0x0707), values());
        assert!(pdo.store_pdo_data(&[9; 12]));
        assert_eq!((0x0909_0909_0909_0909, 0x0909), values());
    }

    /// One u8 object for each access type and PDO mapping, at 0x4000 + 16 * access + mapping
    struct AccessOd {
        objects: Vec<(u16, &'static AccessObject)>,
    }

    struct AccessObject {
        info: SubInfo,
        value: ScalarFieldU8,
    }

    impl ProvidesSubObjects for AccessObject {
        fn get_sub_object(&self, sub: u8) -> Option<(SubInfo, &dyn SubObjectAccess)> {
            (sub == 0).then_some((self.info, &self.value))
        }

        fn object_code(&self) -> ObjectCode {
            ObjectCode::Var
        }
    }

    const ACCESS_TYPES: [AccessType; 4] = [
        AccessType::Ro,
        AccessType::Wo,
        AccessType::Rw,
        AccessType::Const,
    ];
    const PDO_MAPPINGS: [PdoMappable; 4] = [
        PdoMappable::None,
        PdoMappable::Rpdo,
        PdoMappable::Tpdo,
        PdoMappable::Both,
    ];

    impl AccessOd {
        fn new() -> &'static Self {
            let mut objects = Vec::new();
            for (i, access_type) in ACCESS_TYPES.into_iter().enumerate() {
                for (j, pdo_mapping) in PDO_MAPPINGS.into_iter().enumerate() {
                    let info = SubInfo {
                        data_type: DataType::UInt8,
                        access_type,
                        pdo_mapping,
                        persist: false,
                    };
                    let value = ScalarFieldU8::new(0);
                    objects.push((
                        0x4000 + 16 * i as u16 + j as u16,
                        &*Box::leak(Box::new(AccessObject { info, value })),
                    ));
                }
            }
            Box::leak(Box::new(Self { objects }))
        }
    }

    impl ObjectLookup<'static> for AccessOd {
        fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> {
            let (_, object) = self.objects.iter().find(|(i, _)| *i == index)?;
            Some(*object)
        }
    }

    /// Check which objects of an [`AccessOd`] a PDO with the given defaults accepts
    fn check_mappable(
        defaults: PdoDefaults<'static>,
        expected: impl Fn(AccessType, PdoMappable) -> bool,
    ) {
        let od = AccessOd::new();
        let data = Box::leak(Box::new(PdoData::new()));
        let defaults = Box::leak(Box::new(defaults));
        let pdo = Box::leak(Box::new(Pdo::new(od, preoperational(), data, defaults)));
        let obj = PdoMappingObject::new(pdo);
        for (index, object) in &od.objects {
            let info = object.info;
            let result = if expected(info.access_type, info.pdo_mapping) {
                Ok(())
            } else {
                Err(AbortCode::UnnallowedPdo)
            };
            assert_eq!(result, write_entry(&obj, 1, mapping(*index, 8)), "{info:?}");
        }
    }

    /// A PDO only accepts the objects which zencan-build accepts in its default mappings
    #[test]
    fn test_runtime_mapping_checks_access_and_direction() {
        check_mappable(PdoDefaults::DEFAULT.for_rpdo(), |access, mappable| {
            matches!(access, AccessType::Wo | AccessType::Rw)
                && matches!(mappable, PdoMappable::Rpdo | PdoMappable::Both)
        });
        check_mappable(PdoDefaults::DEFAULT.for_tpdo(), |access, mappable| {
            !matches!(access, AccessType::Wo)
                && matches!(mappable, PdoMappable::Tpdo | PdoMappable::Both)
        });
        // A PDO built by hand, without a direction, accepts them all
        check_mappable(PdoDefaults::DEFAULT, |_, _| true);
    }

    /// When a stored mapping entry is refused, the PDO does not run with the default entry which is
    /// still in its place
    #[test]
    fn test_restore_with_a_refused_entry_leaves_the_mapping_inactive() {
        // Stored: 0x2000 and 0x2100
        let od = WideOd::new();
        let pdo = wide_pdo::<CanMessage>(od, &[]);
        let table = od_table(PdoMappingObject::new(pdo));
        table[0]
            .object
            .write(1, &mapping(0x2000, 8).to_le_bytes())
            .unwrap();
        table[0]
            .object
            .write(2, &mapping(0x2100, 8).to_le_bytes())
            .unwrap();
        table[0].object.write(0, &[2]).unwrap();
        let saved = save(table);

        // Restored into a device which has neither of them, and maps two others by default
        const DEFAULTS: [u32; 2] = byte_mappings();
        let pdo = sized_pdo::<CanMessage, 8>(ByteOd::new(), &DEFAULTS, preoperational());
        let table = od_table(PdoMappingObject::new(pdo));
        crate::restore_stored_objects(table, &saved);
        assert_eq!(0, pdo.data.valid_maps.load());
    }

    /// One object of each data type, at 0x5000 and up, with the storage zencan-build gives it
    struct TypedOd {
        objects: Vec<&'static dyn ObjectAccess>,
    }

    impl TypedOd {
        fn new() -> &'static Self {
            fn var<T: SubObjectAccess + 'static>(
                data_type: DataType,
                value: T,
            ) -> &'static dyn ObjectAccess {
                Box::leak(Box::new(VarObject { data_type, value }))
            }
            Box::leak(Box::new(Self {
                objects: vec![
                    var(DataType::Boolean, ScalarFieldBool::default()),
                    var(DataType::Int8, ScalarFieldI8::default()),
                    var(DataType::Int16, ScalarFieldI16::default()),
                    var(DataType::Int24, ScalarFieldI24::default()),
                    var(DataType::Int32, ScalarFieldI32::default()),
                    var(DataType::Int64, ScalarFieldI64::default()),
                    var(DataType::UInt8, ScalarFieldU8::default()),
                    var(DataType::UInt16, ScalarFieldU16::default()),
                    var(DataType::UInt24, ScalarFieldU24::default()),
                    var(DataType::UInt32, ScalarFieldU32::default()),
                    var(DataType::UInt64, ScalarFieldU64::default()),
                    var(DataType::Real32, ScalarFieldF32::default()),
                    var(DataType::Real64, ScalarFieldF64::default()),
                    var(
                        DataType::VisibleString(6),
                        NullTermByteField::<6>::default(),
                    ),
                    var(DataType::OctetString(6), ByteField::<6>::default()),
                    var(
                        DataType::UnicodeString(6),
                        NullTermByteField::<6>::default(),
                    ),
                    var(DataType::TimeOfDay, ScalarField::<TimeOfDay>::default()),
                    var(
                        DataType::TimeDifference,
                        ScalarField::<TimeDifference>::default(),
                    ),
                    var(DataType::Domain, CallbackSubObject::new()),
                ],
            }))
        }
    }

    impl ObjectLookup<'static> for TypedOd {
        fn find_object(&self, index: u16) -> Option<&'static dyn ObjectAccess> {
            let i = index.checked_sub(0x5000)?;
            self.objects.get(i as usize).copied()
        }
    }

    /// Build a PDO without default mappings, for the direction set in `defaults`
    fn pdo_with_direction(
        od: &'static dyn ObjectLookup<'static>,
        defaults: PdoDefaults<'static>,
    ) -> &'static Pdo<'static> {
        let data = Box::leak(Box::new(PdoData::new()));
        let defaults = Box::leak(Box::new(defaults));
        Box::leak(Box::new(Pdo::new(od, preoperational(), data, defaults)))
    }

    /// An RPDO accepts an entry shorter than its object only if the object can be written with it,
    /// so that the data received for an accepted entry always reaches the object
    #[test]
    fn test_rpdo_entry_accepted_only_if_its_data_can_be_written() {
        let od = TypedOd::new();
        let pdo = pdo_with_direction(od, PdoDefaults::DEFAULT.for_rpdo());
        let obj = PdoMappingObject::new(pdo);
        for (i, object) in od.objects.iter().enumerate() {
            let info = object.sub_info(0).unwrap();
            for len in 1..=8 {
                let context = format!("{len} bytes of {:?}", info.data_type);
                obj.write(0, &[0]).unwrap();
                let result = write_entry(&obj, 1, mapping(0x5000 + i as u16, len as u8 * 8));
                if result.is_ok() {
                    obj.write(0, &[1]).unwrap();
                    assert!(pdo.store_pdo_data(&[1; 8][..len]));
                    let mut value = [0; 8];
                    object.read(0, 0, &mut value[..len]).unwrap();
                    assert_eq!([1; 8][..len], value[..len], "{context} not written");
                }
                let writable = len == info.size() || (len < info.size() && info.data_type.is_str());
                let expected = if writable {
                    Ok(())
                } else {
                    Err(AbortCode::IncompatibleParameter)
                };
                assert_eq!(expected, result, "{context}");
            }
        }
    }

    /// A TPDO may send the first bytes of any object, and so may a PDO without a direction
    #[test]
    fn test_tpdo_entry_may_be_shorter_than_its_object() {
        let od = TypedOd::new();
        for defaults in [PdoDefaults::DEFAULT.for_tpdo(), PdoDefaults::DEFAULT] {
            let obj = PdoMappingObject::new(pdo_with_direction(od, defaults));
            for (i, object) in od.objects.iter().enumerate() {
                let info = object.sub_info(0).unwrap();
                for len in 1..=8 {
                    let expected = if len <= info.size() {
                        Ok(())
                    } else {
                        Err(AbortCode::IncompatibleParameter)
                    };
                    assert_eq!(
                        expected,
                        write_entry(&obj, 1, mapping(0x5000 + i as u16, len as u8 * 8)),
                        "{len} bytes of {:?}",
                        info.data_type
                    );
                }
            }
        }
    }

    /// A stored RPDO mapping with an entry shorter than its number, as accepted by earlier
    /// firmware, is restored with a count of 0
    #[test]
    fn test_restore_of_rpdo_entry_shorter_than_its_object_is_refused() {
        let table_of = |pdo| -> &'static [ODEntry<'static>] {
            let object = Box::leak(Box::new(PdoMappingObject::new(pdo)));
            Box::leak(Box::new([ODEntry {
                index: 0x1600,
                object,
            }]))
        };
        let od = WideOd::new();
        // 8 of the 16 bytes at 0x2200 can be written, 1 of the 2 bytes at 0x2100 cannot
        for (short_entry, count) in [(mapping(0x2200, 64), 1), (mapping(0x2100, 8), 0)] {
            // A PDO without a direction accepts both entries, as the earlier firmware did
            let table = table_of(pdo_with_direction(od, PdoDefaults::DEFAULT));
            write_mapping(table[0].object, 1, short_entry).unwrap();
            table[0].object.write(0, &[1]).unwrap();
            let saved = save(table);

            let table = table_of(pdo_with_direction(od, PdoDefaults::DEFAULT.for_rpdo()));
            crate::restore_stored_objects(table, &saved);
            assert_eq!(Ok(count), table[0].object.read_u8(0), "{short_entry:x}");
        }
    }
}
