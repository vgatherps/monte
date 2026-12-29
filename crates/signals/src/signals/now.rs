use crate::prelude::*;

#[derive(Default)]
pub(crate) struct NowSignal;

#[derive(Io)]
pub(crate) struct NowIo<'a> {
    now: Now<'a>,
    timestamp: Output<'a, i128>,
}

/// Timestamp of the current packet or clock event in integer nanoseconds.
#[signal(name = "Now")]
impl NowSignal {
    #[on(now)]
    fn advance(&mut self, io: NowIo<'_>) {
        io.timestamp.write(io.now.ns().into());
    }
}
#[cfg(test)]
mod tests {
    use crate::{
        SignalGraph, SignalRegistry, SignalValue,
        test_support::{apply_book, assert_notification, signal_config},
    };
    use monte_core::SignalId;
    use serde_json::Value;

    fn now_runtime() -> SignalGraph {
        SignalGraph::from_configs(
            &[
                signal_config("Now", "Now", vec![]),
                signal_config("ns", "ToNumber", vec![("input", "Now".into())]),
                signal_config(
                    "Expression:now_ms",
                    "Expression",
                    vec![
                        ("expression", Value::String("s0 / 1000000".to_owned())),
                        ("signals", Value::from(vec!["ns"])),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    fn now_value(runtime: &SignalGraph) -> Option<SignalValue> {
        runtime.signal_value(&SignalId::from("Now"))
    }

    #[test]
    fn now_starts_invalid_and_follows_set_now_ns() {
        let mut runtime = now_runtime();
        assert!(!runtime.is_valid(&SignalId::from("Now")));
        assert!(!runtime.is_valid(&SignalId::from("Expression:now_ms")));

        let updates = runtime.set_now_ns(1_792_421_221_000_000_123);
        assert_notification(&updates, "Now", true, true);
        assert_notification(&updates, "Expression:now_ms", true, true);
        assert_eq!(
            now_value(&runtime),
            Some(SignalValue::Integer(1_792_421_221_000_000_123))
        );
        assert_eq!(runtime.now_ns(), 1_792_421_221_000_000_123);
        assert_eq!(runtime.signal_value(&"Expression:now_ms".into()), Some((1_792_421_221_000_000_123_u64 as f64 / 1e6).into()));
        // Two different timestamps can have the same nearest f64. A clock input still ticks.
        let updates = runtime.set_now_ns(1_792_421_221_000_000_124);
        assert_notification(&updates, "Now", true, false);
        assert_notification(&updates, "ns", true, false);
        assert!(runtime.set_now_ns(1_792_421_221_000_000_124).is_empty());
    }

    #[test]
    fn now_holds_through_the_packet_tail() {
        let mut runtime = now_runtime();
        runtime.set_now_ns(5_000);

        assert!(runtime.set_now_ns(5_000).is_empty());
        apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        runtime.on_before_end_of_packet();
        runtime.on_after_packet();

        assert_eq!(runtime.now_ns(), 5_000);
        assert_eq!(now_value(&runtime), Some(SignalValue::Integer(5_000)));
    }

    #[test]
    fn now_advances_on_time_clock_and_holds_through_cleanup() {
        let mut runtime = now_runtime();
        runtime.set_now_ns(5_000);

        let updates = runtime.on_time_clock(100_000_000, &[]);
        assert_notification(&updates, "Now", true, false);
        assert_eq!(now_value(&runtime), Some(SignalValue::Integer(100_000_000)));

        assert!(runtime.on_after_packet().is_empty());
        assert_eq!(runtime.now_ns(), 100_000_000);
        assert_eq!(now_value(&runtime), Some(SignalValue::Integer(100_000_000)));
    }
}
