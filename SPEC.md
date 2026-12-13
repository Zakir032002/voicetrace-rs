# Day 1 contract

A is already playing on a known connection generation and stream, with
checkpoint a1 pending. Interruption invalidates A and its checkpoint and emits
CancelA followed by one RequestClear. The request itself is a decision output.
An adapter supplies a separate ClearWritten receipt after a successful write,
or ClearWriteFailed on failure. Duplicate interrupts coalesce while that
clear is outstanding, including while it is being written. After confirmation,
another interrupt in the active session returns SecondCycleUnsupported.
Terminal sessions are inert for valid timestamps.

All events carry a Tick in integer microseconds. Equal ticks follow submission
order. A backward tick returns a typed error. A write receipt that would
overflow the deadline calculation also returns a typed error. Errors leave
the state and last accepted tick unchanged.

A successful clear receipt arms a 120,000 µs deadline relative to the receipt.
Duplicate and unsolicited receipts are ignored. The first ClearedAudio event
from the current generation and stream, ordered after that receipt and
strictly before the deadline, confirms the clear. Stale, unsolicited and
duplicate acknowledgements have no effect. Confirmation removes the timer
even when B remains unready. Markers are playback checkpoints. A matching a1
can be observed while A is active and is retired when A is interrupted.

B readiness after interruption is retained, including while the write is in
flight. Readiness before interruption and readiness for A have no effect.
The eager control requires readiness and a successful write receipt. The
gated policy also requires confirmation. Each emits StartB once at the first
event where its conditions hold. The simulation records a separate successful
B write immediately after StartB. Network delivery and playback are outside
this contract.

An armed timer expires before processing any event at or beyond its deadline.
ClearTimeout and End are stamped at the logical deadline, even on a jump.
Close or a failed outstanding clear write ends the attempt immediately.
None of these terminal states permit a later B start.

The fixture driver precomputes scripted readiness times. It schedules each
acknowledgement only after observing RequestClear and supplying the synthetic
receipt. A same-tick zero-delay readiness follows that receipt. It feeds inputs
in order and always advances to the stop tick. Reports show times relative to
interruption. The decision engine has access to the current input and its
prior state only.
