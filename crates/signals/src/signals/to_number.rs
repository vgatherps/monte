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
        io.value.write_or_invalidate(io.input.get().map(|n| n as f64));
    }
}
