//! Only construction knows about signal IDs. A handler sees its own typed node and the dispatch frame.
use crate::author::{Io, PortType, Ports, Spec, Subscriptions};
use crate::data::{Arena, Builder, Span};
use crate::*;
use crate::context::SignalContext;
use std::cell::Cell;

pub type Handler = unsafe fn(*mut u8, &Frame<'_>) -> u64;

pub struct Handlers {
    pub startup: Option<Handler>,
    pub change: Option<Handler>,
    pub cleanup: Option<Handler>,
    pub after_packet: Option<Handler>,
    pub before_end_of_packet: Option<Handler>,
    pub now: Option<Handler>,
    pub clock: Option<Handler>,
    pub clock_reset: Option<Handler>,
    pub book: Option<unsafe fn(*mut u8, &Frame<'_>, &FeedBookUpdate<'_>) -> u64>,
    pub multi_book: Option<unsafe fn(*mut u8, &Frame<'_>, &FeedMultiLevelBookUpdate<'_>) -> u64>,
    pub trade: Option<unsafe fn(*mut u8, &Frame<'_>, &FeedTradeUpdate<'_>) -> u64>,
    pub scalar: Option<unsafe fn(*mut u8, &Frame<'_>, &FeedScalarUpdate<'_>) -> u64>,
    pub market_data: Option<unsafe fn(*mut u8, &Frame<'_>, &MarketDataUpdate) -> u64>,
    pub own_orders: Option<unsafe fn(*mut u8, &Frame<'_>, &OwnOrdersUpdate<'_>) -> u64>,
    pub candle: Option<unsafe fn(*mut u8, &Frame<'_>, &Candle) -> u64>,
}

impl Handlers {
    pub const EMPTY: Self = Self {
        startup: None, change: None, cleanup: None, after_packet: None, before_end_of_packet: None,
        now: None, clock: None, clock_reset: None, book: None, multi_book: None, trade: None,
        scalar: None, market_data: None, own_orders: None, candle: None,
    };
}
pub struct Node<C: Calculation> {
    pub signal: C,
    pub index: u32,
    pub ports: C::Layout,
}

pub struct Frame<'a> {
    pub(crate) ctx: &'a SignalContext,
    pub(crate) data: *mut u8,
    pub(crate) valid: *mut u64,
    pub(crate) changed: *mut u64,
    pub(crate) flipped: *mut u64,
    pub(crate) pending: *mut u64,
    pub(crate) after: *mut u64,
    pub(crate) resets: *mut u64,
    pub(crate) nodes: *mut u8,
}

impl Frame<'_> {
    /// # Safety
    /// `index` is the index of the current node in this frame's graph.
    #[inline(always)]
    pub unsafe fn schedule_after(&self, index: u32) {
        // SAFETY: one bit per installed node.
        unsafe { *self.after.add(index as usize / 64) |= 1 << (index % 64) };
    }

    /// # Safety
    /// `index` is the index of the current clock in this frame's graph.
    #[inline(always)]
    pub unsafe fn schedule_reset(&self, index: u32) {
        // SAFETY: one bit per installed node.
        unsafe { *self.resets.add(index as usize / 64) |= 1 << (index % 64) };
    }

    /// # Safety
    /// `words` must point to a bit array in this frame that covers `slot`.
    #[inline(always)]
    pub(crate) unsafe fn test(&self, words: *const u64, slot: u32) -> bool {
        unsafe { *words.add(slot as usize / 64) & (1 << (slot % 64)) != 0 }
    }

    #[inline(always)]
    pub(crate) unsafe fn slice<T>(&self, span: Span) -> &[T] {
        // SAFETY: caller pairs the span with the same element type used by Builder::slice.
        unsafe { std::slice::from_raw_parts(self.nodes.add(span.offset as usize).cast(), span.len as usize) }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Edge { pub word: usize, pub mask: u64 }

#[derive(Default)]
pub(crate) struct Readers {
    pub always: Vec<Edge>,
    pub gated: BTreeMap<usize, Vec<Edge>>,
}

#[derive(Clone, Copy)]
struct Gate { clock: u32, local: u64, remote: Span }
struct Further { remote: Span, gates: Span }

pub struct Out {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    local: u64,
    remote: u64,
    word: u32,
    further: u32,
}

impl Out {
    #[inline(always)]
    pub(crate) fn wake(&self, frame: &Frame<'_>, local: &Cell<u64>) {
        local.set(local.get() | self.local);
        if self.remote != 0 {
            // SAFETY: the inline edge targets a later block in this graph.
            unsafe { *frame.pending.add(self.word as usize) |= self.remote };
        }
        if self.further != u32::MAX { local.set(local.get() | self.wake_further(frame)); }
    }

    #[inline(never)]
    fn wake_further(&self, frame: &Frame<'_>) -> u64 {
        let mut local = 0;
        // SAFETY: Wiring::output stored these typed lists in the node arena and
        // resolved all clocks and remote masks against this graph.
        unsafe {
            let extra = &*frame.nodes.add(self.further as usize).cast::<Further>();
            let remote = |span| {
                for edge in frame.slice::<Edge>(span) {
                    *frame.pending.add(edge.word) |= edge.mask;
                }
            };
            remote(extra.remote);
            for gate in frame.slice::<Gate>(extra.gates) {
                if frame.test(frame.valid, gate.clock) && *frame.data.cast::<f64>().add(gate.clock as usize) != 0.0 {
                    local |= gate.local;
                    remote(gate.remote);
                }
            }
        }
        local
    }
}

pub struct Wiring<'a> {
    pub(crate) arena: &'a mut Builder,
    pub(crate) index: usize,
    pub(crate) indices: &'a SignalIndices,
    pub(crate) offsets: &'a [u32],
    pub(crate) inputs: &'a [(&'static Spec, Vec<SignalId>)],
    pub(crate) outputs: &'static [Spec],
    pub(crate) first: usize,
    pub(crate) readers: &'a mut [Readers],
}

impl Wiring<'_> {
    pub(crate) fn input(&self, key: &str) -> &[SignalId] {
        &self.inputs.iter().find(|(spec, _)| spec.key == key).unwrap().1
    }

    pub(crate) fn output(&mut self, key: &str) -> Out {
        let pos = self.outputs.iter().position(|spec| spec.key == key).unwrap();
        let slot = self.first + pos;
        let Readers { always, gated } = std::mem::take(&mut self.readers[pos]);
        let split = |edges: Vec<Edge>| {
            let mut edges = edges.into_iter().peekable();
            let local = edges.next_if(|e| e.word == self.index / 64).map_or(0, |e| e.mask);
            (local, edges)
        };
        let (local, mut edges) = split(always);
        let Edge { word, mask } = edges.next().unwrap_or_default();
        let further = if edges.len() == 0 && gated.is_empty() {
            u32::MAX
        } else {
            let remote = self.arena.slice(edges.collect());
            let gates = gated.into_iter().map(|(clock, edges)| {
                let (local, edges) = split(edges);
                Gate { clock: clock as u32, local, remote: self.arena.slice(edges.collect()) }
            }).collect();
            let gates = self.arena.slice(gates);
            self.arena.push(Further { remote, gates })
        };
        Out { slot: slot as u32, offset: self.offsets[slot], local, remote: mask, word: word as u32, further }
    }
}

pub(crate) struct Definition {
    pub outputs: &'static [Spec],
    pub inputs: Vec<(&'static Spec, Vec<SignalId>)>,
    pub subs: Subscriptions,
    pub handlers: &'static Handlers,
    pub ty: Option<bool>,
    pub install: Box<dyn FnOnce(&mut Wiring<'_>) -> u32>,
}

impl Definition {
    pub fn new<C: Calculation>(signal: C, inputs: Vec<(&'static Spec, Vec<SignalId>)>, subs: Subscriptions) -> Self {
        Self {
            outputs: Ports::<C>::OUTPUTS,
            inputs,
            subs,
            handlers: C::HANDLERS,
            ty: None,
            install: Box::new(move |wiring| {
                let ports = Ports::<C>::layout(wiring);
                wiring.arena.push(Node { signal, index: wiring.index as u32, ports })
            }),
        }
    }

    pub fn visit_inputs(&self, visit: &mut impl FnMut(&'static str, &SignalId, PortType)) {
        for (spec, ids) in &self.inputs {
            for id in ids { visit(spec.key, id, spec.value); }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Target { pub handler: Handler, pub offset: u32 }

pub(crate) struct Nodes {
    pub arena: Arena,
    pub handlers: Vec<&'static Handlers>,
    pub change: Vec<Target>,
    pub cleanup: Vec<Target>,
}

pub(crate) fn ignore(_: *mut u8, _: &Frame<'_>) -> u64 { 0 }
