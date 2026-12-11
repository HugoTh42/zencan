//! Implements node state struct
use zencan_common::can::CanMessage;
use zencan_common::protocol::NmtState;
use zencan_common::AtomicCell;

use crate::emcy::{EmcySupport, NoEmcy};
use crate::node_frame::NodeFrame;
use crate::object_dict::ObjectFlagSync;

use crate::pdo::{Pdo, N_MAPPING_PARAMS};
use crate::storage::StorageContext;

/// Read the shared NMT state.
pub trait NmtStateAccess: Send + Sync {
    /// Current NMT state.
    fn nmt_state(&self) -> NmtState;
}

impl NmtStateAccess for AtomicCell<NmtState> {
    fn nmt_state(&self) -> NmtState {
        self.load()
    }
}

/// The NodeState provides config-dependent storage to the [`Node`](crate::Node) object
///
/// The node state is instantiated statically by the code zencan-build generates from the device
/// config file. It is then provided to the node by the application when it is instantiated, and
/// its NMT state is shared through the [`NmtStateAccess`] trait.
///
/// `F` is the CAN frame type of the node's PDOs, [`CanMessage`] by default. `E` is the EMCY support
/// of the node: [`NoEmcy`] by default, which takes no room, or an [`Emcy`](crate::emcy::Emcy)
/// producer for a node which has EMCY enabled in its device config. `M` is the number of mapping
/// entries of the PDOs, [`N_MAPPING_PARAMS`] by default.
#[allow(missing_debug_implementations)]
pub struct NodeState<
    'a,
    F: NodeFrame = CanMessage,
    E: EmcySupport = NoEmcy,
    const M: usize = N_MAPPING_PARAMS,
> {
    /// Pdo control objects for receive PDOs
    rpdos: &'a [Pdo<'a, F, M>],
    /// Pdo control objects for transmit PDOs
    tpdos: &'a [Pdo<'a, F, M>],
    /// A global flag used by all objects to synchronize their event flag A/B swapping
    object_flag_sync: ObjectFlagSync,
    /// State shared between the [`StorageCommandObject`](crate::storage::StorageCommandObject) and
    /// [`Node`](crate::node::Node) for indicating when a store objects command has been recieved.
    storage_context: StorageContext,
    /// Global storage for the NMT state
    nmt_state: AtomicCell<NmtState>,
    /// The EMCY producer, or [`NoEmcy`]
    emcy: E,
}

impl<F: NodeFrame, E: EmcySupport, const M: usize> NmtStateAccess for NodeState<'_, F, E, M> {
    fn nmt_state(&self) -> NmtState {
        self.nmt_state.load()
    }
}

impl<'a, F: NodeFrame, const M: usize> NodeState<'a, F, NoEmcy, M> {
    /// Create a new NodeState object for a node which does not produce EMCY messages
    pub const fn new(rpdos: &'a [Pdo<'a, F, M>], tpdos: &'a [Pdo<'a, F, M>]) -> Self {
        Self::with_emcy(rpdos, tpdos, NoEmcy)
    }
}

impl<'a, F: NodeFrame, E: EmcySupport, const M: usize> NodeState<'a, F, E, M> {
    /// Create a new NodeState object with the given EMCY support
    pub const fn with_emcy(
        rpdos: &'a [Pdo<'a, F, M>],
        tpdos: &'a [Pdo<'a, F, M>],
        emcy: E,
    ) -> Self {
        let object_flag_sync = ObjectFlagSync::new();
        let storage_context = StorageContext::new();

        Self {
            rpdos,
            tpdos,
            object_flag_sync,
            storage_context,
            nmt_state: AtomicCell::new(NmtState::Bootup),
            emcy,
        }
    }

    /// Access the RPDOs as a const function
    pub const fn rpdos(&self) -> &'a [Pdo<'a, F, M>] {
        self.rpdos
    }

    /// Access the TPDOs as a const function
    pub const fn tpdos(&self) -> &'a [Pdo<'a, F, M>] {
        self.tpdos
    }

    /// Access the pdo_sync as a const function
    ///
    /// This is required so that it can be shared with the objects in generated code
    pub const fn object_flag_sync(&'a self) -> &'a ObjectFlagSync {
        &self.object_flag_sync
    }

    /// Access the storage_context as a const function
    pub const fn storage_context(&'a self) -> &'a StorageContext {
        &self.storage_context
    }

    /// Access the EMCY support as a const function
    ///
    /// On a node which has EMCY enabled, this is the [`Emcy`](crate::emcy::Emcy) producer the
    /// application uses to raise and clear errors.
    pub const fn emcy(&'a self) -> &'a E {
        &self.emcy
    }

    /// Set the NMT state
    ///
    /// This method is intended only for the `Node` object to update the global node nmt state
    pub(crate) fn set_nmt_state(&self, nmt_state: NmtState) {
        self.nmt_state.store(nmt_state);
    }
}

/// Which parameters an NMT reset restores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetScope {
    /// Communication and application parameters
    Application,
    /// Communication parameters (0x1000..0x2000)
    Communication,
}
