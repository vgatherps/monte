use crate::prelude::*;

pub(crate) const NS_PER_SECOND: u64 = 1_000_000_000;
/// 365-day year in seconds, matching Pendle `MarketMathCore.IMPLIED_RATE_TIME`.
pub(crate) const SECONDS_PER_YEAR: f64 = 31_536_000.0;
pub(crate) const NS_PER_YEAR: f64 = SECONDS_PER_YEAR * (NS_PER_SECOND as f64);

/// Parse required positive integer `expiry_s` (UNIX seconds) and convert to `u64` nanoseconds.
pub(crate) fn required_expiry_ns_param(config: &SignalConfig) -> Result<u64, BuildError> {
    let expiry_s = match config.params.get("expiry_s") {
        Some(value) => {
            value
                .as_u64()
                .filter(|&v| v > 0)
                .ok_or_else(|| BuildError::InvalidField {
                    signal: config.id.clone(),
                    field: "expiry_s".to_owned(),
                    message: "must be a positive integer UNIX timestamp in seconds".to_owned(),
                })?
        }
        None => {
            return Err(BuildError::MissingField {
                signal: config.id.clone(),
                field: "expiry_s".to_owned(),
            });
        }
    };
    expiry_s
        .checked_mul(NS_PER_SECOND)
        .ok_or_else(|| BuildError::InvalidField {
            signal: config.id.clone(),
            field: "expiry_s".to_owned(),
            message: "expiry_s overflows u64 nanoseconds".to_owned(),
        })
}

#[derive(Clone, Copy, Choice)]
enum ExpiryUnit {
    Years,
    Seconds,
}

#[derive(Params)]
struct ExpiryParams {
    #[param(gt = 0, lt = (u64::MAX / NS_PER_SECOND + 1) as f64)]
    expiry_s: u64,
    #[param(default = ExpiryUnit::Years)]
    unit: ExpiryUnit,
}

pub(crate) struct TimeToExpirySignal {
    expiry_ns: u64,
    unit_ns: f64,
}

#[derive(Io)]
pub(crate) struct ExpiryIo<'a> {
    now: Now<'a>,
    remaining: Output<'a, f64>,
}

/// Remaining time until a fixed UNIX expiry, in years or seconds.
#[signal(name = "TimeToExpiry")]
impl TimeToExpirySignal {
    #[init]
    fn init(params: ExpiryParams) -> Result<Self, BuildError> {
        let unit_ns = match params.unit {
            ExpiryUnit::Years => NS_PER_YEAR,
            ExpiryUnit::Seconds => NS_PER_SECOND as f64,
        };
        Ok(Self {
            expiry_ns: params.expiry_s * NS_PER_SECOND,
            unit_ns,
        })
    }

    #[on(now)]
    fn advance(&mut self, io: ExpiryIo<'_>) {
        let now = io.now.ns();
        io.remaining.write_or_invalidate(
            (now != 0 && now < self.expiry_ns)
                .then(|| (self.expiry_ns - now) as f64 / self.unit_ns),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, assert_signal_number_close, signal_config},
    };
    use monte_core::SignalId;
    use serde_json::Value;

    const EXPIRY_S: u64 = 1_801_094_400; // 2027-01-28T00:00:00Z

    #[test]
    fn emits_exact_years_and_seconds_and_invalidates_at_expiry() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "TimeToExpiry:yrs",
                    "TimeToExpiry",
                    vec![("expiry_s", Value::from(EXPIRY_S))],
                ),
                signal_config(
                    "TimeToExpiry:secs",
                    "TimeToExpiry",
                    vec![
                        ("expiry_s", Value::from(EXPIRY_S)),
                        ("unit", Value::String("seconds".to_owned())),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(!graph.is_valid(&SignalId::from("TimeToExpiry:yrs")));
        assert!(!graph.is_valid(&SignalId::from("TimeToExpiry:secs")));

        // Exactly 90.5 days before expiry.
        let delta_s: u64 = 90 * 86_400 + 43_200;
        let t_ns = (EXPIRY_S - delta_s) * NS_PER_SECOND;
        let updates = graph.set_now_ns(t_ns);
        assert_notification(&updates, "TimeToExpiry:yrs");
        assert_notification(&updates, "TimeToExpiry:secs");
        assert_signal_number_close(
            &graph,
            "TimeToExpiry:yrs",
            (delta_s as f64) / SECONDS_PER_YEAR,
        );
        assert_signal_number_close(&graph, "TimeToExpiry:secs", delta_s as f64);

        // At exact expiry: transitions to invalid.
        let at_expiry = graph.set_now_ns(EXPIRY_S * NS_PER_SECOND);
        assert_notification(&at_expiry, "TimeToExpiry:yrs");
        assert_notification(&at_expiry, "TimeToExpiry:secs");
        assert!(!graph.is_valid(&SignalId::from("TimeToExpiry:yrs")));
        assert!(!graph.is_valid(&SignalId::from("TimeToExpiry:secs")));

        // Past expiry: stays invalid without spurious notifications.
        assert!(graph.set_now_ns((EXPIRY_S + 10) * NS_PER_SECOND).is_empty());
    }

    #[test]
    fn rejects_invalid_expiry_and_unit_params() {
        let registry = SignalRegistry::with_builtins();
        for params in [
            vec![],
            vec![("expiry_s", Value::from(0_u64))],
            vec![("expiry_s", Value::from(-10_i64))],
            vec![("expiry_s", Value::from(u64::MAX))],
            vec![
                ("expiry_s", Value::from(EXPIRY_S)),
                ("unit", Value::String("days".to_owned())),
            ],
        ] {
            let err = SignalGraph::from_configs(
                &[signal_config("TimeToExpiry:bad", "TimeToExpiry", params)],
                &registry,
            )
            .unwrap_err();
            assert!(!err.to_string().is_empty());
        }
    }
}
