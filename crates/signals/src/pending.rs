//! The signals a propagation still has to run, by index in topological order.

/// A set of signal indices that yields its smallest first, as the
/// `BTreeSet<usize>` it replaces did. A graph holds one per kind of pending
/// change and reuses it for every event, so propagating an update allocates
/// nothing once the set has grown to the graph's size: most replayed updates
/// run a propagation, and two new sets each was a large share of replay's
/// allocations.
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingSignals {
    words: Vec<u64>,
    len: usize,
    // No word below this one contains a pending index.
    cursor: usize,
}

impl PendingSignals {
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn insert(&mut self, index: usize) {
        self.insert_mask(index / 64, 1u64 << (index % 64));
    }

    pub(crate) fn insert_mask(&mut self, word: usize, mask: u64) {
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.cursor = if self.len == 0 { word } else { self.cursor.min(word) };
        let bits = &mut self.words[word];
        self.len += (mask & !*bits).count_ones() as usize;
        *bits |= mask;
    }

    /// Whether `index` was in the set.
    pub(crate) fn remove(&mut self, index: usize) -> bool {
        let (word, bit) = (index / 64, 1u64 << (index % 64));
        match self.words.get_mut(word) {
            Some(bits) if *bits & bit != 0 => {
                *bits &= !bit;
                self.len -= 1;
                true
            }
            _ => false,
        }
    }

    /// Move every index in `other` into this set, leaving `other` empty.
    pub(crate) fn append(&mut self, other: &mut Self) {
        if !other.is_empty() {
            for word in other.cursor..other.words.len() {
                let mask = std::mem::take(&mut other.words[word]);
                if mask != 0 {
                    self.insert_mask(word, mask);
                }
            }
            other.len = 0;
        }
        other.cursor = 0;
    }

    pub(crate) fn first(&mut self) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        while self.words[self.cursor] == 0 {
            self.cursor += 1;
        }
        Some(self.cursor * 64 + self.words[self.cursor].trailing_zeros() as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::PendingSignals;
    use std::collections::BTreeSet;

    #[test]
    fn yields_indices_in_order_like_a_btree_set() {
        let mut pending = PendingSignals::default();
        let mut expected = BTreeSet::new();
        for index in [130, 3, 64, 3, 0, 63, 200, 65] {
            pending.insert(index);
            expected.insert(index);
        }
        assert!(!pending.remove(5));
        assert!(!pending.remove(10_000));
        let mut popped = Vec::new();
        while let Some(index) = pending.first() {
            assert!(pending.remove(index));
            popped.push(index);
            if index == 63 {
                // An index inserted mid-propagation below the cursor is still
                // yielded next.
                pending.insert(1);
                expected.insert(1);
            }
        }
        assert!(pending.is_empty());
        let mut expected_order: Vec<_> = expected.into_iter().filter(|i| *i != 1).collect();
        let at = expected_order.iter().position(|i| *i == 63).unwrap() + 1;
        expected_order.insert(at, 1);
        assert_eq!(popped, expected_order);
    }

    #[test]
    fn overlapping_masks_schedule_each_index_once() {
        let mut pending = PendingSignals::default();
        pending.insert_mask(2, 0b101);
        pending.insert_mask(2, 0b110);
        pending.insert(129);
        for index in 128..=130 {
            assert_eq!(pending.first(), Some(index));
            assert!(pending.remove(index));
        }
        assert!(pending.is_empty());
    }

    #[test]
    fn append_moves_every_index_and_empties_the_other() {
        let mut values = PendingSignals::default();
        let mut validities = PendingSignals::default();
        values.insert(2);
        values.insert(70);
        validities.insert(2);
        validities.insert(5);
        validities.insert(300);
        values.append(&mut validities);
        assert!(validities.is_empty());
        assert_eq!(validities.first(), None);
        let mut popped = Vec::new();
        while let Some(index) = values.first() {
            values.remove(index);
            popped.push(index);
        }
        assert_eq!(popped, vec![2, 5, 70, 300]);
    }

    #[test]
    fn cutoff_leaves_high_indices_pending_across_lower_inserts_and_append() {
        let mut values = PendingSignals::default();
        let mut validities = PendingSignals::default();
        values.insert(1);
        values.insert(5000);
        validities.insert(6000);
        assert_eq!(
            crate::SignalGraph::pop_next_dependency_up_to(&mut values, &mut validities, 64),
            Some((1, true, false))
        );
        assert_eq!(
            crate::SignalGraph::pop_next_dependency_up_to(&mut values, &mut validities, 64),
            None
        );
        values.insert(300);
        validities.insert(300);
        validities.insert(150);
        values.append(&mut validities);
        validities.insert(65);
        for expected in [
            (65, false, true),
            (150, true, false),
            (300, true, false),
            (5000, true, false),
            (6000, true, false),
        ] {
            assert_eq!(
                crate::SignalGraph::pop_next_dependency_up_to(&mut values, &mut validities, usize::MAX),
                Some(expected)
            );
        }
        assert!(values.is_empty());
        assert!(validities.is_empty());
    }

    mod prop_tests {
        use super::PendingSignals;
        use proptest::prelude::*;
        use std::collections::BTreeSet;

        #[derive(Clone, Debug)]
        enum Op {
            Insert(usize),
            Remove(usize),
            Append(Vec<usize>),
            PopFirst,
        }

        fn op_strategy() -> impl Strategy<Value = Op> {
            prop_oneof![
                4 => (0usize..8192).prop_map(Op::Insert),
                3 => (0usize..8192).prop_map(Op::Remove),
                2 => prop::collection::vec(0usize..8192, 0..16).prop_map(Op::Append),
                3 => Just(Op::PopFirst),
            ]
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(256))]

            #[test]
            fn matches_btreeset_across_random_operations(
                ops in prop::collection::vec(op_strategy(), 1..=80),
            ) {
                let mut pending = PendingSignals::default();
                let mut model = BTreeSet::new();
                for op in ops {
                    match op {
                        Op::Insert(i) => {
                            pending.insert(i);
                            model.insert(i);
                        }
                        Op::Remove(i) => {
                            prop_assert_eq!(pending.remove(i), model.remove(&i));
                        }
                        Op::Append(indices) => {
                            let mut other = PendingSignals::default();
                            for i in indices {
                                other.insert(i);
                                model.insert(i);
                            }
                            pending.append(&mut other);
                            prop_assert!(other.is_empty());
                            prop_assert_eq!(other.first(), None);
                        }
                        Op::PopFirst => {
                            let got = pending.first();
                            let expected = model.first().copied();
                            prop_assert_eq!(got, expected);
                            if let Some(i) = got {
                                prop_assert!(pending.remove(i));
                                prop_assert!(model.remove(&i));
                            }
                        }
                    }
                    prop_assert_eq!(pending.is_empty(), model.is_empty());
                    prop_assert_eq!(pending.first(), model.first().copied());
                }
            }
        }
    }
}
