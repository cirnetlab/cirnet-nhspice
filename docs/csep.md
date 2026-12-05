# CSEP v1 private worker protocol

CIRNET Hardware owns job supervision and capture publication. NHSPICE owns
native execution and serves one negotiated job per worker process on standard
input and output. Standard error carries process diagnostics. CSEP has its own
version independent of ABI 1.0 and package versions.

All integers and IEEE 754 binary64 values are little-endian. Each frame begins
with the following 32-byte header then exactly the declared payload bytes.

| Offset | Type | Field |
| --- | --- | --- |
| 0 | 4 bytes | ASCII `CSEP` |
| 4 | u16 | Version 1 |
| 6 | u8 | Message kind |
| 7 | u8 | Reserved flags, zero |
| 8 | u64 | Run ID |
| 16 | u64 | Generation |
| 24 | u32 | Sequence |
| 28 | u32 | Payload byte length, at most 1 MiB |

| Kind | Direction | Payload |
| --- | --- | --- |
| 1 Hello | Client | u32 capability mask requested |
| 2 HelloAck | Worker | u32 intersection of requested and supported capabilities |
| 3 Job | Client | u32 deck bytes, u32 node bytes, u32 sample budget, u32 analysis, f64 step, f64 stop, then deck bytes and node bytes |
| 4 Cancel | Client | Empty |
| 5 Chunk | Worker | u32 point count, then that many pairs of f64 seconds and f64 volts |
| 6 Terminal | Worker | i32 status, u32 emitted sample count, then optional UTF-8 diagnostic |
| 7 SweepChunk | Worker | u32 point count, then that many triples of f64 axis, real volts, imaginary volts |
| 8 ChannelJob | Client | 48-byte job prefix, deck, source and ordered channel descriptors |
| 9 ChannelChunk | Worker | u32 row count, then for each row f64 axis and one pair of f64 real and imaginary values per channel |
| 10 ModelJob | Client | 32-byte model job prefix, primitive deck, analog descriptors, event descriptors and model placements |
| 11 EventChunk | Worker | u32 event count, then f64 seconds, u8 channel index, u8 state, u8 strength and u8 reserved zero per event |
| 12 ModelTerminal | Worker | i32 status, u32 emitted analog row count, u32 emitted event count, then optional UTF-8 diagnostic |

Hello and HelloAck use zero IDs and sequence. Capability mask bits are
Analog (1), Digital (2), Mixed-Signal (4), Numerical Device (8), Sweep (16)
and Channels (32). Unknown bits and empty Hello masks are rejected. This
candidate negotiates Analog and optionally Sweep or Channels. Both require
Analog. Digital, Mixed-Signal and Numerical Device require the corresponding
verified worker model profile. A zero HelloAck mask ends the connection.

Job requires nonzero Run ID and generation and sequence 0. The available job
analyses are operating point (1) with zero step and stop, and transient (2)
with positive step and stop in seconds. The ASCII deck limit is 64 KiB, output
node 63 bytes and sample budget 100,000. The native standalone input allowlist
also applies. Chunks contain up to 64 real samples, and start at sequence 0.
Terminal takes the next sequence. Diagnostics fit within 1 KiB. Cancel uses
the same IDs and client sequence 1. Clean client EOF after Job cancels; a
truncated control frame or mismatched IDs is a protocol failure.

With Sweep negotiated, Job analysis can also be DC sweep (3) or linear AC (4).
The 32-byte Job prefix is followed by f64 start, u32 source byte length and
u32 AC point count, then the ASCII deck, node and source in that order. DC
selects a named independent voltage or current source, a positive step and zero
AC point count. Its axis is the source value in volts or amps and its imaginary
part is zero. Linear AC uses zero step, an empty source and at least two points.
Its axis is frequency in Hz. Sweep jobs emit SweepChunk with the same sequence,
64-point maximum, terminal framing and cancellation behavior as time jobs.

With Channels negotiated, ChannelJob uses the 48-byte sweep Job prefix with a
u32 channel count at offset 4 in place of the node byte length. After the
prefix come the ASCII deck and source, followed by exactly the requested
descriptors. Each descriptor is a u8 kind, a u8 name length and 1–63 ASCII
letters, digits or underscores. Kind 1 observes a node voltage in volts. Kind
2 observes branch current in amps for a voltage source or inductor, using
the element name including its `V` or `L` prefix. The channel count is 1–16.
OP and transient set the start, source length and AC point count to zero.
DC and AC also require Sweep. The axis is zero for OP, seconds for transient,
the swept source value for DC, and Hz for AC.

ChannelChunk rows retain descriptor order. The imaginary part is zero for
OP, transient and DC. Each chunk contains at most 64 rows and 16,900 payload
bytes. The first chunk has sequence 0. Terminal counts emitted rows and has
the next sequence. Cancellation and provisional result handling follow Job.

### ModelJob

The model transport defines transient and numerical-device operating point
jobs. An event-only request requires Digital and has no analog descriptors.
A request with analog observations and events requires Mixed-Signal. The
numerical-device operating point requires Analog and Numerical Device.

| Offset | Type | Field |
| --- | --- | --- |
| 0 | u32 | Primitive deck byte length, at most 64 KiB |
| 4 | u32 | Solver row budget, 1–100,000, including for event-only jobs |
| 8 | u32 | Digital event budget, 1–100,000 for transient and zero for numerical-device OP |
| 12 | u8 | Analog channel count, 0–16 |
| 13 | u8 | Event channel count, 1–16 for transient and zero for numerical-device OP |
| 14 | u8 | Model placement count, 1–16 |
| 15 | u8 | Profile, 0 for transient, 1 for numerical-device OP |
| 16 | f64 | Transient step in seconds, zero for numerical-device OP |
| 24 | f64 | Transient stop in seconds, zero for numerical-device OP |

The body contains the ASCII primitive deck, the ChannelJob descriptors, the
event channel descriptors and the placements, in that order. The primitive
deck uses the native restricted R/L/C and V/I syntax. Each event descriptor
has a u8 name length and 1–127 ASCII letters, digits, underscores, periods or
colons. Names are unique. The event channel index is its zero-based descriptor
position.

A placement consists of a u8 model identifier, a u8 pin count and that many
little-endian u16 node IDs. Node 0 is ground and other IDs are rendered as
`n{ID}`. Model 1 is the 14-pin educational HC08. Models 2–7 are the two-pin
LED, Clock, Switch, Resistor, Capacitor and Inductor, respectively. Placements
name native instances in request order as `x1`, `x2` and so forth. The first gate
output inside an HC08 at the first placement is `x1.x1.dy`. The worker binds
each identifier to a previously verified resource. The audited v1 catalog order determines slots 1–7. Slot 8 remains reserved for the independently pinned CIDER resource. The client supplies no
source bytes, model paths or code-module paths for a placement.

Numerical-device OP requires one or more placements of model 8, the two-pin
CIDER numerical diode, and at least one analog channel. This profile emits
one analog row at axis zero and no events. Transient jobs use the educational
model profile.

ChannelChunk carries analog observations. EventChunk carries up to 64 events
per frame, with state 0 for low, 1 for high and 2 for unknown. Strength is
separate and uses 0 for strong, 1 for resistive, 2 for high impedance and 3 for
undetermined. Event and analog chunks share a single sequence starting at 0.
Per-channel event timestamps are ordered. ModelTerminal uses the next
sequence and counts the records carried by each chunk kind. Counts and data
remain provisional until a valid successful terminal frame. An event-only
job sends zero analog rows.

Status 0 denotes complete success. Native statuses 1–6 denote invalid,
unsupported, limit, cancelled, failure and exhausted process admission.
Worker statuses 7–10 denote ABI mismatch, containment initialization
failure, protocol error and deadline respectively. Native statuses 11 and 12
report singular and nonconvergent systems. A client validates IDs,
sequences, bounds and the declared total before treating any capture as
complete. Partial chunks are provisional. EOF without a valid success terminal
or a nonzero terminal invalidates the job capture.

The worker publishes the first event immediately. Subsequent events flush at
64 records, at the first solver callback after 5 ms, or at terminal completion.
The worker buffers up to four outbound frames plus the current native chunk
and the frame held by the writer. Pipe backpressure blocks transmission from
the native callback with cancellation and deadline checks, while the control
reader remains independent. An undeliverable terminal is a worker error.
Supervisors enforce their own process deadline and confirm reap. Resource restrictions in this candidate cover the standalone
allowlist and process memory limits. Operating-system file and network
confinement and full Hardware NCAP routing remain qualification gates.
