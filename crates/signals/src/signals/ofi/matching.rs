//! Trades and book reductions can arrive in either order in one packet.
//! On a match, revise just the affected contributions.
use super::super::passive_flow::PendingLevels;
use super::{Level, apply_power};

#[derive(Clone, Copy, Debug)]
pub(super) struct Removal {
    pub level: Level,
    pub before: f64,
    pub qty: f64,
    pub signed: f64,
    pub wipe: bool,
}

impl Removal {
    pub(super) fn cancels(self) -> [f64; 3] {
        if self.wipe {
            [self.signed, 0., self.signed]
        } else {
            [self.signed, self.signed, 0.]
        }
    }
}

pub(super) fn add<const N: usize>(a: [f64; N], b: [f64; N]) -> [f64; N] {
    std::array::from_fn(|i| a[i] + b[i])
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    // Includes additions for net. Keep the original denominator even if
    // subsequent callbacks change the depth or the rank of this price.
    raw: f64,
    denom: f64,
    fixed: f64,
    outstanding: usize,
}

impl Transition {
    fn value(&self, power: f64) -> f64 {
        if self.denom <= 0. {
            return 0.;
        }
        apply_power(self.raw / self.denom, power)
    }
}

#[derive(Clone, Debug)]
struct Contribution<const N: usize> {
    transition: usize,
    signed: [f64; N],
}

#[derive(Clone, Debug, Default)]
pub(super) struct Packet<const N: usize> {
    // Match the quantity once. Each output keeps its own weighted residual.
    transitions: Vec<[Transition; N]>,
    books: PendingLevels<Contribution<N>>,
    trades: PendingLevels<Contribution<N>>,
}

fn match_levels<const N: usize>(
    pending: &mut PendingLevels<Contribution<N>>,
    level: Level,
    transitions: &mut [[Transition; N]],
    qty: &mut f64,
    before_qty: f64,
    power: f64,
) -> [f64; N] {
    let mut correction = [0.; N];
    pending.consume(level, qty, before_qty, |part, original, remaining| {
        let fraction = (original - remaining) / original;
        let events = &mut transitions[part.transition];
        for ((event, signed), change) in
            events.iter_mut().zip(&mut part.signed).zip(&mut correction)
        {
            if *signed == 0. {
                continue;
            }
            let before = event.value(power);
            let amount = *signed * fraction;
            event.raw -= amount;
            *signed -= amount;
            if remaining == 0. {
                event.outstanding -= 1;
                if event.outstanding == 0 {
                    // Even a rounding residue counts as an event at power=0.
                    event.raw = event.fixed;
                }
            }
            *change += event.value(power) - before;
        }
    });
    correction
}

impl<const N: usize> Packet<N> {
    pub(super) fn is_empty(&self) -> bool {
        self.transitions.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.transitions.clear();
        self.books.clear();
        self.trades.clear();
    }

    // Inline to specialize the selection function for each removal.
    #[inline(always)]
    pub(super) fn book(
        &mut self,
        removals: &[Removal],
        select: fn(Removal) -> [f64; N],
        raw: [f64; N],
        fixed: f64,
        denom: f64,
        power: f64,
        paired: Option<Level>,
    ) -> [f64; N] {
        let mut events = raw.map(|raw| Transition {
            raw,
            fixed,
            denom,
            outstanding: 0,
        });
        let mut correction = [0.; N];
        for &removal in removals {
            let mut qty = removal.qty;
            let linked = Some(removal.level) == paired;
            let mut signed = select(removal);
            if !linked && !self.trades.is_empty() {
                correction = add(
                    correction,
                    match_levels(
                        &mut self.trades,
                        removal.level,
                        &mut self.transitions,
                        &mut qty,
                        removal.before,
                        power,
                    ),
                );
                let fraction = qty / removal.qty;
                for (event, amount) in events.iter_mut().zip(&mut signed) {
                    let residual = *amount * fraction;
                    event.raw -= *amount - residual;
                    *amount = residual;
                }
            }
            if qty == 0. {
                continue;
            }
            for (event, amount) in events.iter_mut().zip(signed) {
                event.outstanding += usize::from(amount != 0.);
            }
            self.books.push(
                removal.level,
                linked,
                removal.before,
                qty,
                Contribution {
                    transition: self.transitions.len(),
                    signed,
                },
            );
        }
        for event in &mut events {
            if event.outstanding == 0 {
                event.raw = fixed;
            }
        }
        self.transitions.push(events);
        add(correction, Self::values(events, power))
    }

    pub(super) fn match_book(&mut self, level: Level, qty: &mut f64, power: f64) -> [f64; N] {
        match_levels(
            &mut self.books,
            level,
            &mut self.transitions,
            qty,
            0.,
            power,
        )
    }

    pub(super) fn provisional(
        &mut self,
        level: Level,
        qty: f64,
        signed: [f64; N],
        denom: f64,
        power: f64,
    ) -> [f64; N] {
        let events = signed.map(|raw| Transition {
            raw,
            fixed: 0.,
            denom,
            outstanding: usize::from(raw != 0.),
        });
        self.trades.push(
            level,
            false,
            qty,
            qty,
            Contribution {
                transition: self.transitions.len(),
                signed,
            },
        );
        self.transitions.push(events);
        Self::values(events, power)
    }

    fn values(events: [Transition; N], power: f64) -> [f64; N] {
        // Equal amounts share the same denominator and power, so compute them once.
        let total = events[0].value(power);
        events.map(|e| {
            if e.raw == events[0].raw {
                total
            } else {
                e.value(power)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::Side;
    use proptest::prelude::*;
    use rustc_hash::FxHashMap;
    use std::collections::VecDeque;
    proptest! {
        // Compare lazy indexing and direct paired fills against eager per-price
        // queues, including partial matches, new entries after a drain and resets.
        #[test]
        fn matching_preserves_queue_order(
            operations in prop::collection::vec((0u8..12, 0u8..4, 1u8..8), 1..128)
        ) {
            let mut pending = PendingLevels::default();
            let mut events = Vec::new();
            let mut expected = FxHashMap::<Level, VecDeque<(usize, f64)>>::default();
            for (op, price, size) in operations {
                let level = Level::new(Side::Sell, f64::from(price) + 1.);
                let mut qty = f64::from(size);
                if op == 0 {
                    pending.clear();
                    events.clear();
                    expected.clear();
                } else if op <= 6 {
                    let linked = op >= 5;
                    let index = events.len();
                    let queue = expected.entry(level).or_default();
                    if linked {
                        queue.push_front((index, qty));
                    } else {
                        queue.push_back((index, qty));
                    }
                    // A distinct weight makes the order of consumption observable.
                    let signed = qty * (index + 1) as f64;
                    events.push([Transition { raw: signed, fixed: 0., denom: 1., outstanding: 1 }]);
                    pending.push(level, linked, qty, qty, Contribution { transition: index, signed: [signed] });
                } else {
                    let mut remaining = qty;
                    let mut correction = 0.;
                    let queue = expected.entry(level).or_default();
                    while remaining > 0. {
                        let Some((index, available)) = queue.front_mut() else { break; };
                        let matched = remaining.min(*available);
                        correction -= matched * (*index + 1) as f64;
                        remaining -= matched;
                        *available -= matched;
                        if *available == 0. { queue.pop_front(); }
                    }
                    let [actual] = match_levels(&mut pending, level, &mut events, &mut qty, 0., 1.);
                    prop_assert_eq!(qty, remaining);
                    prop_assert!((actual - correction).abs() < 1e-9);
                }
            }
        }
    }
}
