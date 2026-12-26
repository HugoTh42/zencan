use zencan_client::nmt_master::NmtMaster;
use zencan_common::{
    can::{CanId, CanMessage},
    protocol::{NmtCommand, NmtCommandSpecifier, NmtState, NodeId, NMT_CMD_ID},
};
use zencan_node::{Callbacks, Node};

use integration_tests::prelude::*;

use serial_test::serial;

#[serial]
#[tokio::test]
async fn test_nmt_init() {
    const NODE_ID: u8 = 1;
    let od = integration_tests::object_dict1::get_od();
    let state = od.node_state();
    let mbox = od.node_mbox();

    let mut bus = SimBus::new();
    bus.add_node(mbox);
    let callbacks = Callbacks::new();
    let mut node = Node::new(NodeId::new(NODE_ID).unwrap(), callbacks, mbox, state, od);

    let _logger = BusLogger::new(bus.new_receiver());

    let sender = bus.new_sender();
    let receiver = bus.new_receiver();
    let mut master = NmtMaster::new(sender, receiver);

    assert_eq!(NmtState::Bootup, node.nmt_state());

    node.process(0);
    bus.flush_mailboxes();

    assert_eq!(NmtState::PreOperational, node.nmt_state());

    // Master should have received a boot up message
    let nodes = master.get_nodes();
    assert_eq!(1, nodes.len());
    assert_eq!(NODE_ID, nodes[0].id.raw());
    assert_eq!(NmtState::PreOperational, nodes[0].state);

    // Broadcast start command
    master.nmt_start(0).await.unwrap();

    // Run a node process call
    node.process(0);
    bus.flush_mailboxes();

    assert_eq!(NmtState::Operational, node.nmt_state());
    assert_eq!(1, node.rx_message_count());

    master.nmt_stop(0).await.unwrap();
    // Run a node process call
    node.process(0);
    bus.flush_mailboxes();

    assert_eq!(NmtState::Stopped, node.nmt_state());
    assert_eq!(2, node.rx_message_count());
}

/// Create node 1, and a function which takes the frames it has to send
fn new_node() -> (Node<'static>, impl Fn() -> Vec<CanMessage>) {
    let od = integration_tests::object_dict1::get_od();
    let mbox = od.node_mbox();
    let node = Node::new(
        NodeId::new(1).unwrap(),
        Callbacks::new(),
        mbox,
        od.node_state(),
        od,
    );
    let take_frames = || std::iter::from_fn(|| mbox.next_transmit_message()).collect();
    (node, take_frames)
}

fn store_nmt(cs: NmtCommandSpecifier, node: u8) {
    integration_tests::object_dict1::get_od()
        .node_mbox()
        .store_message(NmtCommand { cs, node }.into())
        .unwrap();
}

/// A node sends one boot-up message when it starts, and one after each reset
#[serial]
#[test]
fn test_boot_up_message() {
    let boot_up = vec![CanMessage::new(CanId::std(0x701), &[0])];
    let (mut node, take_frames) = new_node();
    node.process(0);
    assert_eq!(boot_up, take_frames());

    for reset in [
        NmtCommandSpecifier::ResetComm,
        NmtCommandSpecifier::ResetApp,
    ] {
        store_nmt(reset, 1);
        for _ in 0..3 {
            node.process(0);
        }
        assert_eq!(NmtState::PreOperational, node.nmt_state());
        assert_eq!(boot_up, take_frames());
    }
}

/// A command for another node does not replace a command for this node which is not processed yet
#[serial]
#[test]
fn test_nmt_commands_for_other_nodes_are_ignored() {
    let (mut node, _) = new_node();
    node.process(0);

    // A master which starts its nodes one after the other
    store_nmt(NmtCommandSpecifier::Start, 1);
    store_nmt(NmtCommandSpecifier::Start, 2);
    store_nmt(NmtCommandSpecifier::Stop, 3);
    // An invalid command, and one which is too short
    for data in [&[0x55, 1][..], &[2]] {
        integration_tests::object_dict1::get_od()
            .node_mbox()
            .store_message(CanMessage::new(NMT_CMD_ID, data))
            .unwrap();
    }
    node.process(0);
    assert_eq!(NmtState::Operational, node.nmt_state());
    assert_eq!(1, node.rx_message_count());

    store_nmt(NmtCommandSpecifier::Stop, 2);
    node.process(0);
    assert_eq!(NmtState::Operational, node.nmt_state());

    // The last command for the node wins, whether it is a broadcast or not
    store_nmt(NmtCommandSpecifier::Stop, 1);
    store_nmt(NmtCommandSpecifier::EnterPreOp, 0);
    node.process(0);
    assert_eq!(NmtState::PreOperational, node.nmt_state());

    // The commands follow the ID of the node
    node.set_node_id(NodeId::new(2).unwrap());
    node.process(0);
    store_nmt(NmtCommandSpecifier::Start, 1);
    node.process(0);
    assert_eq!(NmtState::PreOperational, node.nmt_state());
    store_nmt(NmtCommandSpecifier::Start, 2);
    node.process(0);
    assert_eq!(NmtState::Operational, node.nmt_state());
}
