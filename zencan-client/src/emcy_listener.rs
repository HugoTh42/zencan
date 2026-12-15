//! Receiving emergency (EMCY) messages from the bus
use zencan_common::{can::AsyncCanReceiver, protocol::EmcyMessage};

/// Receives the emergency (EMCY) messages produced by nodes on the bus
///
/// The listener reads frames from a receiver and returns the EMCY messages among them, silently
/// skipping every other frame. It can be restricted to a single node with
/// [`with_node`](Self::with_node).
///
/// Only EMCY messages sent on the default COB-IDs, `0x80 + node ID`, are recognized. A node whose
/// EMCY COB-ID (object 0x1014) has been configured to another value is not heard by this
/// listener.
///
/// # Example
///
/// ```ignore
/// use zencan_client::{open_socketcan, EmcyListener};
///
/// let (_tx, rx) = open_socketcan("can0").unwrap();
/// let mut listener = EmcyListener::new(rx).with_node(5);
/// loop {
///     let emcy = listener.recv().await.unwrap();
///     if emcy.is_error_reset() {
///         println!("Node {} cleared its errors", emcy.node);
///     } else {
///         println!("Node {} error code {:04X}", emcy.node, emcy.error_code);
///     }
/// }
/// ```
///
/// When using a [`BusManager`](crate::BusManager), get a listener with
/// [`BusManager::emcy_listener`](crate::BusManager::emcy_listener).
#[derive(Debug)]
pub struct EmcyListener<R> {
    receiver: R,
    node: Option<u8>,
}

impl<R: AsyncCanReceiver> EmcyListener<R> {
    /// Create a new listener, which reports the EMCY messages of all nodes
    ///
    /// # Arguments
    /// - `receiver`: An object which implements [`AsyncCanReceiver`] to be used for receiving
    ///   messages from the bus
    pub fn new(receiver: R) -> Self {
        Self {
            receiver,
            node: None,
        }
    }

    /// Only report the EMCY messages produced by the node with ID `node_id`
    pub fn with_node(mut self, node_id: u8) -> Self {
        self.node = Some(node_id);
        self
    }

    /// Wait for the next EMCY message
    ///
    /// Frames which are not EMCY messages, malformed EMCY messages, and EMCY messages from other
    /// nodes when the listener is restricted to one node are discarded. Errors from the receiver
    /// are returned.
    pub async fn recv(&mut self) -> Result<EmcyMessage, R::Error> {
        loop {
            let msg = self.receiver.recv().await?;
            if let Some(emcy) = self.filter(msg) {
                return Ok(emcy);
            }
        }
    }

    /// Return the next EMCY message already received, or None immediately if there is none
    ///
    /// Frames which are not reported, as described in [`recv`](Self::recv), are discarded.
    pub fn try_recv(&mut self) -> Option<EmcyMessage> {
        while let Some(msg) = self.receiver.try_recv() {
            if let Some(emcy) = self.filter(msg) {
                return Some(emcy);
            }
        }
        None
    }

    fn filter(&self, msg: zencan_common::can::CanMessage) -> Option<EmcyMessage> {
        let emcy = EmcyMessage::try_from(msg).ok()?;
        match self.node {
            Some(node) if node != emcy.node => None,
            _ => Some(emcy),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{channel, Receiver, Sender};
    use zencan_common::{
        can::CanMessage,
        protocol::{emcy_code, error_register, Heartbeat, NmtState, SyncObject},
        CanId,
    };

    use super::*;

    struct MockReceiver {
        rx: Receiver<CanMessage>,
    }

    #[derive(Debug, PartialEq)]
    struct MockReceiveError;

    impl AsyncCanReceiver for MockReceiver {
        type Error = MockReceiveError;

        fn try_recv(&mut self) -> Option<CanMessage> {
            self.rx.try_recv().ok()
        }

        async fn recv(&mut self) -> Result<CanMessage, Self::Error> {
            self.rx.recv().await.ok_or(MockReceiveError)
        }
    }

    /// Returns the listener and the bus side of its receiver
    fn mock_listener() -> (EmcyListener<MockReceiver>, Sender<CanMessage>) {
        let (bus, rx) = channel(16);
        (EmcyListener::new(MockReceiver { rx }), bus)
    }

    fn emcy(node: u8, error_code: u16) -> EmcyMessage {
        EmcyMessage {
            node,
            error_code,
            error_register: error_register::GENERIC,
            data: [1, 2, 3, 4, 5],
        }
    }

    fn heartbeat(node: u8) -> CanMessage {
        Heartbeat {
            node,
            toggle: false,
            state: NmtState::Operational,
        }
        .into()
    }

    #[tokio::test]
    async fn receives_emcy_among_other_frames() {
        let (mut listener, bus) = mock_listener();

        bus.send(heartbeat(5)).await.unwrap();
        // SDO response from node 5
        bus.send(CanMessage::new(
            CanId::std(0x585),
            &[0x60, 0, 0, 0, 0, 0, 0, 0],
        ))
        .await
        .unwrap();
        // TPDO1 from node 5
        bus.send(CanMessage::new(
            CanId::std(0x185),
            &[1, 2, 3, 4, 5, 6, 7, 8],
        ))
        .await
        .unwrap();
        bus.send(emcy(5, emcy_code::HEARTBEAT).into())
            .await
            .unwrap();
        bus.send(emcy(6, emcy_code::NO_ERROR).into()).await.unwrap();

        assert_eq!(listener.recv().await, Ok(emcy(5, emcy_code::HEARTBEAT)));
        assert_eq!(listener.try_recv(), Some(emcy(6, emcy_code::NO_ERROR)));
        assert_eq!(listener.try_recv(), None);
    }

    #[tokio::test]
    async fn filters_by_node() {
        let (listener, bus) = mock_listener();
        let mut listener = listener.with_node(7);

        bus.send(emcy(6, emcy_code::VOLTAGE).into()).await.unwrap();
        bus.send(emcy(8, emcy_code::VOLTAGE).into()).await.unwrap();
        bus.send(emcy(7, emcy_code::CURRENT).into()).await.unwrap();
        bus.send(emcy(1, emcy_code::CURRENT).into()).await.unwrap();

        assert_eq!(listener.recv().await, Ok(emcy(7, emcy_code::CURRENT)));
        assert_eq!(listener.try_recv(), None);
    }

    #[tokio::test]
    async fn skips_malformed_emcy() {
        let (mut listener, bus) = mock_listener();

        // Seven bytes: one short of an EMCY message
        bus.send(CanMessage::new(
            CanId::std(0x85),
            &[0x30, 0x81, 0x11, 1, 2, 3, 4],
        ))
        .await
        .unwrap();
        bus.send(emcy(5, emcy_code::TEMPERATURE).into())
            .await
            .unwrap();

        assert_eq!(listener.recv().await, Ok(emcy(5, emcy_code::TEMPERATURE)));
    }

    #[tokio::test]
    async fn sync_is_not_emcy() {
        let (mut listener, bus) = mock_listener();

        bus.send(SyncObject::new(None).into()).await.unwrap();
        bus.send(SyncObject::new(Some(3)).into()).await.unwrap();
        // A SYNC frame padded to 8 bytes on ID 0x80
        bus.send(CanMessage::new(CanId::std(0x80), &[0; 8]))
            .await
            .unwrap();
        assert_eq!(listener.try_recv(), None);

        bus.send(emcy(1, emcy_code::GENERIC).into()).await.unwrap();
        assert_eq!(listener.recv().await, Ok(emcy(1, emcy_code::GENERIC)));
    }

    #[tokio::test]
    async fn propagates_receiver_error() {
        let (mut listener, bus) = mock_listener();

        bus.send(heartbeat(5)).await.unwrap();
        // Closing the channel makes the mock receiver return an error once it is empty
        drop(bus);

        assert_eq!(listener.recv().await, Err(MockReceiveError));
    }
}
