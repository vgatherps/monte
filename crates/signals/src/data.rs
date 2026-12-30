//! Signal nodes and output values, each in one block addressed by byte offset.
use crate::ValueRef;
use crate::author::PortType;
use std::alloc::Layout;
use std::marker::PhantomData;
use std::mem::MaybeUninit;

#[repr(align(64))]
#[expect(dead_code, reason = "only its size and alignment matter")]
struct Block([MaybeUninit<u8>; 64]);

/// Values of mixed types, packed in the order they are added.
#[derive(Default)]
pub(crate) struct Arena {
    blocks: Vec<Block>,
    len: usize,
    drops: Vec<(u32, unsafe fn(*mut u8))>,
    /// The values may not be `Send`, and their types are erased.
    not_send: PhantomData<*mut u8>,
}

impl Arena {
    /// Adding a value can move the block, so take this once the arena is complete.
    pub fn base(&mut self) -> *mut u8 {
        self.blocks.as_mut_ptr().cast()
    }

    fn reserve(&mut self, layout: Layout) -> u32 {
        assert!(layout.align() <= align_of::<Block>());
        let offset = self.len.next_multiple_of(layout.align());
        self.len = offset + layout.size();
        assert!(
            u32::try_from(self.len).is_ok(),
            "signal arena exceeds 32-bit offsets"
        );
        self.blocks
            .resize_with(self.len.div_ceil(64), || Block([MaybeUninit::uninit(); 64]));
        offset as u32
    }

    pub fn push<T: 'static>(&mut self, value: T) -> u32 {
        let offset = self.reserve(Layout::new::<T>());
        // SAFETY: reserve gave this value its own aligned bytes.
        unsafe { self.base().add(offset as usize).cast::<T>().write(value) };
        if std::mem::needs_drop::<T>() {
            // SAFETY: called once, on the T written above.
            self.drops
                .push((offset, |p| unsafe { p.cast::<T>().drop_in_place() }));
        }
        offset
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        let base = self.base();
        for (offset, drop) in std::mem::take(&mut self.drops) {
            // SAFETY: push recorded this offset with its value's own drop.
            unsafe { drop(base.add(offset as usize)) };
        }
    }
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct OutputBits {
    pub(crate) valid: u64,
    pub(crate) written: u64,
}

pub(crate) struct Data {
    pub arena: Arena,
    pub offsets: Vec<u32>,
    pub types: Vec<PortType>,
    pub bits: Vec<OutputBits>,
}

#[inline(always)]
pub(crate) fn bit(i: usize) -> u64 {
    1 << (i % 64)
}

impl Data {
    pub fn new(types: Vec<PortType>) -> Self {
        let mut arena = Arena::default();
        let offsets = types
            .iter()
            .map(|ty| match ty {
                PortType::Number => arena.push(f64::NAN),
                PortType::Integer => arena.push(0i128),
                PortType::Text => arena.push(String::new()),
                PortType::Named(ty) => (ty.allocate)(&mut arena),
            })
            .collect();
        let words = types.len().div_ceil(64);
        Self {
            arena,
            offsets,
            types,
            bits: vec![OutputBits::default(); words],
        }
    }

    pub fn is_valid(&self, i: usize) -> bool {
        self.bits[i / 64].valid & bit(i) != 0
    }

    pub fn column(&self, i: usize) -> Option<ValueRef<'_>> {
        if !self.is_valid(i) {
            return None;
        }
        // SAFETY: new stored a value of this type at this offset, and
        // the borrow prevents dispatch until the caller finishes reading.
        unsafe {
            let ptr = self
                .arena
                .blocks
                .as_ptr()
                .cast::<u8>()
                .add(self.offsets[i] as usize);
            match self.types[i] {
                PortType::Named(_) => None,
                PortType::Number => Some(ValueRef::Number(*ptr.cast::<f64>())),
                PortType::Integer => Some(ValueRef::Integer(*ptr.cast::<i128>())),
                PortType::Text => Some(ValueRef::Text(&*ptr.cast::<String>())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn values_stay_aligned_as_the_arena_grows_and_each_drops_once() {
        #[repr(align(64))]
        struct Count(Rc<Cell<u32>>);
        impl Drop for Count {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let drops = Rc::new(Cell::new(0));
        let mut arena = Arena::default();
        arena.push(());
        arena.push(1u8);
        let text = arena.push("kept".to_owned());
        let counts = [(); 20].map(|()| arena.push(Count(drops.clone())));
        let base = arena.base();
        assert!(
            counts
                .iter()
                .all(|&at| (base.addr() + at as usize).is_multiple_of(64))
        );
        // SAFETY: push returned this offset for a String.
        unsafe { assert_eq!(*base.add(text as usize).cast::<String>(), "kept") };
        assert_eq!(drops.get(), 0);
        drop(arena);
        assert_eq!(drops.get(), 20);
    }
}
