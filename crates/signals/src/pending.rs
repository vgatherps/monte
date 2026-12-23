//! The signals a propagation still has to run, by index in topological order.

use crate::SignalUpdate;

/// Old-style signals receive separate callbacks for value and validity changes.
#[derive(Clone, Copy, Default)]
pub(super) struct Reasons {
    value: u64,
    validity: u64,
}

impl Reasons {
    #[inline]
    pub(super) fn add(&mut self, mask: u64, update: SignalUpdate) {
        if update.value_dirty {
            self.value |= mask;
        }
        if update.validity_changed {
            self.validity |= mask;
        }
    }

    #[inline]
    pub(super) fn take(&mut self, index: usize) -> SignalUpdate {
        let bit = 1u64 << (index % 64);
        let update = SignalUpdate {
            value_dirty: self.value & bit != 0,
            validity_changed: self.validity & bit != 0,
        };
        self.value &= !bit;
        self.validity &= !bit;
        update
    }
}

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

    #[inline(always)]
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

    /// The caller returns any bits above the cutoff after it drains the word.
    pub(super) fn take_word(&mut self, through: usize) -> Option<(usize, u64)> {
        if self.first()? > through {
            return None;
        }
        let bits = std::mem::take(&mut self.words[self.cursor]);
        self.len -= bits.count_ones() as usize;
        Some((self.cursor, bits))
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

    mod prop_tests {
        use super::PendingSignals;
        use proptest::prelude::*;
        use std::collections::BTreeSet;

        #[derive(Clone, Debug)]
        enum Op {
            Insert(usize),
            Remove(usize),
            PopFirst,
        }

        fn op_strategy() -> impl Strategy<Value = Op> {
            prop_oneof![
                4 => (0usize..8192).prop_map(Op::Insert),
                3 => (0usize..8192).prop_map(Op::Remove),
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
