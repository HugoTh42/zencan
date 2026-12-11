pub mod object_dict1 {
    zencan_node::include_modules!(EXAMPLE1);
}
pub mod object_dict2 {
    zencan_node::include_modules!(EXAMPLE2);
}
pub mod object_dict3 {
    zencan_node::include_modules!(EXAMPLE3);
}
/// A CAN FD node
pub mod object_dict4 {
    zencan_node::include_modules!(EXAMPLE4);
}
/// A classic CAN node with an EMCY producer
pub mod object_dict5 {
    zencan_node::include_modules!(EXAMPLE5);
}
/// A CAN FD node whose PDOs hold up to 64 mapping entries
pub mod object_dict6 {
    zencan_node::include_modules!(EXAMPLE6);
}
/// A classic CAN node whose PDOs hold up to 2 mapping entries
pub mod object_dict7 {
    zencan_node::include_modules!(EXAMPLE7);
}
pub mod sim_bus;
pub mod utils;

pub mod prelude {
    pub use super::sim_bus::{SimBus, SimBusReceiver, SimBusSender};
    pub use super::utils::{
        get_fd_sdo_client, get_sdo_client, test_with_background_process, BusLogger, FdSdoClient,
        ProcessNode, TestContext,
    };
    pub use zencan_client::{RawAbortCode, SdoClientError};
    pub use zencan_common::protocol::{AbortCode, NodeId};
    pub use zencan_node::{Callbacks, Node};
}
