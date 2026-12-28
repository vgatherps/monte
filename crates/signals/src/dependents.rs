//! The signals to wake when one signal changes.

use crate::{context::is_active_clock, pending::PendingSignals};

/// One signal's direct dependents, by index in topological order. Those with a
/// [`gating_clock`](crate::Signal::gating_clock) are grouped by that clock, so
/// one check skips all of them while it is idle. That matters because a graph
/// can hang hundreds of moving averages of one fast-moving price on one slow
/// clock.
#[derive(Debug, Default)]
pub(crate) struct Dependents {
    ungated: Vec<(usize, u64)>,
    gated: Vec<(usize, Vec<(usize, u64)>)>,
}

impl Dependents {
    /// Dependents must arrive in topological order.
    pub(crate) fn insert(&mut self, dependent: usize, gating_clock: Option<usize>) {
        let group = match gating_clock {
            None => &mut self.ungated,
            Some(clock) => {
                let position = self
                    .gated
                    .iter()
                    .position(|(gate, _)| *gate == clock)
                    .unwrap_or_else(|| {
                        self.gated.push((clock, Vec::new()));
                        self.gated.len() - 1
                    });
                &mut self.gated[position].1
            }
        };
        let (word, bit) = (dependent / 64, 1u64 << (dependent % 64));
        match group.last_mut() {
            Some((last, mask)) if *last == word => *mask |= bit,
            _ => group.push((word, bit)),
        }
    }

    /// Every dependent, whether or not its clock is active.
    pub(crate) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        let gated = self.gated.iter().flat_map(|(_, group)| group);
        self.ungated.iter().chain(gated).flat_map(|&(word, mask)| {
            (0..64).filter(move |bit| mask & (1 << bit) != 0).map(move |bit| word * 64 + bit)
        })
    }

    /// Schedule the dependents that have something to do. `numeric` holds every
    /// signal's current number, NaN when it has none.
    ///
    /// Skipping a dependent because its clock is idle is final only for this
    /// change. If the clock turns on later in the same propagation, that is a
    /// change of its own, which schedules the dependent. The dependent cannot
    /// have run by then, since it comes after its clock in topological order.
    pub(crate) fn schedule(&self, numeric: &[f64], pending: &mut PendingSignals) {
        for &(word, mask) in &self.ungated {
            pending.insert_mask(word, mask);
        }
        for (clock, group) in &self.gated {
            if is_active_clock(numeric[*clock]) {
                for &(word, mask) in group {
                    pending.insert_mask(word, mask);
                }
            }
        }
    }

    /// Wake every dependent on every change, to compare against.
    #[cfg(test)]
    fn ungate(&mut self) {
        for (_, group) in std::mem::take(&mut self.gated) {
            self.ungated.extend(group);
        }
    }
}

#[cfg(test)]
mod tests;
