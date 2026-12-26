# EMCY (emergency messages)

A zencan node can report internal errors to the rest of the bus with EMCY messages, the CiA 301
emergency protocol. A node selects EMCY in its device config; nodes without it pay nothing for it,
in RAM or in flash.

## What is implemented

- **Producer only.** A node produces EMCY messages. There is no EMCY consumer in the node
  (object 0x1028 does not exist). Receiving EMCY messages is a client matter, see
  [Receiving EMCY messages](#receiving-emcy-messages).
- **The CiA 301 format**, on classic CAN and on CAN FD alike: COB-ID `0x80 + node ID` by default,
  exactly 8 data bytes. The CAN FD node sends the same 8-byte message, in an 8-byte CAN FD frame.
  The 20-byte EMCY format of CANopen FD is not implemented.
- The standard objects 0x1001 (error register), 0x1003 (pre-defined error field), 0x1014 (COB-ID
  EMCY) and 0x1015 (inhibit time EMCY).

The message layout is:

| Bytes | Content                                                          |
| ----- | ---------------------------------------------------------------- |
| 0–1   | Emergency error code, little endian                              |
| 2     | Error register (object 0x1001)                                   |
| 3–7   | Manufacturer-specific error field, set by the application        |

An error code of class `0x00` (`0x00xx`) means "error reset or no error".

## Model

An *error* is identified by its 16-bit emergency error code, whose class (the high byte) must not
be `0x00`. The application raises an error once and clears it once; in between it is *active*.

- **Raising** an error which is not active adds it to the table of active errors, recomputes the
  error register, and queues one EMCY *record* with the error code, the register and five bytes of
  information. Raising an error which is already active does nothing: an error event is reported
  once.
- **Clearing** an active error removes it, recomputes the register, and queues one record with the
  error code `0x0000`, the new register and no information. Clearing an error which is not active
  does nothing.
- **The error register** is the OR of the register bits given when raising each active error, plus
  bit 0 (generic error) whenever at least one error is active. Bit 6 is reserved and always 0.
- **The records** live in one ring buffer, which is both the transmit queue and the error history
  (object 0x1003). Each record keeps the register value right after the raise or clear which
  created it.

## Device config

EMCY is enabled by an `[emcy]` table in the device config. The table can be empty:

```toml
[emcy]
max_active_errors = 4   # default 8, at least 1
history_size = 8        # default 8, from 1 to 254
inhibit_time = 0        # default 0, in multiples of 100 us
```

- `max_active_errors` is the size of the table of active errors: how many errors can be active at
  the same time.
- `history_size` is the number of records of the ring: the depth of the error history, and the
  number of EMCY messages which can wait for transmission.
- `inhibit_time` is the default value of the inhibit time (object 0x1015).

With the table, objects 0x1003, 0x1014 and 0x1015 are added to the object dictionary, and 0x1001
reports the live error register. Without it, 0x1001 stays the constant 0 it has always been, and
the other three do not exist.

## Using EMCY in the application

The generated module exports the type of the producer as `EmcyState`, and the application reaches
it through the node state:

```rust
use zencan_node::common::protocol::{emcy_code, error_register};

let emcy = zencan::get_od().node_state().emcy();

// Over-temperature detected: report it once
emcy.raise(emcy_code::TEMPERATURE | 0x01, error_register::TEMPERATURE, [0; 5]).ok();

// Later, when the temperature is back in range
emcy.clear(emcy_code::TEMPERATURE | 0x01);
```

- `raise(code, register, info)` returns `Ok(true)` if the error was raised by this call, `Ok(false)`
  if it was already active, and an `EmcyError` if it could not be recorded: `InvalidCode` for a
  class `0x00` code, `TooManyActiveErrors` when the table of active errors is full.
- `clear(code)` returns whether the error was active.
- `clear_all()` clears every active error and queues a single reset record if there was one.
- `is_active(code)` and `error_register()` read the state.
- `zencan_node::common::protocol::error_register` has the bits of the error register of CiA 301
  (`GENERIC`, `CURRENT`, `VOLTAGE`, `TEMPERATURE`, `COMMUNICATION`, `DEVICE_PROFILE`,
  `MANUFACTURER`), and `emcy_code` has the emergency error codes of its table (`TEMPERATURE`,
  `COMMUNICATION`, `HEARTBEAT`, ... down to `DEVICE_SPECIFIC`). They are building blocks: the
  application defines the codes it uses, by adding a detail byte to a class as above.

These methods only update the state, under a critical section, and never transmit. They can be
called from any context, including an interrupt handler.

### Errors raised by the node

The node raises one error itself, `emcy_code::PDO_LENGTH` (0x8210, "PDO not processed due to length
error" in CiA 301), with the communication bit of the error register. It does so when it ignores an
RPDO which has less data than its mapping needs. The first two bytes of information are the number of
the RPDO, from 0, and the length received.

One error stands for all the RPDOs: while it is active, another RPDO which is too short is ignored,
but not reported. The node clears the error once the RPDO which failed last is received with enough
data. The error takes one entry of the table of active errors, so count it in
`max_active_errors`. Applications should leave this code to the node.

## Objects

| Index  | Type            | Access                    | Description                         |
| ------ | --------------- | ------------------------- | ----------------------------------- |
| 0x1001 | u8 VAR          | ro                        | Error register                      |
| 0x1003 | ARRAY of u32    | sub 0 rw, the others ro   | Pre-defined error field (history)   |
| 0x1014 | u32 VAR         | rw                        | COB-ID EMCY                         |
| 0x1015 | u16 VAR         | rw                        | Inhibit time EMCY                   |

### 0x1001 Error register

The live value of the error register, as defined above.

### 0x1003 Pre-defined error field

An array with `history_size` elements of u32.

- Sub 0 is the number of records in the history. Writing 0 clears the history, not the messages
  waiting for transmission; any other value is refused with the abort code *invalid value*.
- Sub n, with 1 the most recent record, is the first four bytes of its EMCY message:
  `code | register << 16 | info[0] << 24`.
- Reading a sub index above the number of records, up to `history_size`, aborts with *no data*;
  a sub index above `history_size` aborts with *sub-index does not exist*.
- The history is not persisted.

### 0x1014 COB-ID EMCY

Bit 31 set means that the EMCY does not exist: nothing is sent. Bits 0–10 are the CAN-ID, and bits
11–30 must be 0. The default is `0x80 + node ID`, valid. A write is refused with *invalid value* if

- it sets any of the bits 11–30,
- the CAN-ID is one of the restricted CAN-IDs of CiA 301, which belong to other services: 0x000–0x07F,
  0x101–0x180, 0x581–0x5FF, 0x601–0x67F, 0x6E0–0x6FF and 0x701–0x7FF, or
- it changes the CAN-ID while the EMCY is valid and stays valid. To change the ID, disable the EMCY,
  write the new ID, and enable it again (or change it in the write which disables it).

A write of the wrong length is refused with the *length too low* or *length too high* abort code.
Disabling the EMCY drops the messages which were waiting; they stay in the history. The object is
persisted only when its value is not the default.

### 0x1015 Inhibit time EMCY

The minimum time between two EMCY messages, in multiples of 100 µs. 0 disables it. It defaults to
the `inhibit_time` of the device config, and is persisted. A new value applies from the next
message on.

### Resets

NMT reset communication and reset application restore 0x1014 and 0x1015 to their defaults. They do
not touch the active errors, the error register or the history.

After such a reset, and until the next call of `Node::process`, the CAN-ID of 0x1014 may be written
freely, so that the reset callbacks can restore a stored value (`restore_stored_objects`). A restore
done at any other time goes through the rule above: a stored CAN-ID which differs from the current
one is refused while the EMCY is valid.

## When messages are sent

Messages are sent by `Node::process`, never by `raise` or `clear`. Whatever the application raised
since the previous call is queued for transmission, oldest first, when all of these hold:

- **The node has a node ID, and is PreOperational or Operational.** Before that, and while the node
  is Stopped, the records wait, and go out once the node is back in one of these states. A node
  without a node ID (LSS not done) sends nothing.
- **The call is not the one which boots the node.** The call of `process` which sends the boot-up
  message sends no EMCY message, so that the boot-up message is the first one on the bus. Records
  raised before that go out on the next call.
- **The COB-ID (0x1014) is valid.** While it is not, no message is queued for transmission.
- **The inhibit time (0x1015) has passed** since the previous EMCY message. Records which wait for
  it are sent by later calls of `process`.
- **The node's transmit queue accepts the message.** If it is full, the record stays queued and is
  tried again on the next call.

If the ring is full of records which have not been sent, a new record overwrites the oldest one,
and the message of the overwritten record is never sent. It is lost from the history too.

## Cost

A node without an `[emcy]` section pays nothing. `NodeState` and `Node` take an `EmcySupport` type
parameter, which defaults to `NoEmcy`, a unit type: the node state grows by no byte, and the code
which sends EMCY messages in `Node::process` is compiled out. Code written before EMCY support
compiles unchanged. In the same change, `Node::process` decodes NMT commands directly, which
removes decoders which were unused from the binary of every node.

A node with `[emcy]` has a static table of `max_active_errors` entries and a ring of
`history_size` records, plus the state of the producer. With the default sizes (8 and 8), enabling
EMCY costs about 4.8 kB of flash and 172 bytes of RAM on `stm32l5-minimal` (thumbv8m), and about
5.1 kB and 176 bytes on `stm32g0-lilos-node` (thumbv6m). This includes `raise` and `clear`, which
the node uses itself.

## Receiving EMCY messages

- **zencan-client** has `EmcyListener`, which wraps any `AsyncCanReceiver` and returns the
  `EmcyMessage` of each EMCY frame, skipping the other frames. `with_node(id)` restricts it to one
  node. `BusManager::emcy_listener()` returns a listener fed by the manager's receiver. Only
  messages on the default COB-IDs, `0x80 + node ID`, are recognized: a node whose 0x1014 was changed
  is not heard.
- **zencan-common** decodes the frames: `ZencanMessage::Emcy(EmcyMessage)` for the standard IDs
  `0x81..=0xFF` (`0x80` stays SYNC).
- **zencandump** prints EMCY messages like the other messages it recognizes. On a CAN FD bus, use
  `--fd`.

```rust
let mut listener = EmcyListener::new(receiver).with_node(5);
loop {
    let emcy = listener.recv().await.unwrap();
    if emcy.is_error_reset() {
        println!("Node {} register is now {:#04X}", emcy.node, emcy.error_register);
    } else {
        println!("Node {} error {:04X}", emcy.node, emcy.error_code);
    }
}
```

## Limits and design decisions

- **A reset frame is sent on every clear**, with the register of the errors which are still active,
  and not only when the last error goes. CiA 301 allows it, and it lets a consumer follow the
  register without tracking the codes. The register is 0 once the last error is gone.
- **Records are snapshots**, taken when the error is raised or cleared. The register in a message
  or in the history is the one of that time, not the current one.
- **The history holds the reset records too**, like the history of CANopenNode. Its entries are
  the first four bytes of the message: the code, the error register, and the first byte of the
  manufacturer-specific field. CiA 301 leaves the upper 16 bits of an entry manufacturer-specific;
  this is the same choice as CANopenNode makes.
- **One ring for the queue and the history.** A burst of more than `history_size` events between
  two calls of `process` loses the oldest messages, and they are missing from the history too. Size
  `history_size` for the bursts of the application.
- **11-bit COB-IDs only.** Extended IDs are not supported: a write to 0x1014 which sets any of the
  bits 11–30 is refused.
- **EMCY frames wait for `Node::process`.** Their latency is that of the call period, and the
  inhibit time cannot be finer than it.
- **Errors and history survive NMT resets**, which only restore 0x1014 and 0x1015. They do not
  survive a reset of the device, since nothing of them is persisted.
- **No consumer, no CAN FD 20-byte format**, as above.
