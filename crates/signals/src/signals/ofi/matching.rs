//! Trades and book reductions can arrive in either order in one packet.
//! On a match, revise just the affected contributions.
use super::{Side, apply_power};
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;

// Feed levels are compared by exact price. Valid prices are finite and positive.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Level {
    bid: bool,
    price: u64,
}

impl Level {
    pub(super) fn new(resting: Side, price: f64) -> Self {
        Self {
            bid: resting == Side::Buy,
            price: price.to_bits(),
        }
    }

    pub(super) fn execution(taker: Side, price: f64) -> Self {
        Self {
            bid: taker == Side::Sell,
            price: price.to_bits(),
        }
    }
}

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
struct Pending<const N: usize> {
    level: Level,
    linked: bool,
    next: usize,
    before: f64,
    transition: usize,
    qty: f64,
    signed: [f64; N],
}

#[derive(Clone, Debug, Default)]
pub(super) struct Packet<const N: usize> {
    // Match the quantity once. Each output keeps its own weighted residual.
    transitions: Vec<[Transition; N]>,
    books: PendingLevels<N>,
    trades: PendingLevels<N>,
}

// Append in callback order. Most packets have only one kind of update, so
// build price queues only when an opposite update actually needs a match.
// Indices into one reusable buffer avoid allocating a deque per price.
#[derive(Clone, Debug, Default)]
struct PendingLevels<const N: usize> {
    parts: Vec<Pending<N>>,
    indexed: usize,
    queues: FxHashMap<Level, Queue>,
}

#[derive(Clone, Debug)]
struct Queue {
    head: usize,
    tail: usize,
}

const END: usize = usize::MAX;

impl<const N: usize> PendingLevels<N> {
    fn clear(&mut self) {
        self.parts.clear();
        self.indexed = 0;
        self.queues.clear();
    }

    fn index_new(&mut self) {
        for i in self.indexed..self.parts.len() {
            match self.queues.entry(self.parts[i].level) {
                Entry::Vacant(slot) => {
                    slot.insert(Queue { head: i, tail: i });
                }
                Entry::Occupied(mut slot) => {
                    let q = slot.get_mut();
                    if self.parts[i].linked {
                        self.parts[i].next = q.head;
                        q.head = i;
                    } else {
                        self.parts[q.tail].next = i;
                        q.tail = i;
                    }
                }
            }
        }
        self.indexed = self.parts.len();
    }

    fn consume(
        &mut self,
        level: Level,
        transitions: &mut [[Transition; N]],
        qty: &mut f64,
        before: f64,
        power: f64,
    ) -> [f64; N] {
        if self.parts.is_empty() || *qty == 0. {
            return [0.; N];
        }
        let mut correction = [0.; N];
        // A TradeOrder delivers its print immediately after its reduction.
        // Handle that pair directly, keeping any dust at the front of its queue.
        if self.indexed < self.parts.len()
            && let Some(last) = self.parts.last_mut()
            && last.linked
            && last.level == level
        {
            correction = last.consume(transitions, qty, before, power);
            if last.qty == 0. {
                self.parts.pop();
            }
            if *qty == 0. {
                return correction;
            }
        }
        self.index_new();
        if let Some(q) = self.queues.get_mut(&level) {
            while *qty > 0. {
                let part = &mut self.parts[q.head];
                correction = add(correction, part.consume(transitions, qty, before, power));
                if part.qty > 0. {
                    break;
                }
                if part.next == END {
                    self.queues.remove(&level);
                    break;
                }
                q.head = part.next;
            }
        }
        correction
    }
}

// Subtracting two displayed quantities can lose precision at the scale of
// the original level. Avoid amplifying those few ulps with power=0 or 0.5.
pub(super) fn consume_quantity(a: &mut f64, b: &mut f64, before: f64) {
    if (*a - *b).abs() <= 4. * f64::EPSILON * before {
        *a = 0.;
        *b = 0.;
    } else {
        let matched = a.min(*b);
        *a -= matched;
        *b -= matched;
    }
}

impl<const N: usize> Pending<N> {
    // Recompute the original transition's signed power on the residual.
    fn consume(
        &mut self,
        transitions: &mut [[Transition; N]],
        qty: &mut f64,
        before_qty: f64,
        power: f64,
    ) -> [f64; N] {
        let original = self.qty;
        consume_quantity(&mut self.qty, qty, self.before.max(before_qty));
        let fraction = (original - self.qty) / original;
        let events = &mut transitions[self.transition];
        std::array::from_fn(|i| {
            let signed = &mut self.signed[i];
            let event = &mut events[i];
            let before = event.value(power);
            let amount = *signed * fraction;
            event.raw -= amount;
            *signed -= amount;
            if self.qty == 0. && amount != 0. {
                event.outstanding -= 1;
                if event.outstanding == 0 {
                    // Even a rounding residue counts as an event at power=0.
                    event.raw = event.fixed;
                }
            }
            event.value(power) - before
        })
    }
}

impl<const N: usize> Packet<N> {
    pub(super) fn clear(&mut self) {
        self.transitions.clear();
        self.books.clear();
        self.trades.clear();
    }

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
            if !linked && !self.trades.parts.is_empty() {
                correction = add(
                    correction,
                    self.trades.consume(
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
            self.books.parts.push(Pending {
                level: removal.level,
                linked,
                next: END,
                before: removal.before,
                transition: self.transitions.len(),
                qty,
                signed,
            });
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
        self.books
            .consume(level, &mut self.transitions, qty, 0., power)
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
        self.trades.parts.push(Pending {
            level,
            linked: false,
            next: END,
            before: qty,
            transition: self.transitions.len(),
            qty,
            signed,
        });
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
    use proptest::prelude::*;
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
                    pending.parts.push(Pending {
                        level, linked, next: END, before: qty, transition: index, qty, signed: [signed],
                    });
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
                    let [actual] = pending.consume(level, &mut events, &mut qty, 0., 1.);
                    prop_assert_eq!(qty, remaining);
                    prop_assert!((actual - correction).abs() < 1e-9);
                }
            }
        }
    }
}
