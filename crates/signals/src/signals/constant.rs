//! `Constant` signal.
//!
//! Parameters:
//! - `value`: numeric value to emit.
//!
//! Behavior:
//! - Always emits `value`.
//! - Starts valid and remains valid.
//! - Has no dependencies or feed subscriptions.

use crate::prelude::*;

#[derive(Params)]
pub(crate) struct ConstantSignal {
    value: f64,
}

#[derive(Io)]
pub(crate) struct ConstantIo<'a> {
    out: Output<'a, f64>,
}

/// A fixed number.
#[signal(name = "Constant", params = Self)]
impl ConstantSignal {
    #[on(startup)]
    fn start(&mut self, io: ConstantIo<'_>) {
        io.out.write(self.value);
    }
}
