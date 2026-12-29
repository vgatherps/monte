//! Only construction knows about signal IDs. A handler sees its own typed node and the dispatch frame.
use crate::author::{Io, PortType, Ports, Spec, Subscriptions};
use crate::data::{Arena, Builder, Span};
use crate::*;
use std::cell::Cell;

/// Returns the readers it woke in its own word of the schedule.
pub type Handler = unsafe fn(*mut u8, u32, &Frame<'_>) -> u64;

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

pub struct Callback(pub &'static [Route], pub Handler);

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
    pub after: u32,
    pub reset: u32,
}

pub struct Frame<'a> {
    pub(crate) data: *mut u8,
    pub(crate) bits: *const Cell<data::OutputBits>,
    pub(crate) pending: *const Cell<u64>,
    pub cold: &'a ColdFrame<'a>,
}

pub struct ColdFrame<'a> {
    pub event: Event<'a>,
    pub(crate) ctx: &'a SignalContext,
    pub(crate) nodes: *mut u8,
    pub(crate) after: &'a [Cell<u64>],
    pub(crate) resets: &'a [Cell<u64>],
}

impl Frame<'_> {
    /// # Safety
    /// `index` must identify this node's packet-end callback.
    #[inline(always)]
    pub unsafe fn schedule_after(&self, index: u32) {
        let word = &self.cold.after[index as usize / 64];
        word.set(word.get() | (1 << (index % 64)));
    }

    /// # Safety
    /// `index` must identify this clock's reset callback.
    #[inline(always)]
    pub unsafe fn schedule_reset(&self, index: u32) {
        let word = &self.cold.resets[index as usize / 64];
        word.set(word.get() | (1 << (index % 64)));
    }

    #[inline(always)]
    pub(crate) fn output_bits(&self, slot: u32) -> &Cell<data::OutputBits> {
        // SAFETY: port layouts and gates hold output slots resolved for this frame.
        unsafe { &*self.bits.add(slot as usize / 64) }
    }

    #[inline(always)]
    pub(crate) fn valid(&self, slot: u32) -> bool {
        self.output_bits(slot).get().valid & (1 << (slot % 64)) != 0
    }

    #[inline(always)]
    pub(crate) unsafe fn slice<T>(&self, span: Span) -> &[T] {
        // SAFETY: caller pairs the span with the same element type used by Builder::slice.
        unsafe {
            std::slice::from_raw_parts(
                self.cold.nodes.add(span.offset as usize).cast(),
                span.len as usize,
            )
        }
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

#[derive(Default)]
pub(crate) struct Readers {
    pub always: Vec<Edge>,
    pub gated: BTreeMap<usize, Vec<Edge>>,
}

#[derive(Clone, Copy)]
struct Gate {
    clock: author::Address,
    readers: Span,
}
/// The running callback's word, and the readers it has woken there.
pub struct Local {
    word: u32,
    woken: Cell<u64>,
}

impl Local {
    #[inline(always)]
    pub fn new(word: u32) -> Self {
        Self {
            word,
            woken: Cell::new(0),
        }
    }

    #[inline(always)]
    pub fn woken(&self) -> u64 {
        self.woken.get()
    }
}

/// An output and its readers. Every callback that writes it uses the same list.
pub struct Out {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    readers: Span,
    gates: Span,
}

/// The loop holds the current word in a register, so also return its readers.
/// It clears that word in `pending` when it is done with it.
#[inline(always)]
fn wake(frame: &Frame<'_>, local: &Local, word: u32, readers: u64) {
    // SAFETY: edges name words of this graph. An absent edge is word zero with
    // no readers, and word zero exists while a callback is running.
    let pending = unsafe { &*frame.pending.add(word as usize) };
    pending.set(pending.get() | readers);
    if word == local.word {
        local.woken.set(local.woken.get() | readers);
    }
}

impl Out {
    #[inline(always)]
    pub(crate) fn wake(&self, frame: &Frame<'_>, local: &Local) {
        // SAFETY: Wiring::output stored these typed lists in the node arena and
        // resolved all clocks and readers against this graph.
        unsafe {
            for edge in frame.slice::<Edge>(self.readers) {
                wake(frame, local, edge.word as u32, edge.mask);
            }
            for gate in frame.slice::<Gate>(self.gates) {
                if frame.valid(gate.clock.slot)
                    && *frame.data.add(gate.clock.offset as usize).cast::<f64>() != 0.0
                {
                    for edge in frame.slice::<Edge>(gate.readers) {
                        wake(frame, local, edge.word as u32, edge.mask);
                    }
                }
            }
        }
    }
}

pub struct Wiring<'a> {
    pub(crate) arena: &'a mut Builder,
    pub(crate) after: Option<usize>,
    pub(crate) own_orders: &'a Option<author::OrderDepth>,
    pub(crate) context: &'a mut SignalContext,
    pub(crate) offsets: &'a [u32],
    pub(crate) inputs: &'a [(&'static Spec, Vec<SignalId>)],
    pub(crate) outputs: &'static [Spec],
    pub(crate) first: usize,
    pub(crate) readers: &'a [Readers],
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

    pub(crate) fn output(&mut self, key: &str) -> Out {
        let pos = self
            .outputs
            .iter()
            .position(|spec| spec.key == key)
            .unwrap();
        let slot = self.first + pos;
        let Readers { always, gated } = &self.readers[pos];
        let gates = gated
            .iter()
            .map(|(&clock, edges)| Gate {
                clock: author::Address {
                    slot: clock as u32,
                    offset: self.offsets[clock],
                },
                readers: self.arena.slice(edges.clone()),
            })
            .collect();
        Out {
            slot: slot as u32,
            offset: self.offsets[slot],
            readers: self.arena.slice(always.clone()),
            gates: self.arena.slice(gates),
        }
    }
}

pub(crate) struct Definition {
    pub outputs: &'static [Spec],
    pub inputs: Vec<(&'static Spec, Vec<SignalId>)>,
    pub subs: Subscriptions,
    pub pure: bool,
    pub name: &'static str,
    pub callbacks: &'static [Callback],
    pub install: Box<dyn FnOnce(&mut Wiring<'_>, &Subscriptions) -> u32>,
}

impl Definition {
    pub fn new<C: Calculation>(
        signal: C,
        inputs: Vec<(&'static Spec, Vec<SignalId>)>,
        subs: Subscriptions,
    ) -> Self {
        Self {
            outputs: Ports::<C>::OUTPUTS,
            inputs,
            subs,
            pure: C::PURE,
            name: C::NAME,
            callbacks: C::CALLBACKS,
            install: Box::new(move |wiring, subs| {
                let ports = Ports::<C>::layout(wiring);
                wiring.arena.push(Node {
                    signal,
                    ports,
                    after: subs.bit(Route::AfterPacket).map_or(u32::MAX, |i| i as u32),
                    reset: subs.bit(Route::ClockReset).map_or(u32::MAX, |i| i as u32),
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
    pub run: Vec<Target>,
    pub cleanup: Vec<Target>,
    pub cleanup_mask: Vec<u64>,
    #[cfg(feature = "profiling")]
    pub profile: Vec<(usize, Route)>,
}
