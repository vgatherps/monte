# Now

Reads the timestamp of the current packet, time-clock event or signal sampling
`ClockSampler` tick in integer nanoseconds. Rust handlers can read the same
value directly with `io.now.ns()` on a `Now` field.

- **Feed subscription:** none (updated by the runtime before each event)
- **Impulse:** no

## Parameters

None.

## Behavior And Validity

- Starts invalid until the first event is applied.
- Updates before each event is applied and holds through the event's tail, so
  every callback for a single packet reads the same value.
- Live, a packet's `now_ns` is the time the strategy process received it.
- Sample `Now()` directly to keep every nanosecond. In arithmetic, Python
  inserts `ToNumber`, which rounds current epoch timestamps to the nearest
  multiple of 256 ns. Its readers run for every new timestamp, even when two
  round to the same number.

## Python Usage

```python
from monte.signals import Now

now_ns = Now()
```

## Related Signals

- [`TimeClock`](time-clock.md): fixed-interval periodic clock pulses.
- [`Hold`](hold.md): latch `Now()` on a trigger to record the timestamp of the
  last event (for example, last trade time).
