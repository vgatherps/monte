use crate::run::Node;
use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::ops::{Index, IndexMut};
use std::ptr::NonNull;

// Entries drop before the allocation, even when a node's destructor panics.
pub(super) struct Nodes {
    entries: Vec<Entry>,
    block: Block,
}

struct Entry(NonNull<dyn Node>);
struct Block(NonNull<u8>, Layout);

/// # Safety
/// `place` must move the node into `dst` and return the sole pointer that owns it.
pub(super) unsafe trait Place {
    /// `dst` must be vacant and correctly aligned and sized for `Self`.
    unsafe fn place(self: Box<Self>, dst: NonNull<u8>) -> NonNull<dyn Node>;
}

// SAFETY: the typed write moves the whole node, and only the box storage is freed.
unsafe impl<T: Node + 'static> Place for T {
    unsafe fn place(self: Box<Self>, dst: NonNull<u8>) -> NonNull<dyn Node> {
        let dst = dst.cast::<T>();
        // SAFETY: the caller reserved this T's layout.
        unsafe { dst.write(*self) };
        dst
    }
}

impl FromIterator<Box<dyn Node>> for Nodes {
    fn from_iter<I: IntoIterator<Item = Box<dyn Node>>>(iter: I) -> Self {
        let nodes: Vec<_> = iter.into_iter().collect();
        let layout = nodes.iter().fold(Layout::new::<()>(), |layout, node| {
            layout.extend(Layout::for_value(&**node)).unwrap().0
        });
        Self::pack(layout, nodes.into_iter())
    }
}

impl Nodes {
    fn pack(layout: Layout, nodes: impl ExactSizeIterator<Item = Box<dyn Node>>) -> Self {
        let ptr = if layout.size() == 0 {
            layout.dangling_ptr()
        } else {
            // SAFETY: layout has nonzero size and came from Layout::extend.
            NonNull::new(unsafe { alloc(layout) }).unwrap_or_else(|| handle_alloc_error(layout))
        };
        let block = Block(ptr, layout);
        let mut packed = Self { entries: Vec::with_capacity(nodes.len()), block };
        let mut used = Layout::new::<()>();
        for node in nodes {
            let (next, offset) = used.extend(Layout::for_value(&*node)).unwrap();
            assert!(next.size() <= layout.size() && next.align() <= layout.align());
            // SAFETY: extend puts this node beyond the previous ones, aligned and
            // inside the block. Entry takes sole ownership until the graph drops.
            let entry = unsafe { node.place(packed.block.0.add(offset)) };
            packed.entries.push(Entry(entry));
            used = next;
        }
        packed
    }

    pub fn len(&self) -> usize { self.entries.len() }
}

impl Index<usize> for Nodes {
    type Output = dyn Node;
    #[inline(always)]
    fn index(&self, index: usize) -> &Self::Output {
        // SAFETY: the node is initialized and the block outlives this borrow.
        unsafe { self.entries[index].0.as_ref() }
    }
}

impl IndexMut<usize> for Nodes {
    #[inline(always)]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        // SAFETY: the exclusive borrow covers the whole block and its entries.
        unsafe { self.entries[index].0.as_mut() }
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: the node was placed once, and the block is still live.
        unsafe { self.0.drop_in_place() }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if self.1.size() != 0 {
            // SAFETY: this is the original allocation and its exact layout.
            unsafe { dealloc(self.0.as_ptr(), self.1) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, panic::AssertUnwindSafe, rc::Rc};

    #[repr(align(64))]
    struct Count(Rc<Cell<u32>>);
    impl Node for Count {
        fn call(&mut self, _: &mut crate::run::Run<'_>) -> u64 { unreachable!() }
    }
    impl Drop for Count {
        fn drop(&mut self) { self.0.set(self.0.get() + 1); }
    }

    impl Node for () {
        fn call(&mut self, _: &mut crate::run::Run<'_>) -> u64 { unreachable!() }
    }

    struct Byte(bool);
    impl Node for Byte {
        fn call(&mut self, _: &mut crate::run::Run<'_>) -> u64 { unreachable!() }
    }
    impl Drop for Byte {
        fn drop(&mut self) { assert!(!self.0, "drop interrupted"); }
    }

    #[test]
    fn packed_and_unplaced_nodes_each_drop_once() {
        for n in [0, 2] {
            let nodes: Nodes = (0..n).map(|_| Box::new(()) as Box<dyn Node>).collect();
            assert_eq!(nodes.len(), n);
            assert_eq!(nodes.block.1.size(), 0);
        }
        let dropped = Rc::new(Cell::new(0));
        let mixed: [Box<dyn Node>; 5] = [
            Box::new(Byte(true)), Box::new(Count(dropped.clone())),
            Box::new(Byte(false)), Box::new(()), Box::new(()),
        ];
        let mut nodes: Nodes = mixed.into_iter().collect();
        assert_eq!(std::mem::align_of_val(&nodes[1]), 64);
        let last = &mut nodes[4];
        assert_eq!(std::mem::size_of_val(last), 0);
        assert!(std::panic::catch_unwind(AssertUnwindSafe(|| drop(nodes))).is_err());
        assert_eq!(dropped.get(), 1);
        for fail in [false, true] {
            let counts = [const { Cell::new(0) }; 3].map(Rc::new);
            let nodes = counts.clone().map(|n| Box::new(Count(n)) as Box<dyn Node>);
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let iter = nodes.into_iter().enumerate().map(|(i, node)| {
                    assert!(!fail || i != 1, "build interrupted");
                    node
                });
                let packed = Nodes::pack(Layout::array::<Count>(3).unwrap(), iter);
                assert_eq!(counts.each_ref().map(|n| n.get()), [0; 3]);
                drop(packed);
            }));
            assert_eq!(result.is_err(), fail);
            assert_eq!(counts.map(|n| n.get()), [1; 3]);
        }
    }
}
