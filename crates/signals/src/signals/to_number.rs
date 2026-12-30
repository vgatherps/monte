use crate::prelude::*;

#[derive(Default)]
pub(crate) struct ToNumberSignal;

#[derive(Io)]
pub(crate) struct ToNumberIo<'a> {
    input: Input<'a, i128>,
    value: Output<'a, f64>,
}

/// Convert an exact integer to a floating-point number for arithmetic.
#[signal(name = "ToNumber")]
impl ToNumberSignal {
    #[on(change, cleanup)]
    fn convert(&mut self, io: ToNumberIo<'_>) {
        // Different integers can round to the same f64. Readers still need to see each change.
        io.value
            .write_or_invalidate_noeq(io.input.get().map(|n| n as f64));
    }
}
