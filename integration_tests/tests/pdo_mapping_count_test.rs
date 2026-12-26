//! End to end tests of the number of mapping entries per PDO
//!
//! The number of entries comes from `max_mappings` in the `[pdos]` section of the device config.
//! These tests drive nodes with 64 entries (`example6_fd_mappings.toml`, CAN FD), 2 entries
//! (`example7_few_mappings.toml`, classic CAN) and the default 8 entries (`example1.toml`) over
//! the simulated bus, with SDO transfers and raw PDO frames only.
use std::time::Duration;

use integration_tests::{object_dict1, object_dict6, object_dict7, prelude::*};
use serial_test::serial;
use tokio::time::timeout;
use zencan_client::{nmt_master::NmtMaster, SdoClient};
use zencan_common::can::{
    AsyncCanReceiver, AsyncCanSender, CanFdMessage, CanFrame, CanId, CanMessage, ClassicAdapter,
};

const FD_NODE_ID: u8 = 6;
const CLASSIC_NODE_ID: u8 = 7;
const DEFAULT_NODE_ID: u8 = 1;

const TPDO_COMM: u16 = 0x1800;
const TPDO_MAPPING: u16 = 0x1A00;
const RPDO_MAPPING: u16 = 0x1600;

/// How long to wait for a frame which must arrive. Failing the test takes this long at most.
const FRAME_TIMEOUT: Duration = Duration::from_millis(500);

/// The value the tests give to the byte at 0-based position `i` of a PDO
fn byte(i: usize) -> u8 {
    (i as u8).wrapping_mul(3).wrapping_add(1)
}

/// A mapping entry for `bits` bits of 0x`index`sub`sub`
fn entry(index: u16, sub: u8, bits: u8) -> u32 {
    ((index as u32) << 16) | ((sub as u32) << 8) | bits as u32
}

fn abort(index: u16, sub: u8, code: AbortCode) -> SdoClientError {
    SdoClientError::ServerAbort {
        index,
        sub,
        abort_code: RawAbortCode::Valid(code),
    }
}

/// Wait for the next frame with `id`, failing the test if none arrives in time
async fn recv_id<F: CanFrame, R: AsyncCanReceiver<F>>(rx: &mut R, id: CanId) -> F {
    timeout(FRAME_TIMEOUT, async {
        loop {
            let frame = rx.recv().await.expect("Receiver closed");
            if frame.id() == id {
                return frame;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("No frame with {id:?} received"))
}

/// Write a mapping: clear the count, write the entries, then set the count
async fn write_mapping<S, R>(client: &mut SdoClient<S, R>, mapping: u16, entries: &[u32])
where
    S: AsyncCanSender,
    R: AsyncCanReceiver,
{
    client.write_u8(mapping, 0, 0).await.unwrap();
    for (i, e) in entries.iter().enumerate() {
        client.write_u32(mapping, i as u8 + 1, *e).await.unwrap();
    }
    client
        .write_u8(mapping, 0, entries.len() as u8)
        .await
        .unwrap();
    assert_eq!(
        entries.len() as u8,
        client.read_u8(mapping, 0).await.unwrap()
    );
}

/// Make TPDO0 sent on every SYNC, so that the tests control when it is sent
async fn tpdo0_on_sync<S, R>(client: &mut SdoClient<S, R>)
where
    S: AsyncCanSender,
    R: AsyncCanReceiver,
{
    client.write_u8(TPDO_COMM, 2, 1).await.unwrap();
}

/// Change the NMT state of all nodes, and wait until the node has processed it
///
/// The PDO configuration can only be changed in Pre-operational, and PDOs are only active in
/// Operational.
async fn set_nmt<S, R>(nmt: &mut NmtMaster<S, R>, ctx: &mut TestContext, operational: bool)
where
    S: AsyncCanSender,
    R: AsyncCanReceiver,
{
    if operational {
        nmt.nmt_start(0).await.unwrap();
    } else {
        nmt.nmt_enter_preop(0).await.unwrap();
    }
    ctx.wait_for_process(2).await;
}

fn fd_node() -> Node<'static, Callbacks<'static>, CanFdMessage, object_dict6::EmcyState, 64> {
    let od = object_dict6::get_od();
    Node::new(
        NodeId::new(FD_NODE_ID).unwrap(),
        Callbacks::default(),
        od.node_mbox(),
        od.node_state(),
        od,
    )
}

fn classic_node() -> Node<'static, Callbacks<'static>, CanMessage, zencan_node::emcy::NoEmcy, 2> {
    let od = object_dict7::get_od();
    Node::new(
        NodeId::new(CLASSIC_NODE_ID).unwrap(),
        Callbacks::default(),
        od.node_mbox(),
        od.node_state(),
        od,
    )
}

/// Configure TPDO0 of the CAN FD node with `count` one-byte entries, and check the frame sent
async fn check_fd_tpdo(
    ctx: &mut TestContext,
    nmt: &mut NmtMaster<
        ClassicAdapter<SimBusSender<'_, CanFdMessage>>,
        ClassicAdapter<SimBusReceiver<CanFdMessage>>,
    >,
    client: &mut FdSdoClient<'_>,
    sender: &mut SimBusSender<'_, CanFdMessage>,
    rx: &mut SimBusReceiver<CanFdMessage>,
    count: usize,
) {
    let entries: Vec<u32> = (0..count).map(|i| entry(0x2000, i as u8 + 1, 8)).collect();
    set_nmt(nmt, ctx, false).await;
    write_mapping(client, TPDO_MAPPING, &entries).await;
    for i in 0..count {
        client.write_u8(0x2000, i as u8 + 1, byte(i)).await.unwrap();
    }
    set_nmt(nmt, ctx, true).await;

    rx.flush();
    sender
        .send(CanFdMessage::new(CanId::std(0x80), &[]))
        .await
        .unwrap();
    let frame = recv_id(rx, CanId::std(0x180 + FD_NODE_ID as u16)).await;
    let expected: Vec<u8> = (0..count).map(byte).collect();
    assert_eq!(count, frame.len());
    assert_eq!(expected.as_slice(), frame.data());
}

/// A TPDO of 64 one-byte entries fills a CAN FD frame, as does one of 12 entries in 12 bytes
#[serial]
#[tokio::test]
async fn test_fd_tpdo_with_many_mappings() {
    let od = object_dict6::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut nmt = NmtMaster::new(bus.new_classic_sender(), bus.new_classic_receiver());
    let mut sender = bus.new_sender();
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        tpdo0_on_sync(&mut client).await;

        // The device config maps 64 entries
        assert_eq!(64, client.read_u8(TPDO_MAPPING, 0).await.unwrap());

        for count in [64, 12, 9, 8] {
            check_fd_tpdo(&mut ctx, &mut nmt, &mut client, &mut sender, &mut rx, count).await;
        }
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// An RPDO of 64 one-byte entries writes all 64 objects, and so does one of 12 entries
#[serial]
#[tokio::test]
async fn test_fd_rpdo_with_many_mappings() {
    let od = object_dict6::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut nmt = NmtMaster::new(bus.new_classic_sender(), bus.new_classic_receiver());
    let mut sender = bus.new_sender();

    let test_task = move |mut ctx: TestContext| async move {
        assert_eq!(64, client.read_u8(RPDO_MAPPING, 0).await.unwrap());

        for count in [64usize, 12] {
            set_nmt(&mut nmt, &mut ctx, false).await;
            let entries: Vec<u32> = (0..count).map(|i| entry(0x2100, i as u8 + 1, 8)).collect();
            write_mapping(&mut client, RPDO_MAPPING, &entries).await;
            set_nmt(&mut nmt, &mut ctx, true).await;

            // Different data for each count, so that a stale value from the previous round shows
            let payload: Vec<u8> = (0..count).map(|i| byte(i + count)).collect();
            sender
                .send(CanFdMessage::new(
                    CanId::std(0x200 + FD_NODE_ID as u16),
                    &payload,
                ))
                .await
                .unwrap();
            ctx.wait_for_process(2).await;
            for (i, expected) in payload.iter().enumerate() {
                assert_eq!(
                    *expected,
                    client.read_u8(0x2100, i as u8 + 1).await.unwrap(),
                    "count {count}, byte {i}"
                );
            }
        }

        // The entries past the 12 mapped ones keep the value of the 64-entry round
        assert_eq!(byte(12 + 64), client.read_u8(0x2100, 13).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// The mapping objects of a 64-entry node have sub objects 0 to 64
#[serial]
#[tokio::test]
async fn test_fd_mapping_sub_index_limit() {
    let od = object_dict6::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);

    let test_task = move |_ctx: TestContext| async move {
        for (mapping, object) in [(TPDO_MAPPING, 0x2000), (RPDO_MAPPING, 0x2100)] {
            // Sub 64 exists
            client.write_u8(mapping, 0, 0).await.unwrap();
            client.read_u32(mapping, 64).await.unwrap();
            client
                .write_u32(mapping, 64, entry(object, 1, 8))
                .await
                .unwrap();

            // Sub 65 does not
            assert_eq!(
                abort(mapping, 65, AbortCode::NoSuchSubIndex),
                client.read_u32(mapping, 65).await.unwrap_err()
            );
            assert_eq!(
                abort(mapping, 65, AbortCode::NoSuchSubIndex),
                client
                    .write_u32(mapping, 65, entry(object, 1, 8))
                    .await
                    .unwrap_err()
            );
        }

        // A count of 65 is above the maximum
        assert_eq!(
            abort(TPDO_MAPPING, 0, AbortCode::PdoTooLong),
            client.write_u8(TPDO_MAPPING, 0, 65).await.unwrap_err()
        );
        assert_eq!(0, client.read_u8(TPDO_MAPPING, 0).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// 64 entries which together are longer than a CAN FD frame are refused, and the entries which
/// fit can then be activated
#[serial]
#[tokio::test]
async fn test_fd_mapping_longer_than_frame_rejected() {
    let od = object_dict6::get_od();
    let mut bus = SimBus::<CanFdMessage>::new();
    bus.add_node(od.node_mbox());
    let mut node = fd_node();
    let mut client = get_fd_sdo_client(&mut bus, FD_NODE_ID);
    let mut nmt = NmtMaster::new(bus.new_classic_sender(), bus.new_classic_receiver());
    let mut sender = bus.new_sender();
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        tpdo0_on_sync(&mut client).await;

        // 63 one-byte entries fit
        let mut entries: Vec<u32> = (0..63).map(|i| entry(0x2000, i as u8 + 1, 8)).collect();
        write_mapping(&mut client, TPDO_MAPPING, &entries).await;

        // An entry cannot be added while the mapping is active
        assert_eq!(
            abort(TPDO_MAPPING, 64, AbortCode::UnsupportedAccess),
            client
                .write_u32(TPDO_MAPPING, 64, entry(0x2001, 0, 16))
                .await
                .unwrap_err()
        );

        // The 64th entry is the 16-bit object 0x2001: 65 bytes in total
        client.write_u8(TPDO_MAPPING, 0, 0).await.unwrap();
        client
            .write_u32(TPDO_MAPPING, 64, entry(0x2001, 0, 16))
            .await
            .unwrap();
        assert_eq!(
            abort(TPDO_MAPPING, 0, AbortCode::PdoTooLong),
            client.write_u8(TPDO_MAPPING, 0, 64).await.unwrap_err()
        );
        assert_eq!(0, client.read_u8(TPDO_MAPPING, 0).await.unwrap());

        // The first 63 entries still fit, and are what the TPDO carries
        client.write_u8(TPDO_MAPPING, 0, 63).await.unwrap();
        for i in 0..63 {
            client.write_u8(0x2000, i as u8 + 1, byte(i)).await.unwrap();
        }
        set_nmt(&mut nmt, &mut ctx, true).await;
        rx.flush();
        sender
            .send(CanFdMessage::new(CanId::std(0x80), &[]))
            .await
            .unwrap();
        let frame = recv_id(&mut rx, CanId::std(0x180 + FD_NODE_ID as u16)).await;
        let expected: Vec<u8> = (0..63).map(byte).collect();
        assert_eq!(expected.as_slice(), frame.data());

        // Made one byte shorter, the 64 entries fit exactly
        set_nmt(&mut nmt, &mut ctx, false).await;
        entries.push(entry(0x2000, 64, 8));
        write_mapping(&mut client, TPDO_MAPPING, &entries).await;
        assert_eq!(64, client.read_u8(TPDO_MAPPING, 0).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// A node with 2 entries per PDO sends and receives full classic frames with them
#[serial]
#[tokio::test]
async fn test_two_mappings_end_to_end() {
    let od = object_dict7::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = classic_node();
    let mut client = get_sdo_client(&mut bus, CLASSIC_NODE_ID);
    let mut nmt = NmtMaster::new(bus.new_sender(), bus.new_receiver());
    let mut sender = bus.new_sender();
    let mut rx = bus.new_receiver();

    let test_task = move |mut ctx: TestContext| async move {
        // The device config sets 2 mappings on each PDO
        assert_eq!(2, client.read_u8(TPDO_MAPPING, 0).await.unwrap());
        assert_eq!(2, client.read_u8(RPDO_MAPPING, 0).await.unwrap());
        assert_eq!(
            entry(0x2000, 1, 32),
            client.read_u32(TPDO_MAPPING, 1).await.unwrap()
        );
        assert_eq!(
            entry(0x2000, 2, 32),
            client.read_u32(TPDO_MAPPING, 2).await.unwrap()
        );
        assert_eq!(
            entry(0x2100, 1, 32),
            client.read_u32(RPDO_MAPPING, 1).await.unwrap()
        );
        assert_eq!(
            entry(0x2100, 2, 32),
            client.read_u32(RPDO_MAPPING, 2).await.unwrap()
        );

        tpdo0_on_sync(&mut client).await;
        set_nmt(&mut nmt, &mut ctx, true).await;

        // TPDO: the two mapped values in 8 bytes
        client.write_u32(0x2000, 1, 0x1122_3344).await.unwrap();
        client.write_u32(0x2000, 2, 0x5566_7788).await.unwrap();
        rx.flush();
        sender
            .send(CanMessage::new(CanId::std(0x80), &[]))
            .await
            .unwrap();
        let frame = recv_id(&mut rx, CanId::std(0x180 + CLASSIC_NODE_ID as u16)).await;
        assert_eq!(8, frame.len());
        assert_eq!(
            &[0x44, 0x33, 0x22, 0x11, 0x88, 0x77, 0x66, 0x55],
            frame.data()
        );

        // RPDO
        sender
            .send(CanMessage::new(
                CanId::std(0x200 + CLASSIC_NODE_ID as u16),
                &[1, 2, 3, 4, 5, 6, 7, 8],
            ))
            .await
            .unwrap();
        ctx.wait_for_process(2).await;
        assert_eq!(0x0403_0201, client.read_u32(0x2100, 1).await.unwrap());
        assert_eq!(0x0807_0605, client.read_u32(0x2100, 2).await.unwrap());

        // One entry less works as well: the second one is no longer sent or received
        set_nmt(&mut nmt, &mut ctx, false).await;
        client.write_u8(TPDO_MAPPING, 0, 1).await.unwrap();
        client.write_u8(RPDO_MAPPING, 0, 1).await.unwrap();
        set_nmt(&mut nmt, &mut ctx, true).await;
        rx.flush();
        sender
            .send(CanMessage::new(CanId::std(0x80), &[]))
            .await
            .unwrap();
        let frame = recv_id(&mut rx, CanId::std(0x180 + CLASSIC_NODE_ID as u16)).await;
        assert_eq!(&[0x44, 0x33, 0x22, 0x11], frame.data());
        sender
            .send(CanMessage::new(
                CanId::std(0x200 + CLASSIC_NODE_ID as u16),
                &[9, 9, 9, 9, 9, 9, 9, 9],
            ))
            .await
            .unwrap();
        ctx.wait_for_process(2).await;
        assert_eq!(0x0909_0909, client.read_u32(0x2100, 1).await.unwrap());
        assert_eq!(0x0807_0605, client.read_u32(0x2100, 2).await.unwrap());
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// The mapping objects of a 2-entry node end at sub 2, and a count above 2 is refused
#[serial]
#[tokio::test]
async fn test_two_mappings_limits() {
    let od = object_dict7::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = classic_node();
    let mut client = get_sdo_client(&mut bus, CLASSIC_NODE_ID);

    let test_task = move |_ctx: TestContext| async move {
        for mapping in [TPDO_MAPPING, RPDO_MAPPING] {
            // Sub 0 holds the number of mapped objects, and subs 1 and 2 exist
            assert_eq!(2, client.read_u8(mapping, 0).await.unwrap());
            client.read_u32(mapping, 1).await.unwrap();
            client.read_u32(mapping, 2).await.unwrap();

            // Sub 3 does not
            assert_eq!(
                abort(mapping, 3, AbortCode::NoSuchSubIndex),
                client.read_u32(mapping, 3).await.unwrap_err()
            );
            assert_eq!(
                abort(mapping, 3, AbortCode::NoSuchSubIndex),
                client
                    .write_u32(mapping, 3, entry(0x2000, 1, 8))
                    .await
                    .unwrap_err()
            );

            // A count of 3 is refused, and the count stays
            assert_eq!(
                abort(mapping, 0, AbortCode::PdoTooLong),
                client.write_u8(mapping, 0, 3).await.unwrap_err()
            );
            assert_eq!(2, client.read_u8(mapping, 0).await.unwrap());

            // The count can be lowered and raised again within the limit
            client.write_u8(mapping, 0, 0).await.unwrap();
            assert_eq!(0, client.read_u8(mapping, 0).await.unwrap());
            client.write_u8(mapping, 0, 2).await.unwrap();
            assert_eq!(2, client.read_u8(mapping, 0).await.unwrap());
        }
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}

/// With the default configuration the mapping objects have 8 entries
#[serial]
#[tokio::test]
async fn test_default_mapping_count_is_8() {
    use object_dict1::*;

    let od = get_od();
    let mut bus = SimBus::new();
    bus.add_node(od.node_mbox());
    let mut node = Node::new(
        NodeId::new(DEFAULT_NODE_ID).unwrap(),
        Callbacks::default(),
        od.node_mbox(),
        od.node_state(),
        od,
    );
    let mut client = get_sdo_client(&mut bus, DEFAULT_NODE_ID);

    let test_task = move |_ctx: TestContext| async move {
        for mapping in [TPDO_MAPPING, RPDO_MAPPING] {
            // Sub 8 exists, sub 9 does not
            client.read_u32(mapping, 8).await.unwrap();
            assert_eq!(
                abort(mapping, 9, AbortCode::NoSuchSubIndex),
                client.read_u32(mapping, 9).await.unwrap_err()
            );
            assert_eq!(
                abort(mapping, 9, AbortCode::NoSuchSubIndex),
                client
                    .write_u32(mapping, 9, entry(0x2000, 1, 8))
                    .await
                    .unwrap_err()
            );
            // A count of 9 is above the maximum
            assert_eq!(
                abort(mapping, 0, AbortCode::PdoTooLong),
                client.write_u8(mapping, 0, 9).await.unwrap_err()
            );
        }
    };

    test_with_background_process(&mut [&mut node], &mut bus, test_task).await;
}
