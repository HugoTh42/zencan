# Changelog

Human-friendly documentation of releases and what's changed in them for the zencan-node crate.

## Unreleased

### Added

- CAN FD support: nodes exchanging frames of up to 64 bytes, with PDOs of up to 64 bytes. See
  [docs/canfd.md](../docs/canfd.md).
  - `CanFdMessage`, the CAN FD frame type (zencan-common), with BRS and ESI flags, and the `CanFrame`
    trait implemented by `CanMessage` and `CanFdMessage`, with `fd_padded_len` and `TryFrom`
    conversions between the two.
  - A `[can] frame_format = "classic" | "fd"` device config setting (zencan-build). The generated
    module exports the selected frame type as `Frame`. CAN FD PDO defaults may map up to 64 bytes
    and must set `rtr_disabled = true`, since CAN FD has no remote frames.
  - `open_socketcan_fd`, a CAN FD socketcan backend (zencan-common, re-exported here).
  - `ClassicAdapter` (zencan-common), to run classic CAN code such as the zencan-client masters on a
    CAN FD transport.
  - The sealed `NodeFrame` trait, implemented for `CanMessage` and `CanFdMessage`, and `PdoBuffer`.
  - A CAN FD build of the stm32l5-minimal example (`--features fd`).

  CAN FD is selected in the device config rather than with a Cargo feature. A type which is never
  instantiated costs no RAM or flash, so keeping the two frame types separate is enough to spare
  classic nodes any cost. Cargo features are unified across the dependency graph, so a feature would
  have turned every node of a workspace into a 64-byte one as soon as one node used CAN FD. The
  device config is per node, and already drives code generation.
- EMCY producer: a node reports errors with CiA 301 emergency messages, on classic CAN and on CAN
  FD (8-byte frames). See [docs/emcy.md](../docs/emcy.md).
  - The `emcy` module (`Emcy`, `EmcyStorage`, `EmcyError`, `NoEmcy` and the objects it implements),
    reached by the application through `NodeState::emcy`.
  - An `[emcy]` device config section (zencan-build), with `max_active_errors`, `history_size`
    and `inhibit_time`. It adds the objects 0x1003, 0x1014 and 0x1015, and makes 0x1001 the live
    error register. A node without the section pays nothing for EMCY.
  - `EmcyMessage` and the `emcy_code` and `error_register` constants (zencan-common), and
    `ZencanMessage::Emcy`.
- The number of mapping entries per PDO is configurable. See
  [docs/canfd.md](../docs/canfd.md#mapping-entries).
  - A `max_mappings` setting in the `[pdos]` section of the device config (zencan-build), from 1 to
    64, 8 by default. The generated module exports it as `MAX_PDO_MAPPINGS`.
  - `PdoData`, `Pdo`, `PdoCommObject`, `PdoMappingObject`, `NodeMbox`, `NodeState` and `Node` take a
    const parameter `M`, the number of mapping entries, which defaults to `N_MAPPING_PARAMS` (8), so
    existing code compiles unchanged. `MAX_MAPPING_PARAMS` (64) is the largest value.
  - `NodeMbox::new_generic`, to build a mailbox for any `M`. `NodeMbox::new` is for the default.
  - On `NodeState` and `Node`, `M` comes after the EMCY support parameter:
    `Node<'a, C, F, E, M>`. Code which names `M` names `E` too, e.g. with the `EmcyState` alias of
    the generated module.

### Changed

- The declared minimum supported Rust version is now 1.87, up from 1.81. The crate could not be
  built with 1.81: the `heapless` 0.9 dependency requires Rust 1.87. The code's own requirements are
  unchanged.
- **Behaviour change:** a PDO mapping entry (subs 1+ of 0x1600+ and 0x1A00+) can only be written
  while the mapping count (sub 0) is 0. Otherwise the write is refused with abort code 0x06010000
  (`UnsupportedAccess`). Clients must set the count to 0, write the entries, then write the count,
  as CiA 301 describes and as zencan-client does. This keeps an accepted mapping within one frame.
- Stored PDO mappings are restored entries first, then the count. A stored mapping which exceeds
  one frame, or which has an entry the node refuses, is restored with a count of 0 instead of being
  truncated when sent or completed with the default entries.
- **Behaviour change:** a PDO mapping entry written at runtime is checked like the default mappings
  are by zencan-build: the `pdo_mapping` of the object must allow the direction of the PDO, and its
  access type must allow the PDO to write it (RPDO) or read it (TPDO). Otherwise the write is refused
  with abort code 0x06040041 (`UnnallowedPdo`). An object which is only mapped at runtime needs a
  `pdo_mapping` in the device config. `PdoDefaults::for_rpdo` and `PdoDefaults::for_tpdo` select the
  direction; a `Pdo` built by hand without them accepts any object, as before.
- **Behaviour change:** an RPDO mapping entry which is shorter than its object is refused with abort
  code 0x06040043 (`IncompatibleParameter`), unless the object is a string (`VisibleString`,
  `OctetString` or `UnicodeString`). It used to be accepted, and the data received for it was then
  dropped without an error, since such an object cannot be written in part. zencan-build refuses the
  same entries in the default mappings of an RPDO, so a device config which has one no longer builds.
  A stored RPDO mapping which has one is restored with a count of 0. TPDOs may still map the first
  bytes of any object.
- **Behaviour change:** the boot-up message has the state 0x00, as CiA 301 defines it, instead of
  0x7F (PreOperational). It is sent once after each start or reset, and counts as the first
  heartbeat. `Heartbeat::node_state` (zencan-common) gives the state of the node which sent it.
- `Node::rx_message_count` counts the NMT commands for this node only.
- **Breaking:** `DevicePdoConfig` (zencan-build) has a new public field `max_mappings`. Struct
  literals must set it, e.g. with `..Default::default()`.
- The mapping objects 0x1600+ and 0x1A00+ declare `max_mappings` sub objects, instead of 64 of which
  only 8 could be used. A sub index above `max_mappings` now gives `NoSuchSubIndex`, and a mapping
  count above it `PdoTooLong`.
- `NodeMbox`, `Node`, `NodeState`, `Pdo`, `PdoData`, `PdoCommObject` and `PdoMappingObject` take a
  frame type parameter, and the CAN transport traits (`CanSender`, `CanReceiver`, `AsyncCanSender`,
  `AsyncCanReceiver`, `CanSendError`) take a frame type parameter. All default to `CanMessage`, so
  classic CAN code is unaffected.
- **Breaking:** `PdoData::buffered_value` holds a `PdoBuffer<8>` instead of a
  `heapless::Vec<u8, 8>` for classic CAN. It dereferences to the payload bytes as before, and saves
  4 bytes of RAM per PDO.
- **Breaking:** `PdoData::new()` constructs classic CAN storage only; `PdoData::default()` is
  generic over the frame type.
- **Breaking:** `DeviceConfig` (zencan-build) has a new `can` field.
- `NodeState` and `Node` take an EMCY support type parameter, which defaults to `NoEmcy`. Existing
  code is unaffected, and a node without EMCY pays nothing for it.
- `Node::process` decodes NMT commands directly, which removes decoders which were unused from node
  binaries.
- **Breaking:** `DeviceConfig` (zencan-build) has a new `emcy` field.
- **Breaking:** `ZencanMessage` (zencan-common) has a new `Emcy` variant, and frames with the IDs
  0x81 to 0xFF now decode as EMCY messages.
- TPDOs are read straight into their payload buffer, without an intermediate stack array.
- The SDO server mailbox and `BlockSegment` parsing accept frames longer than 8 bytes, using the
  first 8, so that SDO messages padded in CAN FD frames are understood.
- zencan-common requires tokio 1.53.3 or later, for `AsyncFd::register`.

### Fixed

- A PDO mapping count whose entries exceed one frame (8 bytes for classic CAN, 64 for CAN FD) is
  refused with abort code 0x06040042 (`PdoTooLong`) when written, instead of being accepted and
  truncated when sent. So is a mapping count above the number of entries the PDO has room for.
  Writing an empty value to sub 0 of a PDO mapping object no longer panics.
- Three panics which an SDO client could trigger: a block upload sub-block refused twice in a row,
  the block upload of an empty value, and a read of a PDO mapping entry from an offset above 4.
- A block upload sub-block which the client asks for again is sent again, and the transfer then
  continues after it. It used to be sent a third time, with a CRC which counted it twice.
- With EMCY support, object 0x1014 read right after boot-up gives `0x80 + node ID`, instead of
  0x80 until the next call of `Node::process`.
- EMCY messages, and other messages with the same ID, leave the transmit queue in the order they
  were queued. A later message could overtake an earlier one, so that the last EMCY message received
  could be an error reset while an error was active.
- A heartbeat which is due while the transmit queue is full is sent once there is room, instead of
  being lost. An LSS request received then is answered once there is room.
- An RPDO received while the node is not Operational is no longer applied when the node starts. An
  RPDO received after the start command still is, even if `Node::process` runs after both.
- An RPDO with less data than its mapping needs is ignored as a whole, instead of being applied in
  part and reported to `Callbacks::pdo_received`. A node with EMCY support raises the error 0x8210
  (`emcy_code::PDO_LENGTH`), which takes one entry of `max_active_errors`.
- An object which was removed from the mapping of a TPDO no longer triggers it.
- An NMT command for another node no longer replaces a command for this node which `Node::process` has
  not handled yet.
- SDO block upload:
  - After a lost segment, the transfer resumes with the segment which follows the last one
    acknowledged, instead of repeating segments which the client already has.
  - Values whose length is a multiple of 7 bytes are uploaded. The transfer used to fail with a CRC
    error.
  - The last segment of a value which fills a whole sub-block is flagged as the last one.
  - The node no longer answers the end of the upload with an abort, which the client could take for
    the response to its next request.
  - A client which aborts the upload while the segments are being sent no longer makes the node panic.
- Saving a persisted object longer than 32 bytes, or a persisted boolean, no longer panics.
- Restoring stored objects no longer stops at the first empty string, which lost all the objects
  stored after it.
- Booleans can be read by SDO.
- The stm32l5-minimal and stm32g0-lilos-node examples no longer disable the automatic retransmission
  of CAN frames, which lost every frame that lost arbitration.
- Receiving an RPDO whose mapping count covers an entry which was never written no longer panics.
  The set entries before it are stored and passed to `Callbacks::pdo_received`.
- Deprecation warning from tokio 1.53.3 in the socketcan backend (`AsyncFd::new`).
- Broken intra-doc links.

## v0.0.5 - 2026-09-04

### Added

- `Callbacks::pdo_received` callback with the RPDO slot index and mapping entries
  ([#88](https://github.com/mcbridejc/zencan/pull/88); thanks to @rohel01).
- `ObjectAccess::read_u24` and `ObjectAccess::read_i24` helpers
  ([#88](https://github.com/mcbridejc/zencan/pull/88); thanks to @rohel01).
- `SubInfo::new_boolean` helper in zencan-common ([#77](https://github.com/mcbridejc/zencan/pull/77); thanks
  to @rohel01).

### Changed

- TPDO frames now use the mapped data length instead of always sending eight bytes
  ([#79](https://github.com/mcbridejc/zencan/pull/79)).
- **Breaking:** Rename `SubInfo::new_visibile_str` to `SubInfo::new_visible_str`
  ([#78](https://github.com/mcbridejc/zencan/pull/78)).
- Refresh ESP node example dependencies and add ESP32-C3 / ESP32-C6 target selection
  ([#91](https://github.com/mcbridejc/zencan/pull/91); thanks to @etiennedm).

### Fixed

- Boolean object code generation and construction of `ScalarField<bool>`
  ([#75](https://github.com/mcbridejc/zencan/pull/75)).
- `NodeMbox::store_message` incorrectly returned an error for handled SDO requests and did not call
  `process_notify` ([#83](https://github.com/mcbridejc/zencan/pull/83); thanks to @rohel01).
- Set the NMT state before calling `reset_app` and `reset_comms`, allowing callbacks to restore PDO mappings
  ([#93](https://github.com/mcbridejc/zencan/pull/93)).
- `ConfiguredNodeId::new` now rejects 255 as an invalid configured node ID
  ([#95](https://github.com/mcbridejc/zencan/pull/95)).

## v0.0.4 - 2026-05-08

### Added

- `sync_received` callback (thanks to @rohel1)
- Support for i24 and u24 data types (thanks to @rohel1)

### Changed

- embedded_io bumped from 0.6 to 0.7

### Added

- `sync_received` node callback added (thanks to rohel01)

### Fixed

- Bug sending TPDO on SYNC received (PR #66)
- Unused code warning when num_tdpos or num_rpdos is 0
- TPDO bug where event flags were never cleared causing all TPDOs to be transmitted when any event
  was set
- PDO objects were unwritable when reset_app/reset_comms callback is called
- Objects with `application_callback` failed to compile
- CallbackObject provided no method for registering a callback

## v0.0.3 - 2026-01-20

### Added

- Support for TimeOfDay, TimeDifference, f64, u64, i64 object data types (#42).
- Device config `autostart` field for configuring 0x5000 object default value (#47).

### Fixed

- Fix record sub object accessor/field naming to use decimal instead of hex values (e.g. `get_sub10` instead of `get_suba`).

## v0.0.2 - 2025-12-29

### Added

- Default initialization of PDO configuration in device config (#36)
- Callbacks added for `ResetApp`, `ResetComms`, `EnterPreoperational`, `EnterOperational`,
  `EnterStopped`.
- Support for SDO block upload.

### Changed

- Callbacks restructured to be passed by `Callbacks` object upon Node creation, and to support
  non-static lifetime (#36).
- Outgoing messages are queued and passed via NodeMbox, switching to a "pull" for the application, with a notification callback when new messages are queued.

## v0.0.1 - 2025-10-09

The first release! 

### Added

- Everything! 
