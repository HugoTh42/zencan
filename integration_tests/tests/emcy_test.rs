//! End to end tests of the EMCY producer
//!
//! The node is generated from `device_configs/example5_emcy.toml`: a classic CAN node with room
//! for 4 active errors and a history of 4 records, running on a simulated bus.
//!
//! The generated object dictionary is a process-wide static, and so is the state of its EMCY
//! producer. The tests are `#[serial]`, and each one restores the producer to its initial state,
//! at its start and when it ends, even by panicking.
use std::time::{Duration, Instant};

use integration_tests::{object_dict5, prelude::*};
use serial_test::serial;
use zencan_client::{nmt_master::NmtMaster, EmcyListener};
use zencan_common::{
    can::{AsyncCanReceiver, AsyncCanSender, CanId, CanMessage},
    protocol::{
        emcy_code, error_register, EmcyMessage, LssRequest, LssState, NmtCommand,
        NmtCommandSpecifier, NmtState, LSS_RESP_ID,
    },
};
use zencan_node::{emcy::EmcyError, object_dict::ObjectAccess as _};

const NODE_ID: u8 = 5;
const EMCY_ID: u16 = 0x80 + NODE_ID as u16;

const ERROR_REGISTER: u16 = 0x1001;
const ERROR_HISTORY: u16 = 0x1003;
const EMCY_COB_ID: u16 = 0x1014;
const EMCY_INHIBIT_TIME: u16 = 0x1015;

const COB_ID_NOT_VALID: u32 = 1 << 31;

/// Error codes used by the tests, one per class so that each one is easy to tell apart
const CODE_A: u16 = emcy_code::CURRENT | 0x01;
const CODE_B: u16 = emcy_code::VOLTAGE | 0x01;
const CODE_C: u16 = emcy_code::TEMPERATURE | 0x01;
const CODE_D: u16 = emcy_code::DEVICE_HARDWARE | 0x01;
const CODE_E: u16 = emcy_code::DEVICE_SOFTWARE | 0x01;

type EmcyNode = Node<'static, Callbacks<'static>, CanMessage, object_dict5::EmcyState>;

fn new_node(node_id: NodeId) -> EmcyNode {
    let od = object_dict5::get_od();
    Node::new(
        node_id,
        Callbacks::default(),
        od.node_mbox(),
        od.node_state(),
        od,
    )
}

fn emcy() -> &'static object_dict5::EmcyState {
    object_dict5::get_od().node_state().emcy()
}

/// Put the EMCY producer of the static object dictionary back to its initial state: no active
/// error, nothing waiting for transmission, empty history, default 0x1014 and 0x1015
fn reset_emcy() {
    let od = object_dict5::get_od();
    // Disabling the EMCY drops the messages which are waiting
    od.object1014()
        .write(0, &(COB_ID_NOT_VALID | 0x80).to_le_bytes())
        .unwrap();
    od.node_state().emcy().clear_all();
    od.object1003().write(0, &[0]).unwrap();
    od.object1014().reset_object();
    od.object1015().reset_object();
}

/// Resets the EMCY state when created, and when dropped
struct CleanState;

impl CleanState {
    fn new() -> Self {
        reset_emcy();
        Self
    }
}

impl Drop for CleanState {
    fn drop(&mut self) {
        reset_emcy();
    }
}

fn is_emcy_id(id: CanId) -> bool {
    matches!(id, CanId::Std(id) if (0x81..=0xFF).contains(&id))
}

/// Take the EMCY frames (IDs 0x81..=0xFF) received so far
fn take_emcy(rx: &mut SimBusReceiver) -> Vec<CanMessage> {
    let mut frames = Vec::new();
    while let Some(frame) = rx.try_recv() {
        if is_emcy_id(frame.id()) {
            frames.push(frame);
        }
    }
    frames
}

/// Wait for the next EMCY frame, and note when it was received
async fn next_emcy(rx: &mut SimBusReceiver) -> (Instant, CanMessage) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = rx.recv().await.unwrap();
            if is_emcy_id(frame.id()) {
                return (Instant::now(), frame);
            }
        }
    })
    .await
    .expect("No EMCY frame received")
}

fn history_value(code: u16, register: u8, info0: u8) -> u32 {
    code as u32 | (register as u32) << 16 | (info0 as u32) << 24
}

fn abort(index: u16, sub: u8, abort_code: AbortCode) -> SdoClientError {
    SdoClientError::ServerAbort {
        index,
        sub,
        abort_code: RawAbortCode::Valid(abort_code),
    }
}

#[serial]
#[tokio::test]
async fn test_raise_sends_frame_and_updates_objects() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();
        assert_eq!(0, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
        assert_eq!(0, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        rx.flush();

        let code = emcy_code::TEMPERATURE | 0x01;
        assert_eq!(
            Ok(true),
            emcy.raise(code, error_register::TEMPERATURE, [1, 2, 3, 4, 5])
        );
        // Nothing is sent by `raise` itself
        assert!(take_emcy(&mut rx).is_empty());
        ctx.wait_for_process(2).await;

        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(EMCY_ID), frames[0].id());
        assert_eq!(8, frames[0].data().len());
        assert_eq!(&[0x01, 0x40, 0x09, 1, 2, 3, 4, 5], frames[0].data());

        assert_eq!(0x09, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
        assert_eq!(1, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        assert_eq!(
            0x4001 | 0x09 << 16 | 1 << 24,
            client.read_u32(ERROR_HISTORY, 1).await.unwrap()
        );
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_raise_twice_and_register_is_or_of_active_errors() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();
        rx.flush();

        assert_eq!(
            Ok(true),
            emcy.raise(CODE_A, error_register::CURRENT, [0; 5])
        );
        ctx.wait_for_process(2).await;
        assert_eq!(1, take_emcy(&mut rx).len());

        // The same code again: no second frame, and nothing changes
        assert_eq!(
            Ok(false),
            emcy.raise(CODE_A, error_register::VOLTAGE, [9; 5])
        );
        ctx.wait_for_process(2).await;
        assert!(take_emcy(&mut rx).is_empty());
        assert_eq!(0x03, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
        assert_eq!(1, client.read_u8(ERROR_HISTORY, 0).await.unwrap());

        // Another code: the register is the OR of both, plus the generic bit
        assert_eq!(
            Ok(true),
            emcy.raise(CODE_B, error_register::VOLTAGE, [7; 5])
        );
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(&[0x01, 0x30, 0x07, 7, 7, 7, 7, 7], frames[0].data());
        assert_eq!(0x07, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
        assert_eq!(0x07, emcy.error_register());
        assert!(emcy.is_active(CODE_A));
        assert!(emcy.is_active(CODE_B));
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_clear_sends_reset_frame_with_remaining_register() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();
        emcy.raise(CODE_A, error_register::CURRENT, [0; 5]).unwrap();
        emcy.raise(CODE_B, error_register::VOLTAGE, [0; 5]).unwrap();
        ctx.wait_for_process(2).await;
        assert_eq!(2, take_emcy(&mut rx).len());

        // Clear one of two: code 0 and the register of the remaining one
        assert!(emcy.clear(CODE_A));
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(EMCY_ID), frames[0].id());
        assert_eq!(&[0, 0, 0x05, 0, 0, 0, 0, 0], frames[0].data());
        assert_eq!(0x05, client.read_u8(ERROR_REGISTER, 0).await.unwrap());

        // Clear an inactive code: nothing, not even for the one just cleared
        assert!(!emcy.clear(CODE_A));
        assert!(!emcy.clear(CODE_C));
        ctx.wait_for_process(2).await;
        assert!(take_emcy(&mut rx).is_empty());

        // Clear the last one: code 0, register 0
        assert!(emcy.clear(CODE_B));
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(&[0; 8], frames[0].data());
        assert_eq!(0, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_invalid_code_and_too_many_active_errors() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();
        rx.flush();

        // Class 0x00 is "no error"
        assert_eq!(Err(EmcyError::InvalidCode), emcy.raise(0x0000, 0, [0; 5]));
        assert_eq!(Err(EmcyError::InvalidCode), emcy.raise(0x0042, 0, [0; 5]));
        assert_eq!(Err(EmcyError::InvalidCode), emcy.raise(0x00FF, 0, [0; 5]));
        ctx.wait_for_process(2).await;
        assert!(take_emcy(&mut rx).is_empty());
        assert_eq!(0, emcy.error_register());

        // 4 slots
        for code in [CODE_A, CODE_B, CODE_C, CODE_D] {
            assert_eq!(Ok(true), emcy.raise(code, 0, [0; 5]));
        }
        ctx.wait_for_process(2).await;
        assert_eq!(4, take_emcy(&mut rx).len());

        assert_eq!(
            Err(EmcyError::TooManyActiveErrors),
            emcy.raise(CODE_E, error_register::DEVICE_PROFILE, [0; 5])
        );
        ctx.wait_for_process(2).await;
        assert!(take_emcy(&mut rx).is_empty());
        assert!(!emcy.is_active(CODE_E));
        // The rejected error did not reach the register
        assert_eq!(0x01, emcy.error_register());

        // A slot is free again after a clear
        assert!(emcy.clear(CODE_D));
        assert_eq!(Ok(true), emcy.raise(CODE_E, 0, [0; 5]));
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_error_history() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();

        // Empty history: the slots exist but hold nothing
        assert_eq!(0, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        for sub in 1..=4 {
            assert_eq!(
                abort(ERROR_HISTORY, sub, AbortCode::NoData),
                client.read_u32(ERROR_HISTORY, sub).await.unwrap_err()
            );
        }
        // Beyond the depth
        assert_eq!(
            abort(ERROR_HISTORY, 5, AbortCode::NoSuchSubIndex),
            client.read_u32(ERROR_HISTORY, 5).await.unwrap_err()
        );

        // One record at a time, so that none is lost from the transmit queue
        emcy.raise(CODE_A, error_register::CURRENT, [0xA1; 5])
            .unwrap();
        ctx.wait_for_process(2).await;
        emcy.raise(CODE_B, error_register::VOLTAGE, [0xB1; 5])
            .unwrap();
        ctx.wait_for_process(2).await;
        emcy.raise(CODE_C, error_register::TEMPERATURE, [0xC1; 5])
            .unwrap();
        ctx.wait_for_process(2).await;

        // Sub 1 is the most recent
        assert_eq!(3, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        assert_eq!(
            history_value(CODE_C, 0x0F, 0xC1),
            client.read_u32(ERROR_HISTORY, 1).await.unwrap()
        );
        assert_eq!(
            history_value(CODE_B, 0x07, 0xB1),
            client.read_u32(ERROR_HISTORY, 2).await.unwrap()
        );
        assert_eq!(
            history_value(CODE_A, 0x03, 0xA1),
            client.read_u32(ERROR_HISTORY, 3).await.unwrap()
        );
        // The 4th slot is still empty
        assert_eq!(
            abort(ERROR_HISTORY, 4, AbortCode::NoData),
            client.read_u32(ERROR_HISTORY, 4).await.unwrap_err()
        );

        // The reset records are part of the history; with the 5th record the oldest is dropped
        assert!(emcy.clear(CODE_A));
        ctx.wait_for_process(2).await;
        assert_eq!(4, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        emcy.raise(CODE_D, error_register::DEVICE_PROFILE, [0xD1; 5])
            .unwrap();
        ctx.wait_for_process(2).await;

        assert_eq!(4, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        assert_eq!(
            history_value(CODE_D, 0x2D, 0xD1),
            client.read_u32(ERROR_HISTORY, 1).await.unwrap()
        );
        assert_eq!(
            history_value(0, 0x0D, 0),
            client.read_u32(ERROR_HISTORY, 2).await.unwrap()
        );
        assert_eq!(
            history_value(CODE_C, 0x0F, 0xC1),
            client.read_u32(ERROR_HISTORY, 3).await.unwrap()
        );
        assert_eq!(
            history_value(CODE_B, 0x07, 0xB1),
            client.read_u32(ERROR_HISTORY, 4).await.unwrap()
        );
        assert_eq!(
            abort(ERROR_HISTORY, 5, AbortCode::NoSuchSubIndex),
            client.read_u32(ERROR_HISTORY, 5).await.unwrap_err()
        );

        // Only 0 can be written to sub 0, and the other subs are read only
        assert_eq!(
            abort(ERROR_HISTORY, 0, AbortCode::InvalidValue),
            client.write_u8(ERROR_HISTORY, 0, 1).await.unwrap_err()
        );
        assert_eq!(4, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        assert_eq!(
            abort(ERROR_HISTORY, 1, AbortCode::ReadOnly),
            client.write_u32(ERROR_HISTORY, 1, 0).await.unwrap_err()
        );

        // Writing 0 clears the history, not the active errors
        client.write_u8(ERROR_HISTORY, 0, 0).await.unwrap();
        assert_eq!(0, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        assert_eq!(
            abort(ERROR_HISTORY, 1, AbortCode::NoData),
            client.read_u32(ERROR_HISTORY, 1).await.unwrap_err()
        );
        assert!(emcy.is_active(CODE_B));
        assert_eq!(0x2D, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_nothing_is_sent_while_stopped() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut nmt = NmtMaster::new(bus.new_sender(), bus.new_receiver());
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();

        nmt.nmt_stop(NODE_ID).await.unwrap();
        ctx.wait_for_process(2).await;
        rx.flush();

        // Stopped: the error is kept, and not sent
        emcy.raise(CODE_A, error_register::CURRENT, [1; 5]).unwrap();
        ctx.wait_for_process(5).await;
        assert!(take_emcy(&mut rx).is_empty());

        // Back to PreOperational: exactly one frame
        nmt.nmt_enter_preop(NODE_ID).await.unwrap();
        ctx.wait_for_process(5).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(&[0x01, 0x20, 0x03, 1, 1, 1, 1, 1], frames[0].data());
        ctx.wait_for_process(3).await;
        assert!(take_emcy(&mut rx).is_empty());

        // The same, until the node is Operational
        nmt.nmt_stop(NODE_ID).await.unwrap();
        ctx.wait_for_process(2).await;
        emcy.raise(CODE_B, error_register::VOLTAGE, [2; 5]).unwrap();
        ctx.wait_for_process(5).await;
        assert!(take_emcy(&mut rx).is_empty());
        nmt.nmt_start(NODE_ID).await.unwrap();
        ctx.wait_for_process(5).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(&[0x01, 0x30, 0x07, 2, 2, 2, 2, 2], frames[0].data());

        // Operational: sent right away
        assert!(emcy.clear(CODE_B));
        ctx.wait_for_process(2).await;
        assert_eq!(1, take_emcy(&mut rx).len());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_nothing_is_sent_without_node_id() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::Unconfigured);
    let mut nmt = NmtMaster::new(bus.new_sender(), bus.new_receiver());
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();
        emcy.raise(CODE_A, error_register::CURRENT, [0; 5]).unwrap();
        // Even when it is started
        nmt.nmt_start(0).await.unwrap();
        ctx.wait_for_process(5).await;
        assert!(take_emcy(&mut rx).is_empty());
        assert!(emcy.is_active(CODE_A));
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_emcy_cob_id_object() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();

        // Default: valid, 0x80 + node ID
        assert_eq!(
            EMCY_ID as u32,
            client.read_u32(EMCY_COB_ID, 0).await.unwrap()
        );

        // Disabled: nothing is sent
        client
            .write_u32(EMCY_COB_ID, 0, COB_ID_NOT_VALID | EMCY_ID as u32)
            .await
            .unwrap();
        assert_eq!(
            COB_ID_NOT_VALID | EMCY_ID as u32,
            client.read_u32(EMCY_COB_ID, 0).await.unwrap()
        );
        rx.flush();
        emcy.raise(CODE_A, error_register::CURRENT, [0; 5]).unwrap();
        ctx.wait_for_process(5).await;
        assert!(take_emcy(&mut rx).is_empty());

        // Enabled again: what was raised meanwhile is not sent
        client
            .write_u32(EMCY_COB_ID, 0, EMCY_ID as u32)
            .await
            .unwrap();
        ctx.wait_for_process(5).await;
        assert!(take_emcy(&mut rx).is_empty());
        // New errors are
        emcy.raise(CODE_B, error_register::VOLTAGE, [0; 5]).unwrap();
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(EMCY_ID), frames[0].id());
        assert_eq!(&[0x01, 0x30, 0x07, 0, 0, 0, 0, 0], frames[0].data());
        // The error raised while disabled is in the history
        assert_eq!(2, client.read_u8(ERROR_HISTORY, 0).await.unwrap());

        // The CAN-ID cannot change while the EMCY is valid
        assert_eq!(
            abort(EMCY_COB_ID, 0, AbortCode::InvalidValue),
            client.write_u32(EMCY_COB_ID, 0, 0x90).await.unwrap_err()
        );
        assert_eq!(
            EMCY_ID as u32,
            client.read_u32(EMCY_COB_ID, 0).await.unwrap()
        );

        // Only the CAN-ID and bit 31 can be set: 11 bit IDs only. The CAN-IDs of other services
        // (here the node's heartbeat and SDO server, and NMT) are refused, valid or not.
        for value in [
            0x705,
            0x605,
            COB_ID_NOT_VALID | 0x705,
            COB_ID_NOT_VALID,
            EMCY_ID as u32 | 1 << 11,
            EMCY_ID as u32 | 1 << 29,
            EMCY_ID as u32 | 1 << 30,
            EMCY_ID as u32 | COB_ID_NOT_VALID | 1 << 11,
            EMCY_ID as u32 | COB_ID_NOT_VALID | 1 << 30,
            0x1FFF_FF85,
        ] {
            assert_eq!(
                abort(EMCY_COB_ID, 0, AbortCode::InvalidValue),
                client.write_u32(EMCY_COB_ID, 0, value).await.unwrap_err(),
                "value {:#X}",
                value
            );
        }
        // Wrong lengths
        assert_eq!(
            abort(EMCY_COB_ID, 0, AbortCode::DataTypeMismatchLengthLow),
            client
                .download(EMCY_COB_ID, 0, &[0x85, 0])
                .await
                .unwrap_err()
        );
        assert_eq!(
            abort(EMCY_COB_ID, 0, AbortCode::DataTypeMismatchLengthHigh),
            client
                .download(EMCY_COB_ID, 0, &[0x85, 0, 0, 0, 0])
                .await
                .unwrap_err()
        );
        // None of it changed anything
        assert_eq!(
            EMCY_ID as u32,
            client.read_u32(EMCY_COB_ID, 0).await.unwrap()
        );

        // Disable, change the ID, enable: the frames go to the new ID
        client
            .write_u32(EMCY_COB_ID, 0, COB_ID_NOT_VALID | EMCY_ID as u32)
            .await
            .unwrap();
        client.write_u32(EMCY_COB_ID, 0, 0x90).await.unwrap();
        assert_eq!(0x90, client.read_u32(EMCY_COB_ID, 0).await.unwrap());
        rx.flush();
        emcy.raise(CODE_C, error_register::TEMPERATURE, [3; 5])
            .unwrap();
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(0x90), frames[0].id());
        assert_eq!(&[0x01, 0x40, 0x0F, 3, 3, 3, 3, 3], frames[0].data());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_inhibit_time() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();

        // Default from the device config
        assert_eq!(0, client.read_u16(EMCY_INHIBIT_TIME, 0).await.unwrap());
        // 50 ms, in multiples of 100 us
        client.write_u16(EMCY_INHIBIT_TIME, 0, 500).await.unwrap();
        assert_eq!(500, client.read_u16(EMCY_INHIBIT_TIME, 0).await.unwrap());

        rx.flush();
        emcy.raise(CODE_A, error_register::CURRENT, [0; 5]).unwrap();
        emcy.raise(CODE_B, error_register::VOLTAGE, [0; 5]).unwrap();
        ctx.wait_for_process(1).await;

        // Both are sent, in order, at least the inhibit time apart. The bound leaves a margin for
        // the granularity of the clocks.
        let (first_time, first) = next_emcy(&mut rx).await;
        let (second_time, second) = next_emcy(&mut rx).await;
        assert_eq!(&[0x01, 0x20, 0x03], &first.data()[..3]);
        assert_eq!(&[0x01, 0x30, 0x07], &second.data()[..3]);
        let gap = second_time.duration_since(first_time);
        assert!(
            gap >= Duration::from_millis(30),
            "EMCY frames only {:?} apart",
            gap
        );
        // And nothing else
        ctx.wait_for_process(3).await;
        assert!(take_emcy(&mut rx).is_empty());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_reset_communication_restores_cob_id_and_inhibit_time() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut client = get_sdo_client(&mut bus, NODE_ID);
    let mut nmt = NmtMaster::new(bus.new_sender(), bus.new_receiver());
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();

        // Change both, with the EMCY disabled and on another ID
        client.write_u16(EMCY_INHIBIT_TIME, 0, 500).await.unwrap();
        client
            .write_u32(EMCY_COB_ID, 0, COB_ID_NOT_VALID | 0x90)
            .await
            .unwrap();
        rx.flush();
        emcy.raise(CODE_A, error_register::CURRENT, [0xA1; 5])
            .unwrap();
        ctx.wait_for_process(2).await;
        assert!(take_emcy(&mut rx).is_empty());

        nmt.nmt_reset_comms(NODE_ID).await.unwrap();
        ctx.wait_for_process(5).await;

        // Back to the defaults
        assert_eq!(
            EMCY_ID as u32,
            client.read_u32(EMCY_COB_ID, 0).await.unwrap()
        );
        assert_eq!(0, client.read_u16(EMCY_INHIBIT_TIME, 0).await.unwrap());
        // The errors and the history are not touched
        assert!(emcy.is_active(CODE_A));
        assert_eq!(0x03, client.read_u8(ERROR_REGISTER, 0).await.unwrap());
        assert_eq!(1, client.read_u8(ERROR_HISTORY, 0).await.unwrap());
        assert_eq!(
            history_value(CODE_A, 0x03, 0xA1),
            client.read_u32(ERROR_HISTORY, 1).await.unwrap()
        );
        // The reset itself sent nothing, and the producer works again, on the default ID
        assert!(take_emcy(&mut rx).is_empty());
        emcy.raise(CODE_B, error_register::VOLTAGE, [0; 5]).unwrap();
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(EMCY_ID), frames[0].id());
        assert_eq!(&[0x01, 0x30, 0x07, 0, 0, 0, 0, 0], frames[0].data());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_emcy_listener() {
    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    let mut all = EmcyListener::new(bus.new_receiver());
    let mut this_node = EmcyListener::new(bus.new_receiver()).with_node(NODE_ID);
    let mut other_node = EmcyListener::new(bus.new_receiver()).with_node(NODE_ID + 1);
    let mut sender = bus.new_sender();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = emcy();

        emcy.raise(CODE_A, error_register::CURRENT, [1, 2, 3, 4, 5])
            .unwrap();
        ctx.wait_for_process(2).await;
        let raised = EmcyMessage {
            node: NODE_ID,
            error_code: CODE_A,
            error_register: 0x03,
            data: [1, 2, 3, 4, 5],
        };
        assert_eq!(raised, recv(&mut all).await);
        assert_eq!(raised, recv(&mut this_node).await);

        // A message from another node, which is not simulated: it is injected on the bus
        let foreign = EmcyMessage {
            node: NODE_ID + 2,
            error_code: emcy_code::GENERIC,
            error_register: 0x01,
            data: [0; 5],
        };
        sender.send(foreign.into()).await.unwrap();
        assert_eq!(foreign, recv(&mut all).await);

        emcy.clear(CODE_A);
        ctx.wait_for_process(2).await;
        let cleared = recv(&mut all).await;
        assert_eq!(NODE_ID, cleared.node);
        assert!(cleared.is_error_reset());
        assert_eq!(0, cleared.error_register);
        // The listener of the node skipped the message of the other one
        let cleared = recv(&mut this_node).await;
        assert_eq!(NODE_ID, cleared.node);
        assert!(cleared.is_error_reset());
        assert!(this_node.try_recv().is_none());

        // A listener for a node which sent nothing hears nothing, and the others' frames are skipped
        assert!(other_node.try_recv().is_none());
        assert!(all.try_recv().is_none());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

async fn recv(listener: &mut EmcyListener<SimBusReceiver>) -> EmcyMessage {
    tokio::time::timeout(Duration::from_secs(5), listener.recv())
        .await
        .expect("No EMCY message received")
        .unwrap()
}

/// Take the frames waiting in the mailbox of the node, as a CAN driver would
fn take_frames() -> Vec<CanMessage> {
    let mbox = object_dict5::get_od().node_mbox();
    std::iter::from_fn(|| mbox.next_transmit_message()).collect()
}

/// EMCY messages leave the node in the order of the events, also when the driver takes some of them
/// while others are being queued
///
/// Otherwise the last message received could be an error reset while an error is active.
#[serial]
#[test]
fn test_messages_leave_in_order_of_events() {
    let _clean = CleanState::new();
    let mbox = object_dict5::get_od().node_mbox();
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    node.process(0);
    take_frames();

    emcy().raise(CODE_A, 0, [0; 5]).unwrap();
    emcy().clear(CODE_A);
    node.process(1);
    // The driver takes one frame, which leaves a free slot before the one which waits
    let mut frames = vec![mbox.next_transmit_message().unwrap()];
    emcy().raise(CODE_B, 0, [0; 5]).unwrap();
    node.process(2);
    frames.extend(take_frames());

    let codes: Vec<u16> = frames
        .iter()
        .map(|frame| EmcyMessage::try_from(*frame).unwrap().error_code)
        .collect();
    assert_eq!(vec![CODE_A, emcy_code::NO_ERROR, CODE_B], codes);
}

/// An LSS request received while the transmit queue is full is answered once there is room
#[serial]
#[test]
fn test_lss_response_survives_emcy_burst() {
    let _clean = CleanState::new();
    let mbox = object_dict5::get_od().node_mbox();
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    node.process(0);
    let configure = LssRequest::SwitchModeGlobal {
        mode: LssState::Configuring as u8,
    };
    mbox.store_message(configure.into()).unwrap();
    node.process(1);
    take_frames();

    for code in [CODE_A, CODE_B, CODE_C, CODE_D] {
        emcy().raise(code, 0, [0; 5]).unwrap();
    }
    node.process(2);
    mbox.store_message(LssRequest::InquireNodeId.into())
        .unwrap();
    node.process(3);
    let emcy_id = CanId::std(EMCY_ID);
    assert_eq!(emcy_id, mbox.next_transmit_message().unwrap().id());
    node.process(4);
    let ids: Vec<CanId> = take_frames().iter().map(|frame| frame.id()).collect();
    assert_eq!(vec![emcy_id, emcy_id, emcy_id, LSS_RESP_ID], ids);
}

/// An RPDO which is too short is ignored and reported, until it is received with enough data
#[serial]
#[test]
fn test_short_rpdo_raises_pdo_length_error() {
    const RPDO_ID: CanId = CanId::std(0x200 + NODE_ID as u16);

    let _clean = CleanState::new();
    let od = object_dict5::get_od();
    let mbox = od.node_mbox();
    let mut node = new_node(NodeId::new(NODE_ID).unwrap());
    node.process(0);
    let start = NmtCommand {
        cs: NmtCommandSpecifier::Start,
        node: NODE_ID,
    };
    mbox.store_message(start.into()).unwrap();
    node.process(1);
    assert_eq!(NmtState::Operational, node.nmt_state());
    od.object2001().set_value(0x1234);
    take_frames();

    // 3 bytes instead of 4, twice: nothing is written, and the error is reported once
    for now in [2, 4] {
        mbox.store_message(CanMessage::new(RPDO_ID, &[1, 2, 3]))
            .unwrap();
        assert!(!node.process(now));
        node.process(now + 1);
        assert_eq!(0x1234, od.object2001().get_value());
    }
    let register = error_register::GENERIC | error_register::COMMUNICATION;
    let frames = take_frames();
    assert_eq!(1, frames.len());
    assert_eq!(
        EmcyMessage {
            node: NODE_ID,
            error_code: emcy_code::PDO_LENGTH,
            error_register: register,
            data: [0, 3, 0, 0, 0],
        },
        EmcyMessage::try_from(frames[0]).unwrap()
    );
    assert!(emcy().is_active(emcy_code::PDO_LENGTH));

    // Enough data: the RPDO is applied, and the error is cleared
    mbox.store_message(CanMessage::new(RPDO_ID, &[1, 2, 3, 4]))
        .unwrap();
    assert!(node.process(6));
    assert_eq!(0x0403_0201, od.object2001().get_value());
    assert!(!emcy().is_active(emcy_code::PDO_LENGTH));
    node.process(7);
    let frames = take_frames();
    assert_eq!(1, frames.len());
    assert!(EmcyMessage::try_from(frames[0]).unwrap().is_error_reset());
}
