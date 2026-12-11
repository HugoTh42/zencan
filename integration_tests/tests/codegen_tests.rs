//! Tests that only validate the generated code
//!

use integration_tests::{object_dict1, object_dict2, object_dict3};
use serial_test::serial;
use zencan_node::object_dict::find_object;

// The tests of this file are serial: the first access to a generated dictionary initializes it and
// then loads its defaults, and a test running in another thread could read it in between.

#[test]
#[serial]
fn test_autostart_defaults() {
    // Example 1 should default to disabled
    assert_eq!(0, object_dict1::get_od().object5000().get_value());
    // Example 2 should default to enabled
    assert_eq!(1, object_dict2::get_od().object5000().get_value());
    // Example 3 should have no object 5000
    assert!(find_object(object_dict3::get_od().od_table(), 0x5000).is_none())
}

#[test]
#[serial]
fn lookup_entries_reference_generated_objects() {
    let od1 = object_dict1::get_od();
    let od2 = object_dict2::get_od();
    let od3 = object_dict3::get_od();
    assert!(!od1.od_table().is_empty());
    assert!(!od2.od_table().is_empty());
    assert!(!od3.od_table().is_empty());
    let mapped = find_object(od1.od_table(), 0x2000).unwrap();
    assert!(core::ptr::eq(
        mapped as *const dyn zencan_node::object_dict::ObjectAccess as *const (),
        od1.object2000() as *const _ as *const (),
    ));
}

/// The generated module exports the number of mapping entries of its PDOs, and its types are built
/// for it
#[test]
#[serial]
fn generated_nodes_export_max_pdo_mappings() {
    use integration_tests::{object_dict4, object_dict6, object_dict7};
    use zencan_common::can::{CanFdMessage, CanMessage};
    use zencan_node::{pdo::N_MAPPING_PARAMS, NodeMbox, NodeState};

    // The default, for classic CAN and CAN FD nodes: the types are those without the parameter
    assert_eq!(8, N_MAPPING_PARAMS);
    assert_eq!(N_MAPPING_PARAMS, object_dict1::MAX_PDO_MAPPINGS);
    assert_eq!(N_MAPPING_PARAMS, object_dict4::MAX_PDO_MAPPINGS);
    let _: &'static NodeMbox = object_dict1::get_od().node_mbox();
    let _: &'static NodeState<'static> = object_dict1::get_od().node_state();
    let _: &'static NodeMbox<CanFdMessage> = object_dict4::get_od().node_mbox();

    // max_mappings in the device config
    assert_eq!(64, object_dict6::MAX_PDO_MAPPINGS);
    assert_eq!(2, object_dict7::MAX_PDO_MAPPINGS);
    let _: &'static NodeMbox<CanFdMessage, 64> = object_dict6::get_od().node_mbox();
    let _: &'static NodeState<'static, CanFdMessage, object_dict6::EmcyState, 64> =
        object_dict6::get_od().node_state();
    let _: &'static NodeMbox<CanMessage, 2> = object_dict7::get_od().node_mbox();
    let _: &'static NodeMbox<object_dict7::Frame, { object_dict7::MAX_PDO_MAPPINGS }> =
        object_dict7::get_od().node_mbox();
}

/// The mapping objects have `max_mappings` entries, and the defaults of a node with more than 8
/// entries are loaded
#[test]
#[serial]
fn mapping_objects_have_max_pdo_mappings_entries() {
    use integration_tests::{object_dict6, object_dict7};
    use zencan_node::common::protocol::AbortCode;

    // 64 entries, all used by the defaults
    let od6 = object_dict6::get_od();
    for (index, mapped) in [(0x1600, 0x2100u32), (0x1A00, 0x2000)] {
        let mapping = find_object(od6.od_table(), index).unwrap();
        assert_eq!(Ok(64), mapping.read_u8(0));
        for sub in 1..=64u8 {
            assert_eq!(
                Ok((mapped << 16) | ((sub as u32) << 8) | 8),
                mapping.read_u32(sub)
            );
        }
        assert_eq!(Err(AbortCode::NoSuchSubIndex), mapping.read_u32(65));
    }

    // 2 entries, both used by the defaults of PDO 0, and none by those of PDO 1
    let od7 = object_dict7::get_od();
    for (index, mapped) in [(0x1600, 0x2100u32), (0x1A00, 0x2000)] {
        let mapping = find_object(od7.od_table(), index).unwrap();
        assert_eq!(Ok(2), mapping.read_u8(0));
        assert_eq!(Ok((mapped << 16) | (1 << 8) | 32), mapping.read_u32(1));
        assert_eq!(Ok((mapped << 16) | (2 << 8) | 32), mapping.read_u32(2));
        assert_eq!(Err(AbortCode::NoSuchSubIndex), mapping.read_u32(3));

        let unused = find_object(od7.od_table(), index + 1).unwrap();
        assert_eq!(Ok(0), unused.read_u8(0));
        assert_eq!(Ok(0), unused.read_u32(2));
        assert_eq!(Err(AbortCode::NoSuchSubIndex), unused.read_u32(3));
    }

    // The default: 8 entries
    let mapping = find_object(object_dict1::get_od().od_table(), 0x1A00).unwrap();
    assert!(mapping.read_u32(8).is_ok());
    assert_eq!(Err(AbortCode::NoSuchSubIndex), mapping.read_u32(9));
}

/// Nodes with another number of mapping entries are created and attached to a bus like the others:
/// the application names neither the frame type nor the number of entries
#[test]
#[serial]
fn nodes_with_other_mapping_counts_are_created_without_annotations() {
    use integration_tests::{object_dict6, object_dict7, prelude::*};
    use zencan_common::can::CanFdMessage;

    let od6 = object_dict6::get_od();
    let mut fd_bus = SimBus::<CanFdMessage>::new();
    fd_bus.add_node(od6.node_mbox());
    let mut node6 = Node::new(
        NodeId::new(6).unwrap(),
        Callbacks::default(),
        od6.node_mbox(),
        od6.node_state(),
        od6,
    );

    let od7 = object_dict7::get_od();
    let mut bus = SimBus::new();
    bus.add_node(od7.node_mbox());
    // A classic node on a CAN FD bus
    fd_bus.add_classic_node(od7.node_mbox());
    let mut node7 = Node::new(
        NodeId::new(7).unwrap(),
        Callbacks::default(),
        od7.node_mbox(),
        od7.node_state(),
        od7,
    );

    let nodes: [&mut dyn ProcessNode; 2] = [&mut node6, &mut node7];
    for node in nodes {
        node.process(0);
    }
    assert_eq!(6, node6.node_id());
    assert_eq!(7, node7.node_id());
}

#[test]
fn emcy_objects_are_generated_only_with_an_emcy_section() {
    // Example 5 has an [emcy] section
    let od5 = integration_tests::object_dict5::get_od();
    for index in [0x1001, 0x1003, 0x1014, 0x1015] {
        assert!(find_object(od5.od_table(), index).is_some(), "0x{index:x}");
    }
    // Examples 1 and 3 do not: 0x1001 is the plain generated object
    for od_table in [
        object_dict1::get_od().od_table(),
        object_dict3::get_od().od_table(),
    ] {
        assert!(find_object(od_table, 0x1001).is_some());
        for index in [0x1003, 0x1014, 0x1015] {
            assert!(find_object(od_table, index).is_none(), "0x{index:x}");
        }
    }
}
