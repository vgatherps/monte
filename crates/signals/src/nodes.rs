//! Only construction knows about signal IDs. A handler sees its own typed node and the dispatch frame.
use crate::author::{Io, PortType, Ports, Spec, Subscriptions};
use crate::data::Arena;
use crate::*;
use std::cell::Cell;

/// Runs one callback and returns the readers it woke in its own word.
pub type Handler = unsafe fn(*mut u8, &Frame<'_>) -> u64;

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

/// The version to run for a set of outputs that have `more` readers, one bit each.
/// `None` is for a callback in an earlier word, which has no local readers.
pub type Version = fn(Option<u64>) -> Handler;

pub struct Callback(pub &'static [Route], pub Version);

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
    pub after: C::After,
    pub reset: C::Reset,
}

pub struct Frame<'a> {
    pub(crate) data: *mut u8,
    pub(crate) bits: *const Cell<data::OutputBits>,
    pub(crate) pending: *const Cell<u64>,
    pub(crate) edges: &'a [Edge],
    pub cold: &'a ColdFrame<'a>,
}

pub struct ColdFrame<'a> {
    pub event: Event<'a>,
    pub(crate) ctx: &'a SignalContext,
    pub(crate) after: &'a [Cell<u64>],
    pub(crate) resets: &'a [Cell<u64>],
}

impl Frame<'_> {
    #[inline(always)]
    pub fn schedule_after(&self, index: u32) {
        let word = &self.cold.after[index as usize / 64];
        word.set(word.get() | (1 << (index % 64)));
    }

    #[inline(always)]
    pub fn schedule_reset(&self, index: u32) {
        let word = &self.cold.resets[index as usize / 64];
        word.set(word.get() | (1 << (index % 64)));
    }

    #[inline(always)]
    pub(crate) fn output_bits(&self, slot: u32) -> &Cell<data::OutputBits> {
        // SAFETY: port layouts hold output slots resolved for this frame.
        unsafe { &*self.bits.add(slot as usize / 64) }
    }

    #[inline(always)]
    pub(crate) fn valid(&self, slot: u32) -> bool {
        self.output_bits(slot).get().valid & (1 << (slot % 64)) != 0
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
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) local: u64,
    pub(crate) more: (u32, u32),
}

/// How a compiled callback wakes the readers of an output that fired.
pub trait Waker {
    fn wake(out: &Out, frame: &Frame<'_>) -> u64;
}
/// Every reader is in the callback's own word.
pub struct Near;
/// Some readers are in later words.
pub struct Far;
/// The callback is in an earlier word than its signal's last one, so none are local.
pub struct Early;

impl Waker for Near {
    #[inline(always)]
    fn wake(out: &Out, _: &Frame<'_>) -> u64 {
        out.local
    }
}
impl Waker for Far {
    #[inline(always)]
    fn wake(out: &Out, frame: &Frame<'_>) -> u64 {
        Early::wake(out, frame) | out.local
    }
}
impl Waker for Early {
    #[inline(always)]
    fn wake(out: &Out, frame: &Frame<'_>) -> u64 {
        for edge in &frame.edges[out.more.0 as usize..out.more.1 as usize] {
            // SAFETY: the builder made every edge from a callback of this graph.
            let word = unsafe { &*frame.pending.add(edge.word) };
            word.set(word.get() | edge.mask);
        }
        0
    }
}

pub struct Wiring<'a> {
    pub(crate) after: Option<usize>,
    pub(crate) own_orders: &'a Option<author::OrderDepth>,
    pub(crate) context: &'a mut SignalContext,
    pub(crate) offsets: &'a [u32],
    pub(crate) inputs: &'a [(&'static Spec, Vec<SignalId>)],
    pub(crate) outputs: &'a [&'static Spec],
    pub(crate) first: usize,
    pub(crate) readers: &'a [Vec<Edge>],
    /// The word of this signal's last callback, and whether an earlier one is in another.
    pub(crate) word: usize,
    pub(crate) split: bool,
    pub(crate) edges: &'a mut Vec<Edge>,
}

impl Wiring<'_> {
    pub(crate) fn input(&self, key: &str) -> &[SignalId] {
        &self
            .inputs
            .iter()
            .find(|(spec, _)| spec.key == key)
            .unwrap()
            .1
    }

    /// Readers to set in `pending`. A callback in an earlier word cannot return
    /// the local ones, so a split signal lists those too.
    fn more(&self, output: usize) -> impl Iterator<Item = Edge> + use<'_> {
        let edges = self.readers[output].iter().copied();
        edges.filter(|edge| self.split || edge.word != self.word)
    }

    /// The compiled version for this signal's callback in `word`.
    pub(crate) fn version(&self, word: usize) -> Option<u64> {
        (word == self.word).then(|| {
            (0..self.readers.len())
                .filter(|&output| self.more(output).next().is_some())
                .fold(0, |outputs, output| outputs | 1 << output)
        })
    }

    pub(crate) fn output(&mut self, key: &str) -> Out {
        let pos = self
            .outputs
            .iter()
            .position(|spec| spec.key == key)
            .unwrap();
        let slot = self.first + pos;
        let local = self.readers[pos].iter().find(|edge| edge.word == self.word);
        let local = local.map_or(0, |edge| edge.mask);
        let start = self.edges.len() as u32;
        let more: Vec<_> = self.more(pos).collect();
        self.edges.extend(more);
        Out {
            slot: slot as u32,
            offset: self.offsets[slot],
            local,
            more: (start, self.edges.len() as u32),
        }
    }
}

pub(crate) struct Definition {
    pub outputs: Vec<&'static Spec>,
    pub inputs: Vec<(&'static Spec, Vec<SignalId>)>,
    pub subs: Subscriptions,
    pub pure: bool,
    pub name: &'static str,
    pub callbacks: &'static [Callback],
    pub install: Box<dyn FnOnce(&mut Wiring<'_>, &Subscriptions, &mut Arena) -> u32>,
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
            pure: C::PURE,
            name: C::NAME,
            callbacks: C::CALLBACKS,
            install: Box::new(move |wiring, subs, arena| {
                let ports = Ports::<C>::layout(wiring);
                arena.push(Node {
                    signal,
                    ports,
                    after: author::PacketEnd::bind(subs.bit(Route::AfterPacket)),
                    reset: author::PacketEnd::bind(subs.bit(Route::ClockReset)),
                })
            }),
        }
    }

    pub fn inputs(&self) -> impl Iterator<Item = (&'static str, &SignalId, PortType)> {
        self.inputs
            .iter()
            .flat_map(|(spec, ids)| ids.iter().map(|id| (spec.key, id, spec.value)))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub handler: Handler,
    pub node: u32,
}

pub(crate) struct Nodes {
    pub arena: Arena,
    pub edges: Vec<Edge>,
    pub run: Vec<Target>,
    pub cleanup: Vec<Target>,
    pub cleanup_mask: Vec<u64>,
    #[cfg(feature = "profiling")]
    pub profile: Vec<(usize, Route)>,
}
