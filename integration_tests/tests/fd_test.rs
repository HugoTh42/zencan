//! End to end tests of a CAN FD node
//!
//! The node is generated from `device_configs/example4_fd.toml`, which selects
//! `frame_format = "fd"`, and runs on a simulated CAN FD bus.
use integration_tests::{object_dict1, object_dict4, prelude::*};
use serial_test::serial;
use zencan_client::{nmt_master::NmtMaster, EmcyListener};
use zencan_common::{
    can::{AsyncCanReceiver, AsyncCanSender, CanFdMessage, CanFrame, CanId, CanMessage},
    protocol::{emcy_code, error_register, EmcyMessage, NmtCommand, NmtCommandSpecifier, NmtState},
};
use zencan_node::object_dict::ObjectAccess as _;

const FD_NODE_ID: u8 = 3;
const CLASSIC_NODE_ID: u8 = 1;

/// The value written to element `i` of the 64-bit arrays
fn element(i: usize) -> u64 {
    0x0101_0101_0101_0101 * (i as u64 + 1)
}

/// The 64-byte payload carrying `element(0..8)`
fn wide_payload() -> Vec<u8> {
    (0..8).flat_map(|i| element(i).to_le_bytes()).collect()
}

fn fd_node() -> Node<'static, Callbacks<'static>, CanFdMessage, object_dict4::EmcyState> {
    let od = object_dict4::get_od();
    Node::new(
        NodeId::new(FD_NODE_ID).unwrap(),
        Callbacks::default(),
        od.node_mbox(),
        od.node_state(),
        od,
    )
}

#[serial]
#[tokio::test]
async fn test_fd_node_uses_fd_frames() {
    let od = object_dict4::get_od();
    // The generated module exposes the frame type selected in the device config
    let _: Option<object_dict4::Frame> = None::<CanFdMessage>;
    let _: Option<object_dict1::Frame> = None::<zencan_common::can::CanMessage>;

    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |_ctx: TestContext| async move {
        // Expedited upload
        assert_eq!(1234, client.read_u32(0x1018, 1).await.unwrap());
        assert_eq!(12004, client.read_u32(0x1018, 2).await.unwrap());
        // Segmented upload
        assert_eq!(
            "Example 4 FD",
            client.read_visible_string(0x1008, 0).await.unwrap()
        );
        // Segmented download and readback
        let value = 0x1122_3344_5566_7788u64;
        client
            .download(0x2001, 0, &value.to_le_bytes())
            .await
            .unwrap();
        assert_eq!(
            value.to_le_bytes().to_vec(),
            client.upload(0x2001, 0).await.unwrap()
        );

        // Every SDO response was carried in an 8-byte CAN FD frame with bit rate switching
        let mut responses = 0;
        while let Some(frame) = rx.try_recv() {
            if frame.id() == CanId::std(0x580 + FD_NODE_ID as u16) {
                assert_eq!(8, frame.len());
                assert_eq!(8, frame.on_wire_len());
                assert!(frame.brs());
                responses += 1;
            }
        }
        assert!(responses > 0);
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_fd_tpdos() {
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut nmt = NmtMaster::new(bus.new_classic_sender(), bus.new_classic_receiver());
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        for i in 0..8 {
            od.object2000().set(i, element(i)).unwrap();
        }
        od.object2001().set_value(element(0));
        od.object2002().set_value(0xBEEF);

        nmt.nmt_start(0).await.unwrap();
        ctx.wait_for_process(1).await;
        rx.flush();

        // TPDO0: 64 bytes, a full CAN FD frame
        od.object2000().set_event_flag(1).unwrap();
        ctx.wait_for_process(1).await;
        let frame = rx.try_recv().expect("No TPDO0 received");
        assert!(rx.try_recv().is_none());
        assert_eq!(CanId::std(0x180 + FD_NODE_ID as u16), frame.id());
        assert_eq!(64, frame.len());
        assert_eq!(64, frame.on_wire_len());
        assert_eq!(wide_payload().as_slice(), frame.data());

        // TPDO1: 10 bytes, padded to 12 on the wire
        od.object2002().set_event_flag(0).unwrap();
        ctx.wait_for_process(1).await;
        let frame = rx.try_recv().expect("No TPDO1 received");
        assert_eq!(CanId::std(0x280 + FD_NODE_ID as u16), frame.id());
        assert_eq!(10, frame.len());
        assert_eq!(12, frame.on_wire_len());
        let mut expected = element(0).to_le_bytes().to_vec();
        expected.extend_from_slice(&[0xEF, 0xBE, 0, 0]);
        assert_eq!(expected.as_slice(), frame.padded_data());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

#[serial]
#[tokio::test]
async fn test_fd_rpdos() {
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut nmt = NmtMaster::new(bus.new_classic_sender(), bus.new_classic_receiver());
    let mut sender = bus.new_sender();

    let test_task = move |mut ctx: TestContext| async move {
        nmt.nmt_start(0).await.unwrap();
        ctx.wait_for_process(1).await;

        // RPDO0: 64 bytes
        let frame = CanFdMessage::new(CanId::std(0x200 + FD_NODE_ID as u16), &wide_payload());
        sender.send(frame).await.unwrap();
        ctx.wait_for_process(2).await;
        for i in 0..8 {
            assert_eq!(element(i), od.object2100().get(i).unwrap());
        }

        // RPDO1: 10 mapped bytes, received as a 12-byte frame. The padding is ignored.
        let mut data = element(7).to_le_bytes().to_vec();
        data.extend_from_slice(&[0x34, 0x12, 0, 0]);
        let frame = CanFdMessage::new(CanId::std(0x300 + FD_NODE_ID as u16), &data);
        sender.send(frame).await.unwrap();
        ctx.wait_for_process(2).await;
        assert_eq!(element(7), od.object2101().get_value());
        assert_eq!(0x1234, od.object2102().get_value());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// A classic CAN node and a CAN FD node, generated in the same binary, sharing a CAN FD bus
///
/// The classic node models a node with a CAN FD tolerant controller: it only sees the frames which
/// fit in 8 bytes.
#[serial]
#[tokio::test]
async fn test_classic_and_fd_nodes_coexist() {
    let fd_od = object_dict4::get_od();
    let classic_od = object_dict1::get_od();

    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(fd_od.node_mbox());
    bus.add_classic_node(classic_od.node_mbox());

    let mut fd_node = fd_node();
    let mut classic_node = Node::new(
        NodeId::new(CLASSIC_NODE_ID).unwrap(),
        Callbacks::default(),
        classic_od.node_mbox(),
        classic_od.node_state(),
        classic_od,
    );
    let mut fd_client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut classic_client = get_fd_sdo_client(&mut bus, CLASSIC_NODE_ID);
    let mut nmt = NmtMaster::new(bus.new_classic_sender(), bus.new_classic_receiver());
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        // Both nodes answer SDO requests on the same bus
        assert_eq!(12004, fd_client.read_u32(0x1018, 2).await.unwrap());
        assert_eq!(12000, classic_client.read_u32(0x1018, 2).await.unwrap());

        for i in 0..8 {
            fd_od.object2000().set(i, element(i)).unwrap();
        }
        classic_client.write_u32(0x2000, 1, 0xCAFE).await.unwrap();

        nmt.nmt_start(0).await.unwrap();
        ctx.wait_for_process(1).await;
        rx.flush();

        // The FD node sends its 64-byte TPDO0; the classic node sends TPDO1 (0x2000sub1, 4 bytes)
        fd_od.object2000().set_event_flag(1).unwrap();
        classic_od.object2000().set_event_flag(1).unwrap();
        ctx.wait_for_process(1).await;

        let mut fd_tpdo = None;
        let mut classic_tpdo = None;
        while let Some(frame) = rx.try_recv() {
            if frame.id() == CanId::std(0x180 + FD_NODE_ID as u16) {
                fd_tpdo = Some(frame);
            } else if frame.id() == CanId::std(0x200 + CLASSIC_NODE_ID as u16) {
                classic_tpdo = Some(frame);
            }
        }
        assert_eq!(wide_payload().as_slice(), fd_tpdo.unwrap().data());
        assert_eq!(&0xCAFEu32.to_le_bytes(), classic_tpdo.unwrap().data());

        // The classic node keeps working after the 64-byte frame went past it
        assert_eq!(0xCAFE, classic_client.read_u32(0x2000, 1).await.unwrap());
    };

    test_with_background_process(&mut [&mut fd_node, &mut classic_node], &mut bus, test_task).await;
}

/// A CAN FD master may pad every frame, NMT and SYNC included, beyond its significant bytes
#[serial]
#[tokio::test]
async fn test_fd_padded_nmt_and_sync() {
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut sender = bus.new_sender();
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        // Make TPDO1 synchronous, sent on every SYNC
        client.download(0x1801, 2, &[1]).await.unwrap();
        od.object2002().set_value(0xBEEF);

        // NMT Start for all nodes, padded to a 64-byte frame
        let mut nmt_start = [0u8; 64];
        nmt_start[0] = 1;
        sender
            .send(CanFdMessage::new(CanId::std(0), &nmt_start))
            .await
            .unwrap();
        ctx.wait_for_process(2).await;

        // An RPDO is only received in Operational, so this one shows the node was started
        let mut data = element(7).to_le_bytes().to_vec();
        data.extend_from_slice(&[0x34, 0x12, 0, 0]);
        sender
            .send(CanFdMessage::new(
                CanId::std(0x300 + FD_NODE_ID as u16),
                &data,
            ))
            .await
            .unwrap();
        ctx.wait_for_process(2).await;
        assert_eq!(0x1234, od.object2102().get_value());

        // SYNC padded to a 64-byte frame triggers the synchronous TPDO
        rx.flush();
        sender
            .send(CanFdMessage::new(CanId::std(0x80), &[0; 64]))
            .await
            .unwrap();
        ctx.wait_for_process(2).await;
        let tpdo1 = CanId::std(0x280 + FD_NODE_ID as u16);
        let mut tpdos = 0;
        while let Some(frame) = rx.try_recv() {
            if frame.id() == tpdo1 {
                tpdos += 1;
            }
        }
        assert_eq!(1, tpdos);
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// A mapping longer than one CAN FD frame is refused over SDO; one longer than a classic frame is
/// accepted
#[serial]
#[tokio::test]
async fn test_fd_mapping_longer_than_frame_rejected() {
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);

    let test_task = move |_ctx: TestContext| async move {
        const TPDO1_MAPPING: u16 = 0x1A01;
        let too_long = SdoClientError::ServerAbort {
            index: TPDO1_MAPPING,
            sub: 0,
            abort_code: RawAbortCode::Valid(AbortCode::PdoTooLong),
        };

        // Seven 8-byte entries, then 9 bytes of the 16-byte object 0x2003: 65 bytes
        client.write_u8(TPDO1_MAPPING, 0, 0).await.unwrap();
        for sub in 1..8u32 {
            client
                .write_u32(TPDO1_MAPPING, sub as u8, (0x2000 << 16) | (sub << 8) | 64)
                .await
                .unwrap();
        }
        client
            .write_u32(TPDO1_MAPPING, 8, (0x2003 << 16) | 72)
            .await
            .unwrap();
        assert_eq!(
            too_long,
            client.write_u8(TPDO1_MAPPING, 0, 8).await.unwrap_err()
        );
        assert_eq!(0, client.read_u8(TPDO1_MAPPING, 0).await.unwrap());

        // With 8 bytes of 0x2003, the mapping fills the frame exactly
        client
            .write_u32(TPDO1_MAPPING, 8, (0x2003 << 16) | 64)
            .await
            .unwrap();
        client.write_u8(TPDO1_MAPPING, 0, 8).await.unwrap();

        // An entry of an active mapping cannot be written, so it cannot grow past the frame
        assert_eq!(
            SdoClientError::ServerAbort {
                index: TPDO1_MAPPING,
                sub: 8,
                abort_code: RawAbortCode::Valid(AbortCode::UnsupportedAccess),
            },
            client
                .write_u32(TPDO1_MAPPING, 8, (0x2003 << 16) | 72)
                .await
                .unwrap_err()
        );
        assert_eq!(8, client.read_u8(TPDO1_MAPPING, 0).await.unwrap());
        assert_eq!(
            (0x2003 << 16) | 64,
            client.read_u32(TPDO1_MAPPING, 8).await.unwrap()
        );

        // Two 8-byte entries: 16 bytes, more than a classic frame
        client.write_u8(TPDO1_MAPPING, 0, 2).await.unwrap();
        assert_eq!(2, client.read_u8(TPDO1_MAPPING, 0).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// Put the EMCY producer of the FD node back to its initial state, see `emcy_test.rs`
fn reset_emcy() {
    let od = object_dict4::get_od();
    od.object1014()
        .write(0, &(1u32 << 31 | 0x80).to_le_bytes())
        .unwrap();
    od.node_state().emcy().clear_all();
    od.object1003().write(0, &[0]).unwrap();
    od.object1014().reset_object();
    od.object1015().reset_object();
}

/// Resets the EMCY state when created, and when dropped
struct CleanEmcy;

impl CleanEmcy {
    fn new() -> Self {
        reset_emcy();
        Self
    }
}

impl Drop for CleanEmcy {
    fn drop(&mut self) {
        reset_emcy();
    }
}

/// Take the EMCY frames (IDs 0x81..=0xFF) received so far
fn take_emcy(rx: &mut SimBusReceiver<CanFdMessage>) -> Vec<CanFdMessage> {
    let mut frames = Vec::new();
    while let Some(frame) = rx.try_recv() {
        if matches!(frame.id(), CanId::Std(id) if (0x81..=0xFF).contains(&id)) {
            frames.push(frame);
        }
    }
    frames
}

/// EMCY messages are 8 bytes in CiA 301 format on CAN FD too, and the object dictionary of the node
/// exposes the same objects
#[serial]
#[tokio::test]
async fn test_fd_emcy_frames_and_objects() {
    let _clean = CleanEmcy::new();
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = od.node_state().emcy();
        rx.flush();

        let code = emcy_code::TEMPERATURE | 0x01;
        assert_eq!(
            Ok(true),
            emcy.raise(code, error_register::TEMPERATURE, [1, 2, 3, 4, 5])
        );
        ctx.wait_for_process(2).await;

        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(0x80 + FD_NODE_ID as u16), frames[0].id());
        assert_eq!(8, frames[0].len());
        assert_eq!(8, frames[0].on_wire_len());
        assert_eq!(&[0x01, 0x40, 0x09, 1, 2, 3, 4, 5], frames[0].data());

        assert_eq!(0x09, client.read_u8(0x1001, 0).await.unwrap());
        assert_eq!(1, client.read_u8(0x1003, 0).await.unwrap());
        assert_eq!(
            0x4001 | 0x09 << 16 | 1 << 24,
            client.read_u32(0x1003, 1).await.unwrap()
        );
        assert_eq!(
            0x80 + FD_NODE_ID as u32,
            client.read_u32(0x1014, 0).await.unwrap()
        );

        // Clearing: the error reset frame, also 8 bytes
        assert!(emcy.clear(code));
        ctx.wait_for_process(2).await;
        let frames = take_emcy(&mut rx);
        assert_eq!(1, frames.len(), "{:?}", frames);
        assert_eq!(CanId::std(0x80 + FD_NODE_ID as u16), frames[0].id());
        assert_eq!(8, frames[0].len());
        assert_eq!(&[0; 8], frames[0].data());
        assert_eq!(0, client.read_u8(0x1001, 0).await.unwrap());
        assert_eq!(2, client.read_u8(0x1003, 0).await.unwrap());
        assert_eq!(0x0000_0000, client.read_u32(0x1003, 1).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// A classic CAN master on a CAN FD bus receives the EMCY messages of the FD node
#[serial]
#[tokio::test]
async fn test_fd_emcy_received_by_classic_listener() {
    let _clean = CleanEmcy::new();
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut listener = EmcyListener::new(bus.new_classic_receiver());
    let mut other_node = EmcyListener::new(bus.new_classic_receiver()).with_node(FD_NODE_ID + 1);

    let test_task = move |mut ctx: TestContext| async move {
        let emcy = od.node_state().emcy();

        emcy.raise(
            emcy_code::VOLTAGE | 0x02,
            error_register::VOLTAGE,
            [5, 4, 3, 2, 1],
        )
        .unwrap();
        ctx.wait_for_process(2).await;
        assert_eq!(
            EmcyMessage {
                node: FD_NODE_ID,
                error_code: 0x3002,
                error_register: 0x05,
                data: [5, 4, 3, 2, 1],
            },
            tokio::time::timeout(std::time::Duration::from_millis(500), listener.recv())
                .await
                .expect("No EMCY message received")
                .unwrap()
        );

        assert!(emcy.clear(emcy_code::VOLTAGE | 0x02));
        ctx.wait_for_process(2).await;
        let reset = tokio::time::timeout(std::time::Duration::from_millis(500), listener.recv())
            .await
            .expect("No EMCY message received")
            .unwrap();
        assert_eq!(FD_NODE_ID, reset.node);
        assert!(reset.is_error_reset());
        assert_eq!(0, reset.error_register);

        assert!(listener.try_recv().is_none());
        assert!(other_node.try_recv().is_none());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// Pass an NMT command for the FD node to its mailbox
fn store_nmt(cs: NmtCommandSpecifier) {
    let msg: CanMessage = NmtCommand {
        cs,
        node: FD_NODE_ID,
    }
    .into();
    object_dict4::get_od()
        .node_mbox()
        .store_message(msg.try_into().unwrap())
        .unwrap();
}

/// Pass RPDO1 of the FD node, carrying `value` and a u16, to its mailbox
fn store_rpdo1(value: u64) {
    let mut data = value.to_le_bytes().to_vec();
    data.extend_from_slice(&[0, 0]);
    let id = CanId::std(0x300 + FD_NODE_ID as u16);
    object_dict4::get_od()
        .node_mbox()
        .store_message(CanFdMessage::new(id, &data))
        .unwrap();
}

/// An RPDO is only applied if the node is Operational, or about to be, when it is received
#[serial]
#[test]
fn test_rpdo_received_before_start_is_discarded() {
    let _clean = CleanEmcy::new();
    let object = object_dict4::get_od().object2101();
    let mut node = fd_node();
    node.process(0);
    assert_eq!(NmtState::PreOperational, node.nmt_state());
    object.set_value(1);

    // Received in PreOperational, long before the start command
    store_rpdo1(2);
    node.process(1);
    store_nmt(NmtCommandSpecifier::Start);
    assert!(!node.process(2));
    assert_eq!(NmtState::Operational, node.nmt_state());
    assert_eq!(1, object.get_value());

    // Received in Stopped
    store_nmt(NmtCommandSpecifier::Stop);
    node.process(3);
    store_rpdo1(3);
    node.process(4);

    // Received just before the start command, both being processed by the same call
    store_rpdo1(4);
    store_nmt(NmtCommandSpecifier::Start);
    assert!(!node.process(5));
    assert_eq!(1, object.get_value());

    // Received right after the start command, before the node had a chance to process it
    store_nmt(NmtCommandSpecifier::Stop);
    node.process(6);
    store_nmt(NmtCommandSpecifier::Start);
    store_rpdo1(5);
    assert!(node.process(7));
    assert_eq!(5, object.get_value());

    // While Operational, an NMT command for the node or for others does not lose an RPDO
    store_rpdo1(6);
    store_nmt(NmtCommandSpecifier::Start);
    assert!(node.process(8));
    assert_eq!(6, object.get_value());
}

/// A CAN FD RPDO which is too short for its mapping is ignored as a whole
#[serial]
#[test]
fn test_fd_short_rpdo_is_ignored() {
    let _clean = CleanEmcy::new();
    let od = object_dict4::get_od();
    let mut node = fd_node();
    node.process(0);
    store_nmt(NmtCommandSpecifier::Start);
    node.process(1);
    for i in 0..8 {
        od.object2100().set(i, 0).unwrap();
    }

    // 48 of the 64 mapped bytes, which cover the first six objects
    let id = CanId::std(0x200 + FD_NODE_ID as u16);
    od.node_mbox()
        .store_message(CanFdMessage::new(id, &[0x11; 48]))
        .unwrap();
    assert!(!node.process(2));
    for i in 0..8 {
        assert_eq!(0, od.object2100().get(i).unwrap());
    }
    assert!(od.node_state().emcy().is_active(emcy_code::PDO_LENGTH));
}

/// An object which was removed from the mapping of a TPDO does not trigger it any more, and neither
/// does its event when it is mapped again
#[serial]
#[test]
fn test_unmapped_object_does_not_trigger_tpdo() {
    let _clean = CleanEmcy::new();
    let od = object_dict4::get_od();
    let mbox = od.node_mbox();
    let mut node = fd_node();
    node.process(0);
    let take_frames = || std::iter::from_fn(|| mbox.next_transmit_message()).collect::<Vec<_>>();

    // Reduce TPDO0 from 8 objects to the first one
    od.object1a00().write(0, &[0]).unwrap();
    od.object1a00().write(0, &[1]).unwrap();
    store_nmt(NmtCommandSpecifier::Start);
    node.process(1);
    take_frames();

    od.object2000().set_event_flag(8).unwrap();
    node.process(2);
    assert_eq!(Vec::<CanFdMessage>::new(), take_frames());

    od.object2000().set_event_flag(1).unwrap();
    node.process(3);
    let frames = take_frames();
    assert_eq!(1, frames.len());
    assert_eq!(8, frames[0].len());

    // Map all of them again: the event of the time when sub 8 was not mapped is forgotten
    store_nmt(NmtCommandSpecifier::EnterPreOp);
    node.process(4);
    od.object1a00().write(0, &[0]).unwrap();
    od.object1a00().write(0, &[8]).unwrap();
    store_nmt(NmtCommandSpecifier::Start);
    node.process(5);
    node.process(6);
    assert_eq!(Vec::<CanFdMessage>::new(), take_frames());
    od.object2000().set_event_flag(8).unwrap();
    node.process(7);
    assert_eq!(64, take_frames()[0].len());
}

/// Objects which zencan-build refuses in the default mappings are refused at runtime too
#[serial]
#[tokio::test]
async fn test_mapping_of_unsuitable_objects_is_refused() {
    let _clean = CleanEmcy::new();
    let od = object_dict4::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);

    const RPDO0_MAPPING: u16 = 0x1600;
    const TPDO0_MAPPING: u16 = 0x1A00;
    /// Mappable to TPDOs only
    const TPDO_OBJECT: u32 = 0x2001_0040;
    /// Mappable to RPDOs only
    const RPDO_OBJECT: u32 = 0x2101_0040;
    /// The vendor ID, read-only and not mappable
    const VENDOR_ID: u32 = 0x1018_0120;

    let test_task = move |_ctx: TestContext| async move {
        for (mapping, accepted, refused) in [
            (
                RPDO0_MAPPING,
                RPDO_OBJECT,
                [
                    (TPDO_OBJECT, AbortCode::UnnallowedPdo),
                    (VENDOR_ID, AbortCode::UnnallowedPdo),
                    // 4 bytes cannot be written to a u64
                    (0x2101_0020, AbortCode::IncompatibleParameter),
                ],
            ),
            (
                TPDO0_MAPPING,
                TPDO_OBJECT,
                [
                    (RPDO_OBJECT, AbortCode::UnnallowedPdo),
                    (VENDOR_ID, AbortCode::UnnallowedPdo),
                    // Longer than the object
                    (0x2001_0048, AbortCode::IncompatibleParameter),
                ],
            ),
        ] {
            client.write_u8(mapping, 0, 0).await.unwrap();
            client.write_u32(mapping, 1, accepted).await.unwrap();
            for (entry, code) in refused {
                assert_eq!(
                    SdoClientError::ServerAbort {
                        index: mapping,
                        sub: 1,
                        abort_code: RawAbortCode::Valid(code),
                    },
                    client.write_u32(mapping, 1, entry).await.unwrap_err()
                );
            }
            // The entry keeps its value
            assert_eq!(accepted, client.read_u32(mapping, 1).await.unwrap());
        }
        // A TPDO can send the first 4 bytes of a u64
        client
            .write_u32(TPDO0_MAPPING, 1, 0x2001_0020)
            .await
            .unwrap();
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}
