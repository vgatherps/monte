//! Only construction knows about signal IDs. A handler sees its own typed node and the dispatch frame.
use crate::author::{Address, Io, PortType, Ports, Spec, Subscriptions};
use crate::context::SignalContext;
use crate::data::{Arena, OutputBits};
use crate::*;
use std::cell::Cell;

/// Runs one callback and returns the readers it woke in its own word. Takes the
/// signal's node, then the parts of [`Hot`], each in a register.
pub type Handler = unsafe fn(*mut u8, *mut u8, *const Cell<OutputBits>, &Frame<'_>) -> u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Startup,
    Change,
    Cleanup,
    AfterPacket,
    BeforeEndOfPacket,
    Now,
    Clock,
    ClockReset,
    Book,
    MultiBook,
    Trade,
    Scalar,
    MarketData,
    OwnOrders,
    Candle,
}

/// One bit per output with readers in later words, for the first three outputs.
/// `None` is for a callback in an earlier word, which has no local readers.
pub type Version = fn(Option<u8>) -> Handler;

#[derive(Clone, Copy)]
pub struct Callback {
    pub routes: &'static [Route],
    pub handler: Version,
    pub cleanup: Option<Version>,
}

#[derive(Clone, Copy)]
pub enum Event<'a> {
    None,
    Book(&'a FeedBookUpdate<'a>),
    Books {
        batch: &'a FeedMultiLevelBookUpdate<'a>,
        last: &'a FeedBookUpdate<'a>,
    },
    Trade(&'a FeedTradeUpdate<'a>),
    Scalar(&'a FeedScalarUpdate<'a>),
    Raw(&'a MarketDataUpdate),
    Orders(&'a OwnOrdersUpdate<'a>),
    Candle(&'a Candle),
}

pub struct Node<C: Calculation> {
    pub signal: C,
    pub ports: C::Layout,
}

/// What nearly every handler touches. The rest is in `frame`.
#[derive(Clone, Copy)]
pub struct Hot<'a> {
    pub(crate) data: *mut u8,
    bits: *const Cell<OutputBits>,
    pub(crate) frame: &'a Frame<'a>,
}

pub struct Frame<'a> {
    pub(crate) pending: *const Cell<u64>,
    pub(crate) edges: &'a [Edge],
    pub event: Event<'a>,
    pub(crate) ctx: &'a SignalContext,
    pub(crate) after: &'a [Cell<u64>],
    pub(crate) resets: &'a [Cell<u64>],
}

impl<'a> Hot<'a> {
    /// # Safety
    /// The values and bits belong to the graph that made `frame`.
    #[inline(always)]
    pub unsafe fn new(data: *mut u8, bits: *const Cell<OutputBits>, frame: &'a Frame<'a>) -> Self {
        Self { data, bits, frame }
    }

    #[inline(always)]
    pub(crate) fn output_bits(self, address: Address) -> (&'a Cell<OutputBits>, u64) {
        let slot = address.slot as usize;
        // SAFETY: port layouts hold output slots resolved for this graph.
        (unsafe { &*self.bits.add(slot / 64) }, data::bit(slot))
    }

    #[inline(always)]
    pub(crate) fn valid(self, address: Address) -> bool {
        let (word, mask) = self.output_bits(address);
        word.get().valid & mask != 0
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Edge {
    pub word: usize,
    pub mask: u64,
}

pub(crate) fn add_bit(edges: &mut Vec<Edge>, index: usize) {
    let word = index / 64;
    if let Some(last) = edges.last_mut()
        && last.word == word
    {
        last.mask |= data::bit(index);
    } else {
        edges.push(Edge {
            word,
            mask: data::bit(index),
        });
    }
}

/// An output's readers: `local` are in the word being run, which the callback
/// returns, and `more` is the range of the graph's edges that lists the others.
pub struct Out {
    pub(crate) address: Address,
    pub(crate) local: u64,
    pub(crate) more: (u32, u32),
}

impl Out {
    #[inline(always)]
    pub fn wake<const FAR: u8, const EARLY: bool>(&self, frame: &Frame<'_>, output: usize) -> u64 {
        if EARLY || output >= 3 || FAR & (1 << output) != 0 {
            for edge in &frame.edges[self.more.0 as usize..self.more.1 as usize] {
                // SAFETY: the builder made every edge from a callback of this graph.
                let word = unsafe { &*frame.pending.add(edge.word) };
                word.set(word.get() | edge.mask);
            }
        }
        if EARLY { 0 } else { self.local }
    }
}

pub struct Wiring<'a> {
    pub(crate) subs: &'a Subscriptions,
    pub(crate) context: &'a mut SignalContext,
    pub(crate) offsets: &'a [u32],
    pub(crate) inputs: &'a [(&'static Spec, Vec<SignalId>)],
    pub(crate) outputs: &'a [&'static Spec],
    pub(crate) first: usize,
    pub(crate) readers: &'a [Vec<Edge>],
    /// The word of this signal's last callback, and whether an earlier one is in another.
    pub(crate) word: usize,
    pub(crate) split: bool,
    pub(crate) far: u8,
    pub(crate) edges: &'a mut Vec<Edge>,
}

impl Wiring<'_> {
    pub(crate) fn address(&self, slot: usize) -> Address {
        Address {
            slot: slot as u32,
            offset: self.offsets[slot],
        }
    }

    pub(crate) fn output(&mut self, key: &str) -> Out {
        let pos = self
            .outputs
            .iter()
            .position(|spec| spec.key == key)
            .unwrap();
        let readers = &self.readers[pos];
        let local = readers.first().filter(|edge| edge.word == self.word);
        let later = &readers[usize::from(local.is_some())..];
        if pos < 3 && !later.is_empty() {
            self.far |= 1 << pos;
        }
        let start = self.edges.len() as u32;
        // A callback in an earlier word cannot return the local readers.
        self.edges
            .extend_from_slice(if self.split { readers } else { later });
        Out {
            address: self.address(self.first + pos),
            local: local.map_or(0, |edge| edge.mask),
            more: (start, self.edges.len() as u32),
        }
    }
}

pub(crate) struct Definition {
    pub outputs: Vec<&'static Spec>,
    pub inputs: Vec<(&'static Spec, Vec<SignalId>)>,
    pub subs: Subscriptions,
    pub ty: Option<bool>,
    pub install: Box<dyn FnOnce(&mut Wiring<'_>, &mut Arena) -> u32>,
}

impl Definition {
    pub fn new<C: Calculation>(
        signal: C,
        inputs: Vec<(&'static Spec, Vec<SignalId>)>,
        subs: Subscriptions,
    ) -> Self {
        Self {
            outputs: Ports::<C>::outputs().collect(),
            inputs,
            subs,
            ty: None,
            install: Box::new(move |wiring, arena| {
                let ports = Ports::<C>::layout(wiring);
                arena.push(Node { signal, ports })
            }),
        }
    }

    pub fn visit_inputs(&self, visit: &mut impl FnMut(&'static str, &SignalId, PortType)) {
        for (spec, ids) in &self.inputs {
            for id in ids {
                visit(spec.key, id, spec.value);
            }
        }
    }
}

/// For a bit without a handler, and for a signal that ignores cleanup.
unsafe fn idle(_: *mut u8, _: *mut u8, _: *const Cell<OutputBits>, _: &Frame<'_>) -> u64 {
    0
}

/// One entry per callback, in blocks that line up with the words of bits.
pub(crate) struct Nodes {
    pub arena: Arena,
    pub edges: Vec<Edge>,
    pub handlers: Vec<[Handler; 64]>,
    pub cleanup: Vec<[Handler; 64]>,
    /// Where each callback's node is in the arena.
    pub offsets: Vec<[u32; 64]>,
    #[cfg(feature = "profiling")]
    pub profile: Vec<(usize, Route)>,
}

impl Nodes {
    pub fn new(count: usize) -> Self {
        let words = count.div_ceil(64);
        Self {
            arena: Arena::default(),
            edges: Vec::new(),
            handlers: vec![[idle; 64]; words],
            cleanup: vec![[idle; 64]; words],
            offsets: vec![[0; 64]; words],
            #[cfg(feature = "profiling")]
            profile: Vec::with_capacity(count),
        }
    }
}
