//! Fixed addresses for the lifetime of a graph. Only the builder can add fields.
use crate::author::PortType;
use crate::{SignalRef, ValueRef};
use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::ptr::NonNull;

struct Allocation(NonNull<u8>, Layout);

impl Drop for Allocation {
    fn drop(&mut self) {
        if self.1.size() != 0 {
            // SAFETY: this allocation owns the original pointer and layout.
            unsafe { dealloc(self.0.as_ptr(), self.1) };
        }
    }
}

struct Field(NonNull<u8>, unsafe fn(*mut u8));

impl Drop for Field {
    fn drop(&mut self) {
        // SAFETY: registered only after initialization, with this field's type.
        unsafe { (self.1)(self.0.as_ptr()) };
    }
}

pub(crate) struct Arena {
    // Drop fields in insertion order before freeing the block, including on unwind.
    fields: Vec<Field>,
    block: Allocation,
}

impl Arena {
    pub fn base(&self) -> *mut u8 { self.block.0.as_ptr() }
}

type Initialize = Box<dyn FnOnce(&mut Arena)>;

pub(crate) struct Builder {
    layout: Layout,
    init: Vec<Initialize>,
}

impl Builder {
    pub fn new() -> Self { Self { layout: Layout::new::<()>(), init: Vec::new() } }

    fn reserve(&mut self, layout: Layout) -> u32 {
        let (extended, offset) = self.layout.extend(layout).expect("signal arena too large");
        assert!(extended.size() < u32::MAX as usize, "signal arena exceeds 32-bit offsets");
        self.layout = extended;
        offset as u32
    }

    pub fn push<T: 'static>(&mut self, value: T) -> u32 {
        let offset = self.reserve(Layout::new::<T>());
        self.init.push(Box::new(move |arena| {
            // SAFETY: reserve assigned this aligned, disjoint range for exactly one T.
            let ptr = unsafe { arena.block.0.add(offset as usize).cast::<T>() };
            // SAFETY: this field is vacant and owned by the arena.
            unsafe { ptr.write(value) };
            if std::mem::needs_drop::<T>() {
                arena.fields.push(Field(ptr.cast(), |p| {
                    // SAFETY: paired with the write above and called exactly once.
                    unsafe { p.cast::<T>().drop_in_place() }
                }));
            }
        }));
        offset
    }

    pub fn slice<T: Copy + 'static>(&mut self, values: Vec<T>) -> Span {
        let offset = self.reserve(Layout::array::<T>(values.len()).unwrap());
        let len = u32::try_from(values.len()).unwrap();
        if len != 0 {
            self.init.push(Box::new(move |arena| {
                // SAFETY: the vector is separate and the reserved range fits the whole slice.
                unsafe { arena.base().add(offset as usize).cast::<T>().copy_from_nonoverlapping(values.as_ptr(), values.len()) };
            }));
        }
        Span { offset, len }
    }

    pub fn finish(self) -> Arena {
        let layout = self.layout;
        let ptr = if layout.size() == 0 {
            layout.dangling_ptr()
        } else {
            // SAFETY: nonempty layout built by Layout::extend. Number cells start at +0.
            NonNull::new(unsafe { alloc_zeroed(layout) }).unwrap_or_else(|| handle_alloc_error(layout))
        };
        let mut arena = Arena { fields: Vec::new(), block: Allocation(ptr, layout) };
        for init in self.init { init(&mut arena); }
        arena
    }
}

#[derive(Clone, Copy)]
pub struct Span { pub(crate) offset: u32, pub(crate) len: u32 }

pub(crate) struct Data {
    pub arena: Arena,
    pub offsets: Vec<u32>,
    pub types: Vec<PortType>,
    pub valid: Vec<u64>,
    pub changed: Vec<u64>,
    pub flipped: Vec<u64>,
}

#[inline(always)]
pub(crate) fn bit(i: usize) -> u64 { 1 << (i % 64) }

impl Data {
    pub fn new(types: Vec<PortType>) -> Self {
        let mut builder = Builder::new();
        // One slot indexes both the number and its validity bit. Non-numbers
        // leave a hole here and live at their typed offset instead.
        builder.reserve(Layout::array::<f64>(types.len()).unwrap());
        let offsets = types.iter().map(|ty| match ty {
            PortType::Number => 0,
            PortType::Integer => builder.push(0i128),
            PortType::Text => builder.push(String::new()),
            PortType::Named(ty) => (ty.allocate)(&mut builder),
        }).collect();
        let words = types.len().div_ceil(64);
        Self { arena: builder.finish(), offsets, types, valid: vec![0; words], changed: vec![0; words], flipped: vec![0; words] }
    }

    pub fn is_valid(&self, i: usize) -> bool { self.valid[i / 64] & bit(i) != 0 }

    pub fn number(&self, i: usize) -> (f64, bool) {
        assert!(i < self.offsets.len());
        // SAFETY: the leading array has one initialized f64 per slot.
        (unsafe { *self.arena.base().cast::<f64>().add(i) }, self.is_valid(i))
    }

    pub fn restore(&mut self, i: usize, (value, valid): (f64, bool)) {
        assert!(i < self.offsets.len());
        // SAFETY: between passes we have exclusive access to the leading array.
        unsafe { *self.arena.base().cast::<f64>().add(i) = value };
        let word = &mut self.valid[i / 64];
        *word = (*word & !bit(i)) | (u64::from(valid) << (i % 64));
    }

    pub fn column(&self, i: usize) -> Option<SignalRef<'_>> {
        let ty = *self.types.get(i)?;
        // SAFETY: new used this type for this slot, and
        // the borrow prevents dispatch until the caller finishes reading.
        let value = unsafe {
            let ptr = self.arena.base().add(self.offsets[i] as usize);
            match ty {
                PortType::Number => ValueRef::Number(*ptr.cast::<f64>().add(i)),
                PortType::Integer => ValueRef::Integer(*ptr.cast::<i128>()),
                PortType::Text => ValueRef::Text(&*ptr.cast::<String>()),
                PortType::Named(_) => return None,
            }
        };
        Some(SignalRef { value, is_valid: self.is_valid(i) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, panic::AssertUnwindSafe, rc::Rc};

    #[repr(align(64))]
    struct Count(Rc<Cell<u32>>);
    impl Drop for Count {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }
    struct Interrupt;
    impl Drop for Interrupt { fn drop(&mut self) { panic!("drop interrupted") } }

    #[test]
    fn packed_and_unplaced_fields_each_drop_once() {
        for fail in [false, true] {
            let counts = [const { Cell::new(0) }; 3].map(Rc::new);
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let mut builder = Builder::new();
                builder.push(());
                builder.push(0u8);
                let offset = builder.push(Count(counts[0].clone()));
                if fail { builder.init.push(Box::new(|_| panic!("build interrupted"))); }
                builder.push(Count(counts[1].clone()));
                builder.push(Count(counts[2].clone()));
                let arena = builder.finish();
                assert_eq!((arena.base().addr() + offset as usize) % 64, 0);
                assert_eq!(counts.each_ref().map(|n| n.get()), [0; 3]);
            }));
            assert_eq!(result.is_err(), fail);
            assert_eq!(counts.map(|n| n.get()), [1; 3]);
        }
        let dropped = Rc::new(Cell::new(0));
        let mut builder = Builder::new();
        builder.push(Interrupt);
        builder.push(Count(dropped.clone()));
        assert!(std::panic::catch_unwind(AssertUnwindSafe(|| drop(builder.finish()))).is_err());
        assert_eq!(dropped.get(), 1);
    }
}
