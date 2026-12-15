//! Emergency (EMCY) message definitions
//!
//! An EMCY producer transmits one EMCY message when an internal error occurs, and one more when
//! the error is cleared. The message format is the one defined by CiA 301: it uses the COB-ID
//! `0x80 + node ID` by default and carries exactly 8 data bytes:
//!
//! | Bytes | Content                                                 |
//! | ----- | ------------------------------------------------------- |
//! | 0..2  | Emergency error code (u16, little endian)               |
//! | 2     | Error register (object 0x1001)                          |
//! | 3..8  | Manufacturer-specific error field                       |

use crate::can::{CanId, CanMessage};

use super::{MessageError, EMCY_BASE};

/// Bits of the error register (object 0x1001), as defined by CiA 301
pub mod error_register {
    /// Generic error. Set whenever any error is active.
    pub const GENERIC: u8 = 0x01;
    /// Current error
    pub const CURRENT: u8 = 0x02;
    /// Voltage error
    pub const VOLTAGE: u8 = 0x04;
    /// Temperature error
    pub const TEMPERATURE: u8 = 0x08;
    /// Communication error (overrun, error state)
    pub const COMMUNICATION: u8 = 0x10;
    /// Device profile specific error
    pub const DEVICE_PROFILE: u8 = 0x20;
    /// Manufacturer specific error
    pub const MANUFACTURER: u8 = 0x80;
}

/// Emergency error codes, as defined by CiA 301
///
/// The high byte of a code is its class. Codes of class `0x00` mean "error reset or no error".
pub mod emcy_code {
    /// Error reset or no error
    pub const NO_ERROR: u16 = 0x0000;
    /// Generic error
    pub const GENERIC: u16 = 0x1000;
    /// Current
    pub const CURRENT: u16 = 0x2000;
    /// Voltage
    pub const VOLTAGE: u16 = 0x3000;
    /// Temperature
    pub const TEMPERATURE: u16 = 0x4000;
    /// Device hardware
    pub const DEVICE_HARDWARE: u16 = 0x5000;
    /// Device software
    pub const DEVICE_SOFTWARE: u16 = 0x6000;
    /// Additional modules
    pub const ADDITIONAL_MODULES: u16 = 0x7000;
    /// Monitoring
    pub const MONITORING: u16 = 0x8000;
    /// Communication
    pub const COMMUNICATION: u16 = 0x8100;
    /// CAN overrun (objects lost)
    pub const CAN_OVERRUN: u16 = 0x8110;
    /// CAN in error passive mode
    pub const CAN_ERROR_PASSIVE: u16 = 0x8120;
    /// Life guard error or heartbeat error
    pub const HEARTBEAT: u16 = 0x8130;
    /// Recovered from bus off
    pub const BUS_OFF_RECOVERED: u16 = 0x8140;
    /// CAN-ID collision
    pub const CAN_ID_COLLISION: u16 = 0x8150;
    /// Protocol error
    pub const PROTOCOL: u16 = 0x8200;
    /// PDO not processed due to length error
    pub const PDO_LENGTH: u16 = 0x8210;
    /// PDO length exceeded
    pub const PDO_LENGTH_EXCEEDED: u16 = 0x8220;
    /// External error
    pub const EXTERNAL: u16 = 0x9000;
    /// Additional functions
    pub const ADDITIONAL_FUNCTIONS: u16 = 0xF000;
    /// Device specific
    pub const DEVICE_SPECIFIC: u16 = 0xFF00;
}

/// An EMCY message
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct EmcyMessage {
    /// The ID of the node which produced the message (1..=127)
    pub node: u8,
    /// The emergency error code
    pub error_code: u16,
    /// The value of the producer's error register (object 0x1001) when the message was created
    pub error_register: u8,
    /// The manufacturer-specific error field
    pub data: [u8; 5],
}

impl EmcyMessage {
    /// Returns true if this message signals an error reset (or no error)
    ///
    /// This is the case for every error code of class `0x00`.
    pub fn is_error_reset(&self) -> bool {
        self.error_code & 0xFF00 == 0
    }

    /// Get the 8 byte payload of the message
    pub fn payload(&self) -> [u8; 8] {
        let code = self.error_code.to_le_bytes();
        [
            code[0],
            code[1],
            self.error_register,
            self.data[0],
            self.data[1],
            self.data[2],
            self.data[3],
            self.data[4],
        ]
    }

    /// Convert to a CanMessage with the given ID
    ///
    /// The `node` field is ignored. This is used when the EMCY COB-ID has been configured to a
    /// value other than the default `0x80 + node ID`.
    pub fn to_can_message(&self, id: CanId) -> CanMessage {
        CanMessage::new(id, &self.payload())
    }
}

impl From<EmcyMessage> for CanMessage {
    /// Convert to a CanMessage, using the default COB-ID `0x80 + node`
    fn from(value: EmcyMessage) -> Self {
        value.to_can_message(CanId::Std(EMCY_BASE + value.node as u16))
    }
}

impl TryFrom<CanMessage> for EmcyMessage {
    type Error = MessageError;

    /// Parse an EMCY message
    ///
    /// Only standard IDs in the range 0x81..=0xFF, i.e. the default EMCY COB-IDs, are accepted.
    fn try_from(msg: CanMessage) -> Result<Self, Self::Error> {
        let cob_id = msg.id();
        let node = match cob_id {
            CanId::Std(id) if id > EMCY_BASE && id <= EMCY_BASE + 0x7F => (id - EMCY_BASE) as u8,
            _ => return Err(MessageError::UnrecognizedId { cob_id }),
        };
        let data = msg.data();
        if data.len() < 8 {
            return Err(MessageError::MessageTooShort);
        }
        Ok(Self {
            node,
            error_code: u16::from_le_bytes([data[0], data[1]]),
            error_register: data[2],
            data: [data[3], data[4], data[5], data[6], data[7]],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> EmcyMessage {
        EmcyMessage {
            node: 5,
            error_code: emcy_code::HEARTBEAT,
            error_register: error_register::GENERIC | error_register::COMMUNICATION,
            data: [1, 2, 3, 4, 5],
        }
    }

    #[test]
    fn test_byte_layout() {
        let msg: CanMessage = sample().into();
        assert_eq!(msg.id(), CanId::Std(0x85));
        assert_eq!(msg.data(), &[0x30, 0x81, 0x11, 1, 2, 3, 4, 5]);
        assert_eq!(sample().payload(), [0x30, 0x81, 0x11, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn test_round_trip() {
        let msg: CanMessage = sample().into();
        let parsed: EmcyMessage = msg.try_into().unwrap();
        assert_eq!(parsed, sample());

        for node in [1u8, 127] {
            let emcy = EmcyMessage {
                node,
                error_code: emcy_code::DEVICE_SPECIFIC | 0x12,
                error_register: error_register::MANUFACTURER,
                data: [0xFF; 5],
            };
            let msg: CanMessage = emcy.into();
            assert_eq!(msg.id(), CanId::Std(0x80 + node as u16));
            assert_eq!(EmcyMessage::try_from(msg), Ok(emcy));
        }
    }

    #[test]
    fn test_to_can_message_custom_id() {
        let msg = sample().to_can_message(CanId::Std(0x123));
        assert_eq!(msg.id(), CanId::Std(0x123));
        assert_eq!(msg.data(), &sample().payload());
    }

    #[test]
    fn test_too_short() {
        let msg = CanMessage::new(CanId::Std(0x85), &[0x30, 0x81, 0x11, 1, 2, 3, 4]);
        assert_eq!(
            EmcyMessage::try_from(msg),
            Err(MessageError::MessageTooShort)
        );
    }

    #[test]
    fn test_wrong_id() {
        let payload = sample().payload();
        for id in [
            CanId::Std(0x80),
            CanId::Std(0x100),
            CanId::Std(0x7F),
            CanId::Extended(0x85),
        ] {
            let msg = CanMessage::new(id, &payload);
            assert_eq!(
                EmcyMessage::try_from(msg),
                Err(MessageError::UnrecognizedId { cob_id: id })
            );
        }
    }

    #[test]
    fn test_is_error_reset() {
        let mut emcy = sample();
        assert!(!emcy.is_error_reset());
        emcy.error_code = emcy_code::NO_ERROR;
        assert!(emcy.is_error_reset());
        emcy.error_code = 0x00FF;
        assert!(emcy.is_error_reset());
        emcy.error_code = 0x0100;
        assert!(!emcy.is_error_reset());
    }
}
