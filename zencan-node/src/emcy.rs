//! Emergency (EMCY) producer
//!
//! A node which has an `[emcy]` section in its device config reports internal errors with EMCY
//! messages, in the format defined by CiA 301 (see [`EmcyMessage`]). A node without it uses
//! [`NoEmcy`], which costs nothing.
//!
//! ## Model
//!
//! An *error* is identified by its 16-bit emergency error code, whose class (the high byte) must
//! not be `0x00`. The application raises an error once, with [`Emcy::raise`], and clears it once,
//! with [`Emcy::clear`]; in between the error is *active*.
//!
//! - Raising an error which is not active yet adds it to the table of active errors and queues one
//!   EMCY message carrying its code, the error register and five bytes of manufacturer-specific
//!   information. Raising an error which is already active does nothing.
//! - Clearing an active error removes it from the table and queues one EMCY message with the error
//!   code `0x0000` and the new value of the error register, which tells the consumer what is still
//!   active: it is 0 once the last error is gone. Clearing an error which is not active does
//!   nothing.
//! - The error register (object 0x1001) is the OR of the register bits of all the active errors,
//!   plus the generic error bit whenever at least one error is active.
//!
//! The queued records are kept in one ring buffer, which is both the transmit queue and the error
//! history (object 0x1003). When the ring is full of records which have not been sent yet, the
//! oldest of them is overwritten and its message is never sent.
//!
//! [`Emcy::raise`], [`Emcy::clear`] and [`Emcy::clear_all`] may be called from any context,
//! including interrupts. They never transmit anything themselves: the messages are sent by
//! [`Node::process`](crate::Node::process),
//!
//! - only while the node has a node ID and is in the PreOperational or Operational NMT state;
//!   until then the records stay queued;
//! - only while the EMCY COB-ID (object 0x1014) is valid. While it is not, no message is queued
//!   for transmission (the records still enter the history), and disabling it drops the messages
//!   which were waiting;
//! - no closer to each other than the inhibit time (object 0x1015, in multiples of 100 µs).
//!
//! ## Errors raised by the node
//!
//! The node raises one error itself: [`emcy_code::PDO_LENGTH`] (0x8210), with the communication bit
//! of the error register, when it ignores an RPDO which has less data than its mapping needs. The
//! first two bytes of information are the number of the RPDO, from 0, and the length received. The
//! node clears the error when the RPDO which failed last is received with enough data. It takes one
//! entry of the table of active errors while it is active.
//!
//! ## Usage
//!
//! The generated object dictionary gives access to the node's [`Emcy`] through its
//! [`NodeState`](crate::NodeState):
//!
//! ```ignore
//! use zencan_node::common::protocol::{emcy_code, error_register};
//!
//! let emcy = zencan::get_od().node_state().emcy();
//!
//! // Over-temperature detected: report it once
//! emcy.raise(emcy_code::TEMPERATURE | 0x01, error_register::TEMPERATURE, [0; 5]).ok();
//!
//! // Later, when the temperature is back in range
//! emcy.clear(emcy_code::TEMPERATURE | 0x01);
//! ```

use zencan_common::{
    can::{CanId, CanMessage},
    object_model::ObjectCode,
    protocol::{emcy_code, error_register, AbortCode, EmcyMessage, NmtState, EMCY_BASE},
    AtomicCell, NodeId,
};

use crate::object_dict::{ObjectAccess, SubInfo};

mod sealed {
    pub trait Sealed {}
}

/// What a node does about EMCY: nothing ([`NoEmcy`]) or produce EMCY messages ([`Emcy`])
///
/// This trait is sealed.
pub trait EmcySupport: sealed::Sealed + Send + Sync + 'static {
    /// Whether [`process`](Self::process) can do anything
    ///
    /// The node skips the call, and the evaluation of its arguments, when it is false.
    #[doc(hidden)]
    const ENABLED: bool;

    /// Emit pending EMCY frames through `send`, which returns false if the frame could not be
    /// queued. Returns true if at least one frame was queued.
    #[doc(hidden)]
    fn process(
        &self,
        node_id: NodeId,
        nmt_state: NmtState,
        now_us: u64,
        send: &mut dyn FnMut(CanMessage) -> bool,
    ) -> bool;

    /// Note that RPDO number `rpdo` was received with `len` bytes, and whether that was enough data
    /// for its mapping
    #[doc(hidden)]
    fn rpdo_received(&self, rpdo: u8, len: u8, accepted: bool);
}

/// The EMCY support of a node which does not produce EMCY messages
///
/// This is the default. It holds no data and does nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoEmcy;

impl sealed::Sealed for NoEmcy {}

impl EmcySupport for NoEmcy {
    const ENABLED: bool = false;

    #[inline(always)]
    fn process(
        &self,
        _node_id: NodeId,
        _nmt_state: NmtState,
        _now_us: u64,
        _send: &mut dyn FnMut(CanMessage) -> bool,
    ) -> bool {
        false
    }

    #[inline(always)]
    fn rpdo_received(&self, _rpdo: u8, _len: u8, _accepted: bool) {}
}

/// The reasons why [`Emcy::raise`] can fail
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum EmcyError {
    /// The error code has the class `0x00`, which is reserved for "error reset or no error"
    InvalidCode,
    /// The table of active errors is full, so the error could not be recorded
    ///
    /// This is also returned when the [`EmcyStorage`] has no room at all, i.e. it was created with
    /// zero active errors or zero records.
    TooManyActiveErrors,
}

/// An entry of the table of active errors
#[derive(Clone, Copy)]
struct ActiveError {
    /// The error code. Its class is never 0x00 for an active error: 0 marks a free slot.
    code: u16,
    /// The bits this error sets in the error register, including the generic error bit
    register: u8,
}

impl ActiveError {
    const FREE: Self = Self {
        code: 0,
        register: 0,
    };
}

/// One EMCY message of the ring: a raised error, or an error reset (code 0)
#[derive(Clone, Copy)]
struct Record {
    code: u16,
    /// The error register right after the event which created the record
    register: u8,
    info: [u8; 5],
}

impl Record {
    const EMPTY: Self = Self {
        code: 0,
        register: 0,
        info: [0; 5],
    };

    fn message(&self, node: u8) -> EmcyMessage {
        EmcyMessage {
            node,
            error_code: self.code,
            error_register: self.register,
            data: self.info,
        }
    }
}

/// The highest number of records an [`EmcyStorage`] may have
///
/// Object 0x1003 has one sub object per record, and sub index 255 is reserved.
const MAX_RECORDS: usize = 254;

/// Storage for an [`Emcy`]: a table of `A` active errors and a ring of `H` EMCY records
///
/// It is meant to be placed in a `static`. `A` is the highest number of errors which can be active
/// at the same time. `H` (at most 254) is both the depth of the error history (object 0x1003) and
/// the highest number of EMCY messages which can wait for transmission.
#[allow(missing_debug_implementations)]
pub struct EmcyStorage<const A: usize, const H: usize> {
    active: [AtomicCell<ActiveError>; A],
    records: [AtomicCell<Record>; H],
}

impl<const A: usize, const H: usize> EmcyStorage<A, H> {
    /// Create an empty storage
    pub const fn new() -> Self {
        Self {
            active: [const { AtomicCell::new(ActiveError::FREE) }; A],
            records: [const { AtomicCell::new(Record::EMPTY) }; H],
        }
    }
}

impl<const A: usize, const H: usize> Default for EmcyStorage<A, H> {
    fn default() -> Self {
        Self::new()
    }
}

/// The mutable state of an [`Emcy`], only read and written inside a critical section
///
/// Ring invariants, with `H` the number of slots of the ring (`head`, `count` and `pending` are all
/// 0 when `H` is 0):
///
/// - `head < H` is the slot the next record is written to, so the n-th most recent record
///   (n >= 1) is in slot `(head - n) mod H`;
/// - `count <= H`: the history (object 0x1003) is the `count` most recent records;
/// - `pending <= H`: the records waiting for transmission are the `pending` most recent records,
///   sent oldest first. `pending` is 0 whenever `cob_valid` is false.
///
/// `count` and `pending` are independent: clearing the history does not touch `pending`, and
/// sending a record does not touch `count`.
#[derive(Clone, Copy)]
struct State {
    /// The error register: OR of the register bits of all the active errors
    register: u8,
    head: u8,
    count: u8,
    pending: u8,
    /// True while a call to `process` is between its first and its last critical section. A second
    /// call arriving in between (which the API does not prevent) does nothing, so there is always
    /// at most one frame in flight.
    busy: bool,
    /// True while the oldest pending record is being handed to `send`, outside of any critical
    /// section, and still is the oldest pending record. Whatever removes that record from the
    /// pending ones in the meantime (overwriting it in a full ring, disabling the COB-ID) clears
    /// this, so that the result of `send` is not applied to another record.
    in_flight: bool,
    /// The node ID given to the last call of `process`, or 0 when it had none or before the first
    /// call
    node_id: u8,
    /// The CAN-ID written to object 0x1014, or `None` to use the default `EMCY_BASE + node_id`
    cob_id: Option<u16>,
    /// Bit 31 of object 0x1014, inverted
    cob_valid: bool,
    /// True from a reset of object 0x1014 to its default until the next call of `process`. This is
    /// when stored object values are restored, and a restored value must be accepted even though
    /// it changes the CAN-ID while the EMCY is valid.
    cob_id_unlocked: bool,
    /// The value of object 0x1015
    inhibit_time: u16,
    /// The time at which the last EMCY frame was queued
    last_tx_us: Option<u64>,
    /// The RPDO which was last ignored because it was too short, until it is received with enough
    /// data
    short_rpdo: Option<u8>,
}

impl State {
    fn can_id(&self) -> u16 {
        self.cob_id.unwrap_or(EMCY_BASE + self.node_id as u16)
    }

    fn default_cob_id_value(&self) -> u32 {
        (EMCY_BASE + self.node_id as u16) as u32
    }

    fn cob_id_value(&self) -> u32 {
        let mut value = self.can_id() as u32;
        if !self.cob_valid {
            value |= COB_ID_NOT_VALID;
        }
        value
    }
}

/// Bit 31 of object 0x1014: the EMCY does not exist
const COB_ID_NOT_VALID: u32 = 1 << 31;
/// Bits 0..=10 of object 0x1014: the CAN-ID
const COB_ID_CAN_ID_MASK: u32 = 0x7FF;

/// Returns true for the CAN-IDs which CiA 301 reserves for other services (NMT, the default SDO
/// channels, heartbeat, LSS, ...), and which a configurable COB-ID must not use
fn is_restricted_can_id(can_id: u16) -> bool {
    matches!(
        can_id,
        0..=0x7F | 0x101..=0x180 | 0x581..=0x5FF | 0x601..=0x67F | 0x6E0..=0x6FF | 0x701..=0x7FF
    )
}
/// The bits a caller of `raise` may set in the error register. Bit 6 is reserved.
const REGISTER_MASK: u8 = 0xBF;

/// The EMCY producer of a node
///
/// It is created by the code zencan-build generates, and reached by the application through
/// [`NodeState::emcy`](crate::NodeState::emcy). See the [module documentation](self) for the
/// model.
///
/// All methods may be called from any context, including an interrupt handler preempting
/// [`Node::process`](crate::Node::process). They run short critical sections, whose length is
/// bounded by the size of the table of active errors.
#[allow(missing_debug_implementations)]
pub struct Emcy<'a> {
    active: &'a [AtomicCell<ActiveError>],
    records: &'a [AtomicCell<Record>],
    state: AtomicCell<State>,
    default_inhibit_time: u16,
}

impl<'a> Emcy<'a> {
    /// Create an EMCY producer
    ///
    /// # Arguments
    ///
    /// - `storage`: The table of active errors and the ring of records
    /// - `inhibit_time`: The default value of the inhibit time (object 0x1015), in multiples of
    ///   100 µs
    ///
    /// # Panics
    ///
    /// Panics if `H` is greater than 254. This is a compile time error when the `Emcy` is created
    /// in a `static`.
    pub const fn new<const A: usize, const H: usize>(
        storage: &'a EmcyStorage<A, H>,
        inhibit_time: u16,
    ) -> Self {
        assert!(H <= MAX_RECORDS, "EmcyStorage: at most 254 records");
        Self {
            active: &storage.active,
            records: &storage.records,
            state: AtomicCell::new(State {
                register: 0,
                head: 0,
                count: 0,
                pending: 0,
                busy: false,
                in_flight: false,
                node_id: 0,
                cob_id: None,
                cob_valid: true,
                cob_id_unlocked: true,
                inhibit_time,
                last_tx_us: None,
                short_rpdo: None,
            }),
            default_inhibit_time: inhibit_time,
        }
    }

    /// Run `f` on the state, in a critical section
    ///
    /// Calls must not be nested: the state is written back when `f` returns.
    fn lock<R>(&self, f: impl FnOnce(critical_section::CriticalSection<'_>, &mut State) -> R) -> R {
        critical_section::with(|cs| {
            let cell = self.state.borrow(cs);
            let mut state = cell.get();
            let result = f(cs, &mut state);
            cell.set(state);
            result
        })
    }

    /// Add a record to the ring
    fn push(&self, cs: critical_section::CriticalSection<'_>, state: &mut State, record: Record) {
        let size = self.records.len();
        let Some(slot) = self.records.get(state.head as usize) else {
            // Only when the ring has no slot at all
            return;
        };
        slot.borrow(cs).set(record);
        // `size <= MAX_RECORDS`, so none of these overflows a u8
        state.head = ((state.head as usize + 1) % size) as u8;
        if (state.count as usize) < size {
            state.count += 1;
        }
        if state.cob_valid {
            if (state.pending as usize) < size {
                state.pending += 1;
            } else {
                // The ring was full of pending records: the slot just written held the oldest of
                // them, which is lost. If it was being sent, the result of that `send` must not be
                // applied to the record which is the oldest pending one now.
                state.in_flight = false;
            }
        }
    }

    /// Get the n-th most recent record, n >= 1. The caller checks that it exists.
    fn record(
        &self,
        cs: critical_section::CriticalSection<'_>,
        state: &State,
        n: usize,
    ) -> Option<Record> {
        let size = self.records.len();
        if n == 0 || n > size {
            return None;
        }
        let index = (state.head as usize + size - n) % size;
        Some(self.records.get(index)?.borrow(cs).get())
    }

    /// Compute the error register from the table of active errors
    fn compute_register(&self, cs: critical_section::CriticalSection<'_>) -> u8 {
        self.active.iter().fold(0, |register, slot| {
            register | slot.borrow(cs).get().register
        })
    }

    /// Raise an error
    ///
    /// If the error is not active yet, it becomes active and one EMCY message is queued. If it is
    /// already active, nothing happens: an error is reported once.
    ///
    /// # Arguments
    ///
    /// - `code`: The emergency error code, which identifies the error. Its class (high byte) must
    ///   not be `0x00`. See [`emcy_code`].
    /// - `register`: The bits the error sets in the error register (object 0x1001) while it is
    ///   active; see [`error_register`]. The generic error bit is always added, and the reserved
    ///   bit 6 is ignored.
    /// - `info`: The manufacturer-specific error field of the EMCY message
    ///
    /// # Returns
    ///
    /// `Ok(true)` if the error was raised by this call, `Ok(false)` if it was already active.
    pub fn raise(&self, code: u16, register: u8, info: [u8; 5]) -> Result<bool, EmcyError> {
        if code & 0xFF00 == 0 {
            return Err(EmcyError::InvalidCode);
        }
        let bits = (register & REGISTER_MASK) | error_register::GENERIC;
        self.lock(|cs, state| {
            let mut free = None;
            for slot in self.active {
                let slot = slot.borrow(cs);
                let active = slot.get().code;
                if active == code {
                    return Ok(false);
                }
                if active == 0 && free.is_none() {
                    free = Some(slot);
                }
            }
            let Some(free) = free else {
                return Err(EmcyError::TooManyActiveErrors);
            };
            if self.records.is_empty() {
                // The error could never be reported
                return Err(EmcyError::TooManyActiveErrors);
            }
            free.set(ActiveError {
                code,
                register: bits,
            });
            state.register |= bits;
            let record = Record {
                code,
                register: state.register,
                info,
            };
            self.push(cs, state, record);
            Ok(true)
        })
    }

    /// Clear an error
    ///
    /// If the error is active, it is removed and one EMCY message is queued, with the error code
    /// `0x0000` and the error register left by the errors which are still active. If it is not
    /// active, nothing happens.
    ///
    /// Returns true if the error was active.
    pub fn clear(&self, code: u16) -> bool {
        if code & 0xFF00 == 0 {
            // Never active, and 0 marks the free slots
            return false;
        }
        self.lock(|cs, state| {
            let Some(slot) = self
                .active
                .iter()
                .map(|slot| slot.borrow(cs))
                .find(|slot| slot.get().code == code)
            else {
                return false;
            };
            slot.set(ActiveError::FREE);
            state.register = self.compute_register(cs);
            let record = Record {
                register: state.register,
                ..Record::EMPTY
            };
            self.push(cs, state, record);
            true
        })
    }

    /// Clear all the active errors
    ///
    /// If at least one error was active, a single EMCY message is queued, with the error code
    /// `0x0000` and an error register of 0.
    pub fn clear_all(&self) {
        self.lock(|cs, state| {
            let mut any = false;
            for slot in self.active {
                let slot = slot.borrow(cs);
                if slot.get().code != 0 {
                    slot.set(ActiveError::FREE);
                    any = true;
                }
            }
            if any {
                state.register = 0;
                self.push(cs, state, Record::EMPTY);
            }
        })
    }

    /// Returns true if the error with this code is active
    pub fn is_active(&self, code: u16) -> bool {
        if code & 0xFF00 == 0 {
            return false;
        }
        critical_section::with(|cs| {
            self.active
                .iter()
                .any(|slot| slot.borrow(cs).get().code == code)
        })
    }

    /// Get the current value of the error register (object 0x1001)
    pub fn error_register(&self) -> u8 {
        self.state.load().register
    }

    /// Number of records in the history, i.e. sub 0 of object 0x1003
    fn history_count(&self) -> u8 {
        self.state.load().count
    }

    /// Value of sub `n` (1 = most recent) of object 0x1003, if the history has that many records
    fn history_entry(&self, n: u8) -> Option<u32> {
        let (record, node_id) = self.lock(|cs, state| {
            if n > state.count {
                return None;
            }
            Some((self.record(cs, state, n as usize)?, state.node_id))
        })?;
        // The standard error field is the first four bytes of the EMCY message
        let payload = record.message(node_id).payload();
        Some(u32::from_le_bytes([
            payload[0], payload[1], payload[2], payload[3],
        ]))
    }

    /// Empty the history. Records waiting for transmission are still sent.
    fn clear_history(&self) {
        self.lock(|_, state| state.count = 0);
    }

    /// Write object 0x1014
    fn set_cob_id_value(&self, value: u32) -> Result<(), AbortCode> {
        if value & !(COB_ID_NOT_VALID | COB_ID_CAN_ID_MASK) != 0 {
            // Bit 30 is reserved, and extended (29-bit) IDs are not supported
            return Err(AbortCode::InvalidValue);
        }
        let can_id = (value & COB_ID_CAN_ID_MASK) as u16;
        if is_restricted_can_id(can_id) {
            return Err(AbortCode::InvalidValue);
        }
        let valid = value & COB_ID_NOT_VALID == 0;
        self.lock(|_, state| {
            // The CAN-ID may only change while the EMCY does not exist, or in the write which
            // disables it
            if state.cob_valid && valid && can_id != state.can_id() && !state.cob_id_unlocked {
                return Err(AbortCode::InvalidValue);
            }
            state.cob_id = Some(can_id);
            state.cob_valid = valid;
            if !valid {
                // Nothing is sent while the EMCY does not exist. The records stay in the history.
                state.pending = 0;
                state.in_flight = false;
            }
            Ok(())
        })
    }

    /// Restore the default of object 0x1014: the EMCY is valid, on `EMCY_BASE + node ID`
    fn reset_cob_id(&self) {
        self.lock(|_, state| {
            state.cob_id = None;
            state.cob_valid = true;
            state.cob_id_unlocked = true;
        });
    }
}

impl sealed::Sealed for Emcy<'static> {}

impl EmcySupport for Emcy<'static> {
    const ENABLED: bool = true;

    fn process(
        &self,
        node_id: NodeId,
        nmt_state: NmtState,
        now_us: u64,
        send: &mut dyn FnMut(CanMessage) -> bool,
    ) -> bool {
        let node_id = match node_id {
            NodeId::Configured(id) => id.raw(),
            NodeId::Unconfigured => 0,
        };
        let may_send =
            node_id != 0 && matches!(nmt_state, NmtState::PreOperational | NmtState::Operational);

        let mut sent_any = false;
        // The result of the `send` of the previous iteration
        let mut sent: Option<bool> = None;
        loop {
            // One critical section applies the result of the previous `send` and takes the next
            // record to send. `send` itself runs outside of it, so `raise` and the others may run
            // in between. What makes this correct:
            //
            // - `busy` is set from the critical section which takes the first record to the one
            //   which takes none, so only one call of `process` gets there at a time;
            // - `in_flight` is set here when a record is taken and is cleared by anything which
            //   makes that record no longer the oldest pending one. So if it is still set after
            //   `send`, the oldest pending record is the one which was sent, and it is the one
            //   removed. If it is clear, the record sent is already out of the pending ones (it
            //   was overwritten, or dropped with the COB-ID) and no other record may be removed.
            //   Either way the record sent is never taken again, and no other record is skipped.
            let next = self.lock(|cs, state| {
                match sent {
                    None => {
                        state.node_id = node_id;
                        state.cob_id_unlocked = false;
                        if state.busy || !may_send {
                            return None;
                        }
                    }
                    Some(true) => {
                        state.last_tx_us = Some(now_us);
                        if state.in_flight {
                            // `in_flight` implies `pending > 0`
                            state.pending = state.pending.saturating_sub(1);
                        }
                    }
                    Some(false) => {
                        // The transmit queue is full. Keep the record and try again on the next
                        // call.
                        state.busy = false;
                        state.in_flight = false;
                        return None;
                    }
                }
                state.busy = false;
                state.in_flight = false;

                if state.pending == 0 {
                    return None;
                }
                if let Some(last_tx_us) = state.last_tx_us {
                    let inhibit_us = state.inhibit_time as u64 * 100;
                    if now_us.saturating_sub(last_tx_us) < inhibit_us {
                        return None;
                    }
                }
                let record = self.record(cs, state, state.pending as usize)?;
                state.busy = true;
                state.in_flight = true;
                Some((state.can_id(), record))
            });
            let Some((can_id, record)) = next else {
                break;
            };

            let msg = record.message(node_id).to_can_message(CanId::Std(can_id));
            let queued = send(msg);
            sent_any |= queued;
            sent = Some(queued);
        }
        sent_any
    }

    fn rpdo_received(&self, rpdo: u8, len: u8, accepted: bool) {
        // One error stands for all the RPDOs. It follows the one which failed last: if several of
        // them are too short, the error stays active until that one is received correctly, and is
        // raised again by the next failure of another.
        let recovered = self.lock(|_, state| {
            if !accepted {
                state.short_rpdo = Some(rpdo);
                false
            } else if state.short_rpdo == Some(rpdo) {
                state.short_rpdo = None;
                true
            } else {
                false
            }
        });
        if !accepted {
            // If there is no room for the error, there is nothing else to report it with
            self.raise(
                emcy_code::PDO_LENGTH,
                error_register::COMMUNICATION,
                [rpdo, len, 0, 0, 0],
            )
            .ok();
        } else if recovered {
            self.clear(emcy_code::PDO_LENGTH);
        }
    }
}

/// Copy the bytes of a value to `buf`, for a read at `offset`
fn read_bytes(bytes: &[u8], offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
    if offset < bytes.len() {
        let read_len = buf.len().min(bytes.len() - offset);
        buf[..read_len].copy_from_slice(&bytes[offset..offset + read_len]);
        Ok(read_len)
    } else {
        Ok(0)
    }
}

/// Check the length of a write to a sub object of `N` bytes
fn write_bytes<const N: usize>(data: &[u8]) -> Result<[u8; N], AbortCode> {
    if data.len() < N {
        Err(AbortCode::DataTypeMismatchLengthLow)
    } else {
        data.try_into()
            .map_err(|_| AbortCode::DataTypeMismatchLengthHigh)
    }
}

/// Implements the error register object (0x1001) of a node which produces EMCY messages
///
/// A read-only u8 VAR: the live value of [`Emcy::error_register`].
#[allow(missing_debug_implementations)]
pub struct ErrorRegisterObject {
    emcy: &'static Emcy<'static>,
}

impl ErrorRegisterObject {
    /// Create the object
    pub const fn new(emcy: &'static Emcy<'static>) -> Self {
        Self { emcy }
    }
}

impl ObjectAccess for ErrorRegisterObject {
    fn read(&self, sub: u8, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        match sub {
            0 => read_bytes(&[self.emcy.error_register()], offset, buf),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn read_size(&self, sub: u8) -> Result<usize, AbortCode> {
        match sub {
            0 => Ok(1),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn write(&self, sub: u8, _data: &[u8]) -> Result<(), AbortCode> {
        match sub {
            0 => Err(AbortCode::ReadOnly),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn object_code(&self) -> ObjectCode {
        ObjectCode::Var
    }

    fn sub_info(&self, sub: u8) -> Result<SubInfo, AbortCode> {
        match sub {
            0 => Ok(SubInfo::new_u8()),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }
}

/// Implements the pre-defined error field object (0x1003): the history of the EMCY messages
///
/// An ARRAY of u32 with one element per record of the [`EmcyStorage`].
///
/// - Sub 0 is the number of records in the history. Writing 0 to it empties the history (the
///   messages waiting for transmission are still sent); any other value is refused with
///   [`AbortCode::InvalidValue`].
/// - Sub n is the n-th most recent record (1 = most recent), as the first four bytes of its EMCY
///   message: `code | register << 16 | info[0] << 24`. Error resets (code 0) are part of the
///   history. Reading a sub index above the number of records aborts with [`AbortCode::NoData`].
#[allow(missing_debug_implementations)]
pub struct ErrorHistoryObject {
    emcy: &'static Emcy<'static>,
}

impl ErrorHistoryObject {
    /// Create the object
    pub const fn new(emcy: &'static Emcy<'static>) -> Self {
        Self { emcy }
    }

    /// The highest sub index, i.e. the capacity of the history
    fn capacity(&self) -> u8 {
        // At most MAX_RECORDS, as checked by `Emcy::new`
        self.emcy.records.len() as u8
    }
}

impl ObjectAccess for ErrorHistoryObject {
    fn read(&self, sub: u8, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        if sub == 0 {
            read_bytes(&[self.emcy.history_count()], offset, buf)
        } else if sub <= self.capacity() {
            let value = self.emcy.history_entry(sub).ok_or(AbortCode::NoData)?;
            read_bytes(&value.to_le_bytes(), offset, buf)
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    fn read_size(&self, sub: u8) -> Result<usize, AbortCode> {
        if sub == 0 {
            Ok(1)
        } else if sub <= self.capacity() {
            Ok(4)
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    fn write(&self, sub: u8, data: &[u8]) -> Result<(), AbortCode> {
        if sub == 0 {
            let [value] = write_bytes(data)?;
            if value != 0 {
                return Err(AbortCode::InvalidValue);
            }
            self.emcy.clear_history();
            Ok(())
        } else if sub <= self.capacity() {
            Err(AbortCode::ReadOnly)
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    fn object_code(&self) -> ObjectCode {
        ObjectCode::Array
    }

    fn sub_info(&self, sub: u8) -> Result<SubInfo, AbortCode> {
        if sub == 0 {
            Ok(SubInfo::new_u8().rw_access())
        } else if sub <= self.capacity() {
            Ok(SubInfo::new_u32())
        } else {
            Err(AbortCode::NoSuchSubIndex)
        }
    }

    // Sub 0 is the number of records, not the highest sub index
    fn max_sub_number(&self) -> u8 {
        self.capacity()
    }
}

/// Implements the COB-ID EMCY object (0x1014)
///
/// A read-write u32 VAR. Bit 31 set means that the EMCY does not exist: no EMCY message is sent,
/// and the ones waiting for transmission are dropped. Bits 0..=10 are the CAN-ID; the other bits
/// must be 0. The default is `0x80 + node ID`, valid.
///
/// A write is refused with [`AbortCode::InvalidValue`] if it sets one of the bits 11..=30, if the
/// CAN-ID is one of the restricted CAN-IDs of CiA 301 (0x000..=0x07F, 0x101..=0x180,
/// 0x581..=0x5FF, 0x601..=0x67F, 0x6E0..=0x6FF, 0x701..=0x7FF), or if it changes the CAN-ID while the EMCY is valid and stays valid: the CAN-ID
/// may only be changed while bit 31 is set, or by the write which sets it. There is one exception,
/// so that a stored value can be restored: after the object is reset to its default, the CAN-ID
/// may be changed freely until the next call of [`Node::process`](crate::Node::process).
///
/// The object is only persisted when its value is not the default.
#[allow(missing_debug_implementations)]
pub struct EmcyCobIdObject {
    emcy: &'static Emcy<'static>,
}

impl EmcyCobIdObject {
    /// Create the object
    pub const fn new(emcy: &'static Emcy<'static>) -> Self {
        Self { emcy }
    }

    /// Reset the object to its default value: `0x80 + node ID`, valid
    pub fn reset_object(&self) {
        self.emcy.reset_cob_id();
    }

    /// The object is only persisted when it does not have its default value
    fn should_persist(&self) -> bool {
        let state = self.emcy.state.load();
        state.cob_id_value() != state.default_cob_id_value()
    }
}

impl ObjectAccess for EmcyCobIdObject {
    fn read(&self, sub: u8, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        match sub {
            0 => {
                let value = self.emcy.state.load().cob_id_value();
                read_bytes(&value.to_le_bytes(), offset, buf)
            }
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn read_size(&self, sub: u8) -> Result<usize, AbortCode> {
        match sub {
            0 => Ok(4),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn write(&self, sub: u8, data: &[u8]) -> Result<(), AbortCode> {
        match sub {
            0 => {
                let value = u32::from_le_bytes(write_bytes(data)?);
                self.emcy.set_cob_id_value(value)
            }
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn object_code(&self) -> ObjectCode {
        ObjectCode::Var
    }

    fn sub_info(&self, sub: u8) -> Result<SubInfo, AbortCode> {
        match sub {
            0 => Ok(SubInfo::new_u32()
                .rw_access()
                .persist(self.should_persist())),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }
}

/// Implements the inhibit time EMCY object (0x1015)
///
/// A read-write, persisted u16 VAR: the minimum time between two EMCY messages, in multiples of
/// 100 µs. 0 disables the inhibit time. A new value applies from the next EMCY message on.
#[allow(missing_debug_implementations)]
pub struct EmcyInhibitTimeObject {
    emcy: &'static Emcy<'static>,
}

impl EmcyInhibitTimeObject {
    /// Create the object
    pub const fn new(emcy: &'static Emcy<'static>) -> Self {
        Self { emcy }
    }

    /// Reset the object to its default value, the one given to [`Emcy::new`]
    pub fn reset_object(&self) {
        self.emcy
            .lock(|_, state| state.inhibit_time = self.emcy.default_inhibit_time);
    }
}

impl ObjectAccess for EmcyInhibitTimeObject {
    fn read(&self, sub: u8, offset: usize, buf: &mut [u8]) -> Result<usize, AbortCode> {
        match sub {
            0 => {
                let value = self.emcy.state.load().inhibit_time;
                read_bytes(&value.to_le_bytes(), offset, buf)
            }
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn read_size(&self, sub: u8) -> Result<usize, AbortCode> {
        match sub {
            0 => Ok(2),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn write(&self, sub: u8, data: &[u8]) -> Result<(), AbortCode> {
        match sub {
            0 => {
                let value = u16::from_le_bytes(write_bytes(data)?);
                self.emcy.lock(|_, state| state.inhibit_time = value);
                Ok(())
            }
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }

    fn object_code(&self) -> ObjectCode {
        ObjectCode::Var
    }

    fn sub_info(&self, sub: u8) -> Result<SubInfo, AbortCode> {
        match sub {
            0 => Ok(SubInfo::new_u16().rw_access().persist(true)),
            _ => Err(AbortCode::NoSuchSubIndex),
        }
    }
}

#[cfg(test)]
mod tests {
    use zencan_common::protocol::emcy_code;

    use super::*;

    const NODE: u8 = 5;
    const DEFAULT_ID: u16 = 0x85;

    fn make_emcy<const A: usize, const H: usize>(inhibit_time: u16) -> &'static Emcy<'static> {
        let storage = Box::leak(Box::new(EmcyStorage::<A, H>::new()));
        Box::leak(Box::new(Emcy::new(storage, inhibit_time)))
    }

    fn node_id() -> NodeId {
        NodeId::new(NODE).unwrap()
    }

    /// Run `process` on a configured, pre-operational node with a transmit queue which is never
    /// full. Returns the frames sent.
    fn process(emcy: &Emcy<'static>, now_us: u64) -> Vec<CanMessage> {
        let mut frames = Vec::new();
        let sent = emcy.process(node_id(), NmtState::PreOperational, now_us, &mut |msg| {
            frames.push(msg);
            true
        });
        assert_eq!(sent, !frames.is_empty());
        frames
    }

    /// The error codes of the frames
    fn codes(frames: &[CanMessage]) -> Vec<u16> {
        frames
            .iter()
            .map(|msg| u16::from_le_bytes([msg.data()[0], msg.data()[1]]))
            .collect()
    }

    fn frame(id: u16, data: [u8; 8]) -> CanMessage {
        CanMessage::new(CanId::Std(id), &data)
    }

    #[test]
    fn test_raise_queues_one_frame() {
        let emcy = make_emcy::<4, 4>(0);
        assert_eq!(
            emcy.raise(
                emcy_code::TEMPERATURE | 0x01,
                error_register::TEMPERATURE,
                [1, 2, 3, 4, 5]
            ),
            Ok(true)
        );
        assert!(emcy.is_active(0x4001));
        assert_eq!(
            process(emcy, 0),
            [frame(DEFAULT_ID, [0x01, 0x40, 0x09, 1, 2, 3, 4, 5])]
        );
        // Sent once only
        assert_eq!(process(emcy, 1), []);
    }

    #[test]
    fn test_raise_twice_sends_once() {
        let emcy = make_emcy::<4, 4>(0);
        assert_eq!(
            emcy.raise(0x4001, error_register::TEMPERATURE, [0; 5]),
            Ok(true)
        );
        assert_eq!(
            emcy.raise(0x4001, error_register::VOLTAGE, [9; 5]),
            Ok(false)
        );
        assert_eq!(codes(&process(emcy, 0)), [0x4001]);
        // Still nothing new once the first frame is out
        assert_eq!(emcy.raise(0x4001, 0, [0; 5]), Ok(false));
        assert_eq!(process(emcy, 0), []);
        // The second raise changed nothing
        assert_eq!(emcy.error_register(), 0x09);
    }

    #[test]
    fn test_error_register() {
        let emcy = make_emcy::<4, 8>(0);
        assert_eq!(emcy.error_register(), 0);
        emcy.raise(0x3000, error_register::VOLTAGE, [0; 5]).unwrap();
        assert_eq!(emcy.error_register(), 0x05);
        // Bit 6 is reserved and never set
        emcy.raise(0xFF00, 0xC0, [0; 5]).unwrap();
        assert_eq!(emcy.error_register(), 0x85);
        // No register bit at all still sets the generic bit
        emcy.raise(0x1000, 0, [0; 5]).unwrap();
        assert_eq!(emcy.error_register(), 0x85);
        // Each record has the register of its time
        let frames = process(emcy, 0);
        assert_eq!(
            frames.iter().map(|f| f.data()[2]).collect::<Vec<_>>(),
            [0x05, 0x85, 0x85]
        );

        assert!(emcy.clear(0x3000));
        assert_eq!(emcy.error_register(), 0x81);
        assert!(emcy.clear(0xFF00));
        assert_eq!(emcy.error_register(), 0x01);
        assert!(emcy.clear(0x1000));
        assert_eq!(emcy.error_register(), 0);
    }

    #[test]
    fn test_clear_sends_reset_with_remaining_register() {
        let emcy = make_emcy::<4, 8>(0);
        emcy.raise(0x4001, error_register::TEMPERATURE, [1; 5])
            .unwrap();
        emcy.raise(0x3001, error_register::VOLTAGE, [2; 5]).unwrap();
        process(emcy, 0);

        assert!(emcy.clear(0x4001));
        assert!(!emcy.is_active(0x4001));
        assert!(emcy.is_active(0x3001));
        assert_eq!(
            process(emcy, 0),
            [frame(DEFAULT_ID, [0, 0, 0x05, 0, 0, 0, 0, 0])]
        );

        assert!(emcy.clear(0x3001));
        assert_eq!(process(emcy, 0), [frame(DEFAULT_ID, [0; 8])]);
    }

    #[test]
    fn test_clear_inactive_does_nothing() {
        let emcy = make_emcy::<4, 4>(0);
        assert!(!emcy.clear(0x4001));
        assert!(!emcy.clear(0x0000));
        emcy.raise(0x3001, 0, [0; 5]).unwrap();
        assert!(!emcy.clear(0x4001));
        assert!(!emcy.clear(0x0000));
        assert_eq!(codes(&process(emcy, 0)), [0x3001]);
        assert_eq!(emcy.history_count(), 1);
        assert!(emcy.is_active(0x3001));
    }

    #[test]
    fn test_clear_all() {
        let emcy = make_emcy::<4, 8>(0);
        // Nothing active: nothing queued
        emcy.clear_all();
        assert_eq!(process(emcy, 0), []);

        emcy.raise(0x4001, error_register::TEMPERATURE, [0; 5])
            .unwrap();
        emcy.raise(0x3001, error_register::VOLTAGE, [0; 5]).unwrap();
        process(emcy, 0);
        emcy.clear_all();
        assert_eq!(emcy.error_register(), 0);
        assert!(!emcy.is_active(0x4001));
        assert!(!emcy.is_active(0x3001));
        // A single reset frame
        assert_eq!(process(emcy, 0), [frame(DEFAULT_ID, [0; 8])]);
        // The slots are free again
        for code in 0x1001..0x1005 {
            assert_eq!(emcy.raise(code, 0, [0; 5]), Ok(true));
        }
    }

    #[test]
    fn test_invalid_code_rejected() {
        let emcy = make_emcy::<4, 4>(0);
        assert_eq!(emcy.raise(0x0000, 0, [0; 5]), Err(EmcyError::InvalidCode));
        assert_eq!(emcy.raise(0x00FF, 0, [0; 5]), Err(EmcyError::InvalidCode));
        assert!(!emcy.is_active(0x0000));
        assert!(!emcy.is_active(0x00FF));
        assert_eq!(emcy.error_register(), 0);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_active_table_full() {
        let emcy = make_emcy::<2, 8>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        assert_eq!(
            emcy.raise(0x1003, error_register::VOLTAGE, [0; 5]),
            Err(EmcyError::TooManyActiveErrors)
        );
        assert!(!emcy.is_active(0x1003));
        assert_eq!(emcy.error_register(), 0x01);
        // An active error is still recognized when the table is full
        assert_eq!(emcy.raise(0x1002, 0, [0; 5]), Ok(false));
        assert_eq!(codes(&process(emcy, 0)), [0x1001, 0x1002]);
        assert_eq!(emcy.history_count(), 2);

        // A freed slot can be used again
        emcy.clear(0x1001);
        assert_eq!(emcy.raise(0x1003, 0, [0; 5]), Ok(true));
    }

    #[test]
    fn test_empty_storage() {
        let no_records = make_emcy::<2, 0>(0);
        assert_eq!(
            no_records.raise(0x1001, 0, [0; 5]),
            Err(EmcyError::TooManyActiveErrors)
        );
        assert!(!no_records.is_active(0x1001));
        assert_eq!(no_records.error_register(), 0);
        assert!(!no_records.clear(0x1001));
        no_records.clear_all();
        assert_eq!(process(no_records, 0), []);
        let history = ErrorHistoryObject::new(no_records);
        assert_eq!(history.read_u8(0), Ok(0));
        assert_eq!(history.read_u32(1), Err(AbortCode::NoSuchSubIndex));

        let no_active = make_emcy::<0, 2>(0);
        assert_eq!(
            no_active.raise(0x1001, 0, [0; 5]),
            Err(EmcyError::TooManyActiveErrors)
        );
        assert!(!no_active.clear(0x1001));
        no_active.clear_all();
        assert_eq!(process(no_active, 0), []);
    }

    #[test]
    fn test_ring_overflow_drops_oldest_unsent() {
        let emcy = make_emcy::<8, 3>(0);
        for code in 0x1001..=0x1005 {
            emcy.raise(code, 0, [0; 5]).unwrap();
        }
        assert_eq!(codes(&process(emcy, 0)), [0x1003, 0x1004, 0x1005]);
        assert_eq!(process(emcy, 0), []);

        // Records which were sent are overwritten without any loss
        emcy.raise(0x1006, 0, [0; 5]).unwrap();
        emcy.raise(0x1007, 0, [0; 5]).unwrap();
        assert_eq!(codes(&process(emcy, 0)), [0x1006, 0x1007]);
    }

    #[test]
    fn test_history() {
        let emcy = make_emcy::<4, 3>(0);
        let history = ErrorHistoryObject::new(emcy);
        assert_eq!(history.object_code(), ObjectCode::Array);
        assert_eq!(history.max_sub_number(), 3);
        assert_eq!(history.sub_info(0), Ok(SubInfo::new_u8().rw_access()));
        assert_eq!(history.sub_info(3), Ok(SubInfo::new_u32()));
        assert_eq!(history.sub_info(4), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(history.read_size(0), Ok(1));
        assert_eq!(history.read_size(3), Ok(4));
        assert_eq!(history.read_size(4), Err(AbortCode::NoSuchSubIndex));

        assert_eq!(history.read_u8(0), Ok(0));
        assert_eq!(history.read_u32(1), Err(AbortCode::NoData));
        assert_eq!(history.read_u32(3), Err(AbortCode::NoData));
        assert_eq!(history.read_u32(4), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(history.read_u32(255), Err(AbortCode::NoSuchSubIndex));

        emcy.raise(0x4001, error_register::TEMPERATURE, [0xAA, 1, 2, 3, 4])
            .unwrap();
        emcy.raise(0x3002, error_register::VOLTAGE, [0xBB, 0, 0, 0, 0])
            .unwrap();
        assert_eq!(history.read_u8(0), Ok(2));
        // Sub 1 is the most recent
        assert_eq!(history.read_u32(1), Ok(0xBB0D_3002));
        assert_eq!(history.read_u32(2), Ok(0xAA09_4001));
        assert_eq!(history.read_u32(3), Err(AbortCode::NoData));

        // Partial reads
        let mut buf = [0; 2];
        assert_eq!(history.read(1, 2, &mut buf), Ok(2));
        assert_eq!(buf, [0x0D, 0xBB]);
        assert_eq!(history.read(1, 4, &mut buf), Ok(0));

        // Error resets are part of the history, and the oldest record falls out
        emcy.clear(0x4001);
        emcy.clear(0x3002);
        assert_eq!(history.read_u8(0), Ok(3));
        assert_eq!(history.read_u32(1), Ok(0x0000_0000));
        assert_eq!(history.read_u32(2), Ok(0x0005_0000));
        assert_eq!(history.read_u32(3), Ok(0xBB0D_3002));

        // The array elements are read only
        assert_eq!(history.write(1, &[0; 4]), Err(AbortCode::ReadOnly));
        assert_eq!(history.write(4, &[0; 4]), Err(AbortCode::NoSuchSubIndex));
    }

    #[test]
    fn test_history_clear() {
        let emcy = make_emcy::<4, 4>(0);
        let history = ErrorHistoryObject::new(emcy);
        emcy.raise(0x4001, 0, [0; 5]).unwrap();
        emcy.raise(0x3002, 0, [0; 5]).unwrap();

        assert_eq!(history.write(0, &[1]), Err(AbortCode::InvalidValue));
        assert_eq!(history.write(0, &[2]), Err(AbortCode::InvalidValue));
        assert_eq!(
            history.write(0, &[]),
            Err(AbortCode::DataTypeMismatchLengthLow)
        );
        assert_eq!(
            history.write(0, &[0, 0]),
            Err(AbortCode::DataTypeMismatchLengthHigh)
        );
        assert_eq!(history.read_u8(0), Ok(2));

        assert_eq!(history.write(0, &[0]), Ok(()));
        assert_eq!(history.read_u8(0), Ok(0));
        assert_eq!(history.read_u32(1), Err(AbortCode::NoData));
        // The errors stay active
        assert!(emcy.is_active(0x4001));
        assert_eq!(emcy.error_register(), 0x01);

        // The pending frames are not dropped
        assert_eq!(codes(&process(emcy, 0)), [0x4001, 0x3002]);

        // The history fills again from empty
        emcy.clear(0x4001);
        assert_eq!(history.read_u8(0), Ok(1));
        assert_eq!(history.read_u32(1), Ok(0x0001_0000));
        assert_eq!(history.read_u32(2), Err(AbortCode::NoData));
    }

    #[test]
    fn test_no_emission_until_configured_and_started() {
        fn run(emcy: &Emcy<'static>, node_id: NodeId, nmt_state: NmtState) -> Vec<u16> {
            let mut frames = Vec::new();
            emcy.process(node_id, nmt_state, 0, &mut |msg| {
                frames.push(msg);
                true
            });
            codes(&frames)
        }

        let emcy = make_emcy::<4, 4>(0);
        emcy.raise(0x4001, 0, [0; 5]).unwrap();

        assert_eq!(
            run(emcy, NodeId::Unconfigured, NmtState::PreOperational),
            []
        );
        assert_eq!(run(emcy, NodeId::Unconfigured, NmtState::Operational), []);
        assert_eq!(run(emcy, node_id(), NmtState::Bootup), []);
        assert_eq!(run(emcy, node_id(), NmtState::Stopped), []);
        assert_eq!(run(emcy, node_id(), NmtState::PreOperational), [0x4001]);

        emcy.raise(0x4002, 0, [0; 5]).unwrap();
        assert_eq!(run(emcy, node_id(), NmtState::Stopped), []);
        assert_eq!(run(emcy, node_id(), NmtState::Operational), [0x4002]);
    }

    #[test]
    fn test_error_register_object() {
        let emcy = make_emcy::<4, 4>(0);
        let object = ErrorRegisterObject::new(emcy);
        assert_eq!(object.object_code(), ObjectCode::Var);
        assert_eq!(object.sub_info(0), Ok(SubInfo::new_u8()));
        assert_eq!(object.sub_info(1), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(object.read_size(0), Ok(1));
        assert_eq!(object.read_u8(0), Ok(0));
        emcy.raise(0x4001, error_register::TEMPERATURE, [0; 5])
            .unwrap();
        assert_eq!(object.read_u8(0), Ok(0x09));
        assert_eq!(object.read_u8(1), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(object.write(0, &[0]), Err(AbortCode::ReadOnly));
        assert_eq!(object.write(1, &[0]), Err(AbortCode::NoSuchSubIndex));
    }

    fn write_u32(object: &dyn ObjectAccess, value: u32) -> Result<(), AbortCode> {
        object.write(0, &value.to_le_bytes())
    }

    /// An EMCY which has seen the node ID and is past the restore window of its COB-ID
    fn make_running_emcy() -> &'static Emcy<'static> {
        let emcy = make_emcy::<4, 4>(0);
        assert_eq!(process(emcy, 0), []);
        emcy
    }

    #[test]
    fn test_cob_id_object_default() {
        let emcy = make_emcy::<4, 4>(0);
        let object = EmcyCobIdObject::new(emcy);
        assert_eq!(object.object_code(), ObjectCode::Var);
        assert_eq!(object.read_size(0), Ok(4));
        assert_eq!(object.read_size(1), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(object.sub_info(1), Err(AbortCode::NoSuchSubIndex));
        // The node ID is not known before the first process call
        assert_eq!(object.read_u32(0), Ok(0x80));
        assert_eq!(object.sub_info(0), Ok(SubInfo::new_u32().rw_access()));
        process(emcy, 0);
        assert_eq!(object.read_u32(0), Ok(0x85));
        assert_eq!(object.sub_info(0), Ok(SubInfo::new_u32().rw_access()));
        // It follows the node ID
        emcy.process(
            NodeId::new(6).unwrap(),
            NmtState::PreOperational,
            0,
            &mut |_| true,
        );
        assert_eq!(object.read_u32(0), Ok(0x86));

        let mut buf = [0; 4];
        assert_eq!(object.read(0, 0, &mut buf[..1]), Ok(1));
        assert_eq!(buf[0], 0x86);
        assert_eq!(object.read(0, 4, &mut buf), Ok(0));
    }

    #[test]
    fn test_cob_id_object_write_rules() {
        let emcy = make_running_emcy();
        let object = EmcyCobIdObject::new(emcy);

        assert_eq!(
            object.write(0, &[0; 3]),
            Err(AbortCode::DataTypeMismatchLengthLow)
        );
        assert_eq!(
            object.write(0, &[0; 5]),
            Err(AbortCode::DataTypeMismatchLengthHigh)
        );
        assert_eq!(object.write(1, &[0; 4]), Err(AbortCode::NoSuchSubIndex));
        // Bits 11..=30 must be 0
        for bit in 11..=30 {
            assert_eq!(
                write_u32(&object, 0x85 | 1 << bit),
                Err(AbortCode::InvalidValue)
            );
            assert_eq!(
                write_u32(&object, 0x8000_0085 | 1 << bit),
                Err(AbortCode::InvalidValue)
            );
        }
        // Restricted CAN-IDs: NMT, SYNC of no node, the default SDO channels, heartbeat, LSS...
        for id in [
            0x01, 0x7F, 0x101, 0x180, 0x581, 0x5FF, 0x601, 0x67F, 0x6E0, 0x6FF, 0x701, 0x705,
            0x7E4, 0x7E5, 0x7FF,
        ] {
            assert_eq!(write_u32(&object, id), Err(AbortCode::InvalidValue));
            assert_eq!(
                write_u32(&object, 0x8000_0000 | id),
                Err(AbortCode::InvalidValue)
            );
        }
        assert_eq!(object.read_u32(0), Ok(0x85));
        // CAN-ID 0
        assert_eq!(write_u32(&object, 0), Err(AbortCode::InvalidValue));
        assert_eq!(
            write_u32(&object, 0x8000_0000),
            Err(AbortCode::InvalidValue)
        );
        // Changing the CAN-ID of a valid EMCY
        assert_eq!(write_u32(&object, 0x223), Err(AbortCode::InvalidValue));
        assert_eq!(object.read_u32(0), Ok(0x85));

        // Writing the current value is fine
        assert_eq!(write_u32(&object, 0x85), Ok(()));
        assert_eq!(object.read_u32(0), Ok(0x85));
        assert!(!object.sub_info(0).unwrap().persist);

        // The ID may change in the write which disables the EMCY, and while it is disabled
        assert_eq!(write_u32(&object, 0x8000_0223), Ok(()));
        assert_eq!(object.read_u32(0), Ok(0x8000_0223));
        assert!(object.sub_info(0).unwrap().persist);
        assert_eq!(write_u32(&object, 0x8000_0224), Ok(()));
        assert_eq!(write_u32(&object, 0x6DF), Ok(()));
        assert_eq!(object.read_u32(0), Ok(0x6DF));
        assert!(object.sub_info(0).unwrap().persist);
        // But not once it is valid again
        assert_eq!(write_u32(&object, 0x6DE), Err(AbortCode::InvalidValue));

        // A disabled EMCY on the default ID is not the default value
        assert_eq!(write_u32(&object, 0x8000_06DF), Ok(()));
        assert_eq!(write_u32(&object, 0x8000_0085), Ok(()));
        assert!(object.sub_info(0).unwrap().persist);
        assert_eq!(write_u32(&object, 0x85), Ok(()));
        assert!(!object.sub_info(0).unwrap().persist);
    }

    #[test]
    fn test_cob_id_custom_id_is_used() {
        let emcy = make_running_emcy();
        let object = EmcyCobIdObject::new(emcy);
        write_u32(&object, 0x8000_0223).unwrap();
        write_u32(&object, 0x223).unwrap();
        emcy.raise(0x4001, 0, [7; 5]).unwrap();
        assert_eq!(
            process(emcy, 0),
            [frame(0x223, [0x01, 0x40, 0x01, 7, 7, 7, 7, 7])]
        );

        // Back to the default
        object.reset_object();
        assert_eq!(object.read_u32(0), Ok(0x85));
        emcy.clear(0x4001);
        assert_eq!(process(emcy, 0), [frame(DEFAULT_ID, [0; 8])]);
    }

    #[test]
    fn test_cob_id_disable_drops_pending_frames() {
        let emcy = make_running_emcy();
        let object = EmcyCobIdObject::new(emcy);
        let history = ErrorHistoryObject::new(emcy);
        emcy.raise(0x4001, 0, [0; 5]).unwrap();
        emcy.raise(0x4002, 0, [0; 5]).unwrap();

        write_u32(&object, 0x8000_0085).unwrap();
        assert_eq!(process(emcy, 0), []);
        // Errors raised while disabled are not sent either, even after the EMCY is enabled again
        emcy.raise(0x4003, 0, [0; 5]).unwrap();
        assert_eq!(process(emcy, 0), []);
        write_u32(&object, 0x85).unwrap();
        assert_eq!(process(emcy, 0), []);
        // The history has them all
        assert_eq!(history.read_u8(0), Ok(3));
        assert_eq!(history.read_u32(1), Ok(0x0001_4003));
        assert_eq!(history.read_u32(3), Ok(0x0001_4001));
        // And the errors are active
        assert!(emcy.is_active(0x4001));

        emcy.clear(0x4001);
        assert_eq!(codes(&process(emcy, 0)), [0x0000]);
    }

    #[test]
    fn test_cob_id_restore_after_reset() {
        let emcy = make_running_emcy();
        let object = EmcyCobIdObject::new(emcy);
        // During an NMT reset, the object is reset and then a stored value is written back
        object.reset_object();
        assert_eq!(write_u32(&object, 0x223), Ok(()));
        assert_eq!(object.read_u32(0), Ok(0x223));
        // Once the node runs again, the usual rule applies
        process(emcy, 0);
        assert_eq!(write_u32(&object, 0x224), Err(AbortCode::InvalidValue));

        // The same goes for a value restored before the first process call
        let emcy = make_emcy::<4, 4>(0);
        let object = EmcyCobIdObject::new(emcy);
        assert_eq!(write_u32(&object, 0x223), Ok(()));
        emcy.raise(0x4001, 0, [0; 5]).unwrap();
        assert_eq!(process(emcy, 0)[0].id(), CanId::Std(0x223));
    }

    #[test]
    fn test_inhibit_time_object() {
        let emcy = make_emcy::<4, 4>(25);
        let object = EmcyInhibitTimeObject::new(emcy);
        assert_eq!(object.object_code(), ObjectCode::Var);
        assert_eq!(
            object.sub_info(0),
            Ok(SubInfo::new_u16().rw_access().persist(true))
        );
        assert_eq!(object.sub_info(1), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(object.read_size(0), Ok(2));
        assert_eq!(object.read_u16(0), Ok(25));
        assert_eq!(
            object.write(0, &[1]),
            Err(AbortCode::DataTypeMismatchLengthLow)
        );
        assert_eq!(
            object.write(0, &[1, 2, 3]),
            Err(AbortCode::DataTypeMismatchLengthHigh)
        );
        assert_eq!(object.write(1, &[1, 2]), Err(AbortCode::NoSuchSubIndex));
        assert_eq!(object.write(0, &1000u16.to_le_bytes()), Ok(()));
        assert_eq!(object.read_u16(0), Ok(1000));
        let mut buf = [0; 1];
        assert_eq!(object.read(0, 1, &mut buf), Ok(1));
        assert_eq!(buf, [0x03]);
        object.reset_object();
        assert_eq!(object.read_u16(0), Ok(25));
    }

    #[test]
    fn test_inhibit_time_spacing() {
        // 10 * 100 us = 1 ms between frames
        let emcy = make_emcy::<4, 8>(10);
        let object = EmcyInhibitTimeObject::new(emcy);
        emcy.raise(0x4001, 0, [0; 5]).unwrap();
        emcy.raise(0x4002, 0, [0; 5]).unwrap();
        emcy.raise(0x4003, 0, [0; 5]).unwrap();
        emcy.raise(0x4004, 0, [0; 5]).unwrap();

        // The first frame is not delayed, whatever the time
        assert_eq!(codes(&process(emcy, 500)), [0x4001]);
        assert_eq!(process(emcy, 500), []);
        assert_eq!(process(emcy, 1499), []);
        assert_eq!(codes(&process(emcy, 1500)), [0x4002]);
        assert_eq!(process(emcy, 2499), []);
        // The time counts from the frame actually sent
        assert_eq!(codes(&process(emcy, 4000)), [0x4003]);
        assert_eq!(process(emcy, 4999), []);

        // A new inhibit time applies to the next frame
        object.write(0, &0u16.to_le_bytes()).unwrap();
        assert_eq!(codes(&process(emcy, 4999)), [0x4004]);

        // Without inhibit time, everything goes at once
        emcy.clear(0x4001);
        emcy.clear(0x4002);
        emcy.clear(0x4003);
        assert_eq!(codes(&process(emcy, 4999)), [0, 0, 0]);
    }

    #[test]
    fn test_inhibit_time_applies_to_failed_send_only_when_sent() {
        let emcy = make_emcy::<4, 8>(10);
        emcy.raise(0x4001, 0, [0; 5]).unwrap();
        emcy.raise(0x4002, 0, [0; 5]).unwrap();
        // A frame which was not queued does not start the inhibit time
        assert!(!emcy.process(node_id(), NmtState::Operational, 0, &mut |_| false));
        assert_eq!(codes(&process(emcy, 1)), [0x4001]);
        assert_eq!(process(emcy, 1000), []);
        assert_eq!(codes(&process(emcy, 1001)), [0x4002]);
    }

    #[test]
    fn test_send_failure_keeps_record_pending() {
        let emcy = make_emcy::<4, 4>(0);
        emcy.raise(0x4001, 0, [1; 5]).unwrap();
        emcy.raise(0x4002, 0, [2; 5]).unwrap();

        let mut attempts = Vec::new();
        let sent = emcy.process(node_id(), NmtState::Operational, 0, &mut |msg| {
            attempts.push(msg);
            false
        });
        assert!(!sent);
        // One attempt only: the queue is full, there is no point in trying the next record
        assert_eq!(codes(&attempts), [0x4001]);

        // The queue takes one frame, then is full again
        let mut frames = Vec::new();
        let sent = emcy.process(node_id(), NmtState::Operational, 0, &mut |msg| {
            if frames.is_empty() {
                frames.push(msg);
                true
            } else {
                false
            }
        });
        assert!(sent);
        assert_eq!(codes(&frames), [0x4001]);

        assert_eq!(
            process(emcy, 0),
            [frame(DEFAULT_ID, [0x02, 0x40, 0x01, 2, 2, 2, 2, 2])]
        );
        assert_eq!(process(emcy, 0), []);
    }

    /// Run `process`, calling `interrupt` from inside the n-th call of `send` (n from 0), and
    /// refusing the frames for which `accept` returns false
    fn process_interrupted(
        emcy: &Emcy<'static>,
        mut interrupt: impl FnMut(usize),
        accept: impl Fn(usize) -> bool,
    ) -> Vec<u16> {
        let mut frames = Vec::new();
        let mut n = 0;
        emcy.process(node_id(), NmtState::Operational, 0, &mut |msg| {
            interrupt(n);
            let accepted = accept(n);
            if accepted {
                frames.push(msg);
            }
            n += 1;
            accepted
        });
        codes(&frames)
    }

    #[test]
    fn test_raise_during_send() {
        let emcy = make_emcy::<8, 4>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    emcy.raise(0x1002, 0, [0; 5]).unwrap();
                }
            },
            |_| true,
        );
        // The new record is sent after the one in flight, by the same call
        assert_eq!(sent, [0x1001, 0x1002]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_raise_during_send_overwrites_record_in_flight() {
        // The ring is full of pending records: 0x1001 (in flight) and 0x1002
        let emcy = make_emcy::<8, 2>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    // Overwrites 0x1001
                    emcy.raise(0x1003, 0, [0; 5]).unwrap();
                }
            },
            |_| true,
        );
        // 0x1001 went out; 0x1002 must not be taken for it, and nothing is sent twice
        assert_eq!(sent, [0x1001, 0x1002, 0x1003]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_raise_during_failed_send_overwrites_record_in_flight() {
        let emcy = make_emcy::<8, 2>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    emcy.raise(0x1003, 0, [0; 5]).unwrap();
                }
            },
            |_| false,
        );
        assert_eq!(sent, []);
        // 0x1001 was overwritten before it could be sent. The two others are still there.
        assert_eq!(codes(&process(emcy, 0)), [0x1002, 0x1003]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_raise_during_send_overwrites_whole_ring() {
        let emcy = make_emcy::<8, 2>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    // Overwrites 0x1001 and 0x1002: the ring is back to the state it had when the
                    // frame in flight was taken, with other records
                    emcy.raise(0x1003, 0, [0; 5]).unwrap();
                    emcy.raise(0x1004, 0, [0; 5]).unwrap();
                }
            },
            |_| true,
        );
        assert_eq!(sent, [0x1001, 0x1003, 0x1004]);
        assert_eq!(process(emcy, 0), []);

        // The same with a ring of one record, overwritten on every send
        let emcy = make_emcy::<8, 1>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n < 3 {
                    emcy.raise(0x2000 + n as u16, 0, [0; 5]).unwrap();
                }
            },
            |_| true,
        );
        assert_eq!(sent, [0x1001, 0x2000, 0x2001, 0x2002]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_ring_wraps_many_times_during_send() {
        // Push exactly 256 records during one send, so that a u8 sequence counter would be back
        // to the value it had when the record in flight was taken
        let emcy = make_emcy::<1, 4>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    for i in 0..128 {
                        assert!(emcy.clear(0x1001 + i));
                        assert_eq!(emcy.raise(0x1002 + i, 0, [0; 5]), Ok(true));
                    }
                }
            },
            |n| n != 0,
        );
        // The send in flight failed and its record is gone; the four most recent records remain
        assert_eq!(sent, []);
        assert_eq!(codes(&process(emcy, 0)), [0x0000, 0x1080, 0x0000, 0x1081]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_clear_during_send() {
        let emcy = make_emcy::<8, 4>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    assert!(emcy.clear(0x1001));
                }
            },
            |_| true,
        );
        assert_eq!(sent, [0x1001, 0x0000]);
    }

    #[test]
    fn test_cob_id_disabled_during_send() {
        let emcy = make_running_emcy();
        let object = EmcyCobIdObject::new(emcy);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    // Drops both records, then one new record is queued
                    write_u32(&object, 0x8000_0085).unwrap();
                    write_u32(&object, 0x85).unwrap();
                    emcy.raise(0x1003, 0, [0; 5]).unwrap();
                }
            },
            |_| true,
        );
        // The frame in flight went out. 0x1003 must not be taken for it.
        assert_eq!(sent, [0x1001, 0x1003]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_history_cleared_during_send() {
        let emcy = make_emcy::<8, 4>(0);
        let history = ErrorHistoryObject::new(emcy);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |n| {
                if n == 0 {
                    history.write(0, &[0]).unwrap();
                }
            },
            |_| true,
        );
        assert_eq!(sent, [0x1001, 0x1002]);
        assert_eq!(history.read_u8(0), Ok(0));
    }

    #[test]
    fn test_nested_process_does_nothing() {
        let emcy = make_emcy::<8, 4>(0);
        emcy.raise(0x1001, 0, [0; 5]).unwrap();
        emcy.raise(0x1002, 0, [0; 5]).unwrap();
        let sent = process_interrupted(
            emcy,
            |_| {
                // A second caller while a frame is in flight sends nothing
                assert!(
                    !emcy.process(node_id(), NmtState::Operational, 0, &mut |_| {
                        panic!("frame sent by a nested process call")
                    })
                );
            },
            |_| true,
        );
        assert_eq!(sent, [0x1001, 0x1002]);
        assert_eq!(process(emcy, 0), []);
    }

    #[test]
    fn test_no_emcy_does_nothing() {
        assert_eq!(core::mem::size_of::<NoEmcy>(), 0);
        assert!(
            !NoEmcy.process(node_id(), NmtState::Operational, 0, &mut |_| {
                panic!("frame sent by NoEmcy")
            })
        );
    }

    #[test]
    fn test_emcy_in_static() {
        static STORAGE: EmcyStorage<2, 2> = EmcyStorage::new();
        static EMCY: Emcy<'static> = Emcy::new(&STORAGE, 0);
        static OBJECT: ErrorRegisterObject = ErrorRegisterObject::new(&EMCY);
        EMCY.raise(0x1001, 0, [0; 5]).unwrap();
        assert_eq!(OBJECT.read_u8(0), Ok(0x01));
    }
}
