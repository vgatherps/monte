//! Only construction knows about signal IDs. A handler sees its own typed node and the dispatch frame.
use crate::author::{Address, Io, PortType, Ports, Spec, Subscriptions, input};
use crate::context::SignalContext;
use crate::data::{Arena, OutputBits};
use crate::*;
use std::cell::Cell;

/// Runs one callback on its signal's node and returns the readers it woke in its own word.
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

#[derive(Clone, Copy)]
pub struct Callback {
    pub routes: &'static [Route],
    pub handler: Handler,
    pub cleanup: Option<Handler>,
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

pub struct Frame<'a> {
    pub(crate) data: *mut u8,
    pub(crate) bits: *const Cell<OutputBits>,
    pub(crate) pending: &'a [Cell<u64>],
    pub(crate) edges: &'a [Edge],
    pub(crate) gates: &'a [Cell<u64>],
    pub event: Event<'a>,
    pub(crate) ctx: &'a SignalContext,
    pub(crate) after: &'a [Cell<u64>],
    pub(crate) resets: &'a [Cell<u64>],
}

impl Frame<'_> {
    /// Sets or clears each edge's bits in `words`.
    ///
    /// # Safety
    /// `run` came from [`store`] on this graph's edges, and `words` has one entry per word.
    #[inline(always)]
    unsafe fn mark(&self, run: Run, words: &[Cell<u64>], on: bool) {
        if run.0 == run.1 {
            return;
        }
        // SAFETY: a stored run stays in range, and Engine::new checked every edge's word.
        unsafe {
            for edge in self.edges.get_unchecked(run.0 as usize..run.1 as usize) {
                let word = words.get_unchecked(edge.word);
                word.set(if on {
                    word.get() | edge.mask
                } else {
                    word.get() & !edge.mask
                });
            }
        }
    }

    #[inline(always)]
    pub(crate) fn output_bits(&self, address: Address) -> (&Cell<OutputBits>, u64) {
        let slot = address.slot as usize;
        // SAFETY: port layouts hold output slots resolved for this graph.
        (unsafe { &*self.bits.add(slot / 64) }, data::bit(slot))
    }

    #[inline(always)]
    pub(crate) fn valid(&self, address: Address) -> bool {
        let (word, mask) = self.output_bits(address);
        word.get().valid & mask != 0
    }
}

#[derive(Clone, Copy)]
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

/// The start and end of some callbacks in [`Nodes::edges`].
type Run = (u32, u32);

pub(crate) fn store(edges: &mut Vec<Edge>, run: &[Edge]) -> Run {
    let start = edges.len() as u32;
    edges.extend_from_slice(run);
    let end = u32::try_from(edges.len()).expect("too many signal edges");
    (start, end)
}

/// An output's readers: `local` are in its own signal's word, `later` in the words after it.
pub struct Out {
    pub(crate) address: Address,
    local: u64,
    later: Run,
}

impl Out {
    #[inline(always)]
    pub fn wake(&self, frame: &Frame<'_>, woken: &Cell<u64>) {
        woken.set(woken.get() | self.local);
        // SAFETY: Wiring::output stored this run for the graph that made `frame`.
        unsafe { frame.mark(self.later, frame.pending, true) };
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
    pub(crate) edges: &'a mut Vec<Edge>,
    /// The word that holds all of this signal's callbacks.
    pub(crate) word: usize,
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
        let (local, later) = match self.readers[pos].split_first() {
            Some((edge, later)) if edge.word == self.word => (edge.mask, later),
            _ => (0, self.readers[pos].as_slice()),
        };
        Out {
            address: self.address(self.first + pos),
            local,
            later: store(self.edges, later),
        }
    }
}

pub(crate) struct Definition {
    pub outputs: Vec<&'static Spec>,
    pub inputs: Vec<(&'static Spec, Vec<SignalId>)>,
    pub subs: Subscriptions,
    pub pure: bool,
    /// The input that must be on for a change to reach this signal.
    pub gate: Option<SignalId>,
    pub install: Box<dyn FnOnce(&mut Wiring<'_>, &mut Arena) -> u32>,
}

impl Definition {
    pub fn new<C: Calculation>(
        signal: C,
        inputs: Vec<(&'static Spec, Vec<SignalId>)>,
        subs: Subscriptions,
    ) -> Self {
        let gate = C::GATE.and_then(|key| input(&inputs, key).first().cloned());
        Self {
            outputs: Ports::<C>::outputs().collect(),
            inputs,
            subs,
            pure: C::PURE,
            gate,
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

/// Lets its readers' callbacks run only while a clock is on: valid and not zero.
/// The builder places one right after each clock, so it runs before those readers.
pub(crate) struct ClockGate {
    /// Where the clock's value is among the outputs.
    pub clock: u32,
    pub readers: Run,
    /// Every gate starts closed.
    pub open: bool,
}

/// # Safety
/// `node` is a [`ClockGate`] whose clock is a number output of the graph that made `frame`.
pub(crate) unsafe fn clock_gate(node: *mut u8, frame: &Frame<'_>) -> u64 {
    // SAFETY: see above. An invalid number is stored as NaN.
    unsafe {
        let gate = &mut *node.cast::<ClockGate>();
        let on = (*frame.data.add(gate.clock as usize).cast::<f64>()).abs() > 0.0;
        if on != gate.open {
            gate.open = on;
            frame.mark(gate.readers, frame.gates, on);
        }
    }
    0
}

/// For a bit without a handler, and for a signal that ignores cleanup.
unsafe fn idle(_: *mut u8, _: &Frame<'_>) -> u64 {
    0
}

/// One entry per callback, in blocks that line up with the words of bits.
pub(crate) struct Nodes {
    pub handlers: Vec<[Handler; 64]>,
    pub cleanup: Vec<[Handler; 64]>,
    /// Where each callback's node is in the arena.
    pub offsets: Vec<[u32; 64]>,
    pub edges: Vec<Edge>,
    #[cfg(feature = "profiling")]
    /// The signal and event each callback counts towards. A clock gate counts towards none.
    pub profile: Vec<Option<(usize, Route)>>,
}

impl Nodes {
    pub fn new(count: usize) -> Self {
        let words = count.div_ceil(64);
        Self {
            handlers: vec![[idle; 64]; words],
            cleanup: vec![[idle; 64]; words],
            offsets: vec![[0; 64]; words],
            edges: Vec::new(),
            #[cfg(feature = "profiling")]
            profile: vec![None; count],
        }
    }
}
