use crate::data::{Builder, Span};
pub use crate::nodes::{Callback, Event, Frame, Local, Node, Route, Wiring};
use crate::nodes::{Definition, Out};
use crate::{BuildError, Calculation, SignalContext};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::Feed;
use serde::Serialize;
use std::any::TypeId;
use std::borrow::Cow;
use std::marker::PhantomData;

/// A named value travels between signals, never to a sampled column.
pub trait Value: 'static {
    const NAME: &'static str;
    fn validate(&self) -> bool {
        true
    }
}

/// Equality for ordinary writes. Impulses do not compare values.
pub trait ValueEq: PartialEq {
    fn check_eq(&self, other: &Self) -> bool {
        self == other
    }
}
impl ValueEq for f64 {}
impl ValueEq for i128 {}
impl ValueEq for String {}

#[derive(Clone, Copy)]
pub enum PortType {
    Number,
    Integer,
    Text,
    Named(&'static NamedType),
}

#[doc(hidden)]
pub struct NamedType {
    pub(crate) id: TypeId,
    pub(crate) allocate: fn(&mut Builder) -> u32,
    pub(crate) name: &'static str,
}

impl PortType {
    pub(crate) fn id(self) -> TypeId {
        match self {
            Self::Number => TypeId::of::<f64>(),
            Self::Integer => TypeId::of::<i128>(),
            Self::Text => TypeId::of::<String>(),
            Self::Named(ty) => ty.id,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Integer => "integer",
            Self::Text => "text",
            Self::Named(ty) => ty.name,
        }
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Spec {
    pub(crate) key: &'static str,
    pub(crate) value: PortType,
    kind: Kind,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    #[serde(rename = "one")]
    Required,
    Optional,
    List,
    Context,
    AfterPacket,
    Output,
}

impl Spec {
    const fn new(kind: Kind, value: PortType) -> Self {
        Self {
            key: "",
            value,
            kind,
        }
    }
    pub const fn named(self, key: &'static str) -> Self {
        Self { key, ..self }
    }
    fn describe(&self) -> PortSchema {
        PortSchema {
            name: self.key,
            ty: self.value.name(),
        }
    }
    pub const fn is_output(&self) -> bool {
        matches!(self.kind, Kind::Output)
    }
    pub const fn check(mut ports: &[Self], required_gate: Option<&str>, manual: bool) {
        let mut after = false;
        while let [port, rest @ ..] = ports {
            after |= matches!(port.kind, Kind::AfterPacket);
            if let Some(key) = required_gate
                && matches!(port.kind, Kind::Optional)
                && port.key.len() == key.len()
            {
                let mut i = 0;
                while i < key.len() && port.key.as_bytes()[i] == key.as_bytes()[i] {
                    i += 1;
                }
                assert!(
                    i != key.len(),
                    "an optional clock requires cleanup or ignore_cleanup"
                );
            }
            ports = rest;
        }
        assert!(
            after == manual,
            "use an AfterPacket port with #[on(after_packet(manual))]"
        );
    }
    pub const fn output_count(ports: &[Self]) -> usize {
        let mut count = 0;
        let mut i = 0;
        while i < ports.len() {
            count += ports[i].is_output() as usize;
            i += 1;
        }
        assert!(count != 0, "Io needs at least one output");
        count
    }
    pub const fn outputs<const N: usize>(mut ports: &[Self]) -> [Self; N] {
        let mut outputs = [ports[0]; N];
        let mut i = 0;
        while let [port, rest @ ..] = ports {
            if port.is_output() {
                outputs[i] = *port;
                i += 1;
            }
            ports = rest;
        }
        outputs
    }
}

#[doc(hidden)]
pub trait Port<'a>: sealed::Port + Sized {
    type Layout: 'static;
    const SPEC: Spec;
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout;
    /// # Safety
    /// `layout` is the field bound for this port and graph. Outputs must be unique.
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, local: &'a Local) -> Self;
}

/// # Safety
/// The derive binds and opens each field once, using the identical port type and name.
#[doc(hidden)]
pub unsafe trait Io<'a>: Sized {
    type Layout: 'static;
    const PORTS: &'static [Spec];
    const OUTPUTS: &'static [Spec];
    fn inputs() -> impl Iterator<Item = &'static Spec> + Clone {
        Self::PORTS
            .iter()
            .filter(|p| !matches!(p.kind, Kind::Context | Kind::AfterPacket | Kind::Output))
    }
    fn layout(wiring: &mut Wiring<'_>) -> Self::Layout;
    /// # Safety
    /// The caller has exclusive access to the current node's outputs during this callback.
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, local: &'a Local) -> Self;
}

pub(crate) type Ports<C> = <C as Calculation>::Io<'static>;

mod sealed {
    use super::*;
    pub trait Port {}
    pub trait ValueKind: Sized + 'static {
        type Read<'a>;
        const TYPE: PortType;
        unsafe fn stored<'a>(frame: &'a Frame<'_>, offset: u32) -> &'a Self {
            // SAFETY: primitive values are stored directly at the port's typed offset.
            unsafe { &*frame.data.add(offset as usize).cast::<Self>() }
        }
        fn read(&self) -> Self::Read<'_>;
        fn on_invalidate(_: &Output<'_, Self>) {}
        fn store(self, output: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool);
    }
}
use sealed::ValueKind;

/// A signal value that can be captured by a generic calculation.
pub trait PortValue: ValueKind + Clone {
    #[doc(hidden)]
    const PORT_TYPE: PortType = Self::TYPE;
}
impl<T: ValueKind + Clone> PortValue for T {}

/// A value you can read even when invalid. For `f64`, that value is NaN.
pub trait AlwaysReadable: for<'a> ValueKind<Read<'a> = Self> {}
impl AlwaysReadable for f64 {}

#[derive(Clone, Serialize)]
struct PortSchema {
    name: &'static str,
    #[serde(rename = "type")]
    ty: &'static str,
}

#[derive(Clone, Serialize)]
struct InputSchema {
    #[serde(flatten)]
    port: PortSchema,
    kind: Kind,
}

#[derive(Clone, Serialize)]
pub struct SignalSchema {
    pub(crate) name: std::borrow::Cow<'static, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generic: Option<&'static str>,
    doc: &'static str,
    inputs: Vec<InputSchema>,
    params: Vec<crate::params::ParamSchema>,
    outputs: Vec<PortSchema>,
}

impl SignalSchema {
    pub(crate) fn input_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.inputs.iter().map(|i| i.port.name)
    }

    fn fields(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.input_names().chain(self.params.iter().map(|p| p.name))
    }

    pub(crate) fn check_keys(&self, config: &SignalConfig) -> Result<(), BuildError> {
        for key in config.params.keys() {
            if !self.fields().any(|field| field == key) {
                if self.outputs.len() > 1 {
                    let names = self
                        .outputs
                        .iter()
                        .map(|o| o.name)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(BuildError::invalid(
                        config,
                        key,
                        format!("unknown setting; reference an output by name: {names}"),
                    ));
                }
                return Err(BuildError::invalid(config, key, "unknown setting"));
            }
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn schema<C: Calculation, P: crate::params::Params>(doc: &'static str) -> SignalSchema {
    let inputs = Ports::<C>::inputs()
        .map(|s| InputSchema {
            port: s.describe(),
            kind: s.kind,
        })
        .collect();
    let mut params = Vec::new();
    P::describe(&mut params);
    let outputs = Ports::<C>::OUTPUTS.iter().map(Spec::describe).collect();
    let suffix = match C::VARIANT {
        None | Some(PortType::Number) => "",
        Some(PortType::Integer) => "Integer",
        Some(PortType::Text) => "Text",
        Some(PortType::Named(ty)) => ty.name,
    };
    let name = if suffix.is_empty() {
        C::NAME.into()
    } else {
        format!("{}{suffix}", C::NAME).into()
    };
    let generic = C::VARIANT.map(|_| C::NAME);
    let schema = SignalSchema {
        name,
        generic,
        doc,
        inputs,
        params,
        outputs,
    };
    let mut seen = std::collections::BTreeSet::new();
    for key in schema.fields() {
        assert!(
            !matches!(key, "type" | "id"),
            "{}: reserved field {key:?}",
            C::NAME
        );
        assert!(seen.insert(key), "{}: duplicate field {key:?}", C::NAME);
    }
    schema
}

pub(crate) fn build<C: Calculation>(config: &SignalConfig) -> Result<Definition, BuildError> {
    let signal = C::build(config)?;
    let subscriptions = signal.subscriptions();
    if subscriptions.clock == Some(0) {
        return Err(BuildError::invalid(
            config,
            "clock",
            "interval must be positive",
        ));
    }
    if let Some(gate) = subscriptions.gate
        && !Ports::<C>::inputs().any(|p| {
            p.key == gate
                && matches!(p.kind, Kind::Required | Kind::Optional)
                && matches!(p.value, PortType::Number)
        })
    {
        return Err(BuildError::invalid(
            config,
            gate,
            "gating clock must be a numeric input",
        ));
    }
    let parse = |spec: &Spec| -> Result<Vec<SignalId>, BuildError> {
        let key = spec.key;
        if matches!(spec.kind, Kind::List) {
            return crate::params::array(config, key)?
                .iter()
                .map(|v| {
                    v.as_str().map(SignalId::from).ok_or_else(|| {
                        BuildError::invalid(config, key, "array values must be signal id strings")
                    })
                })
                .collect();
        }
        let optional = matches!(spec.kind, Kind::Optional);
        match config.params.get(key) {
            None | Some(serde_json::Value::Null) if optional => Ok(Vec::new()),
            None => Err(BuildError::missing(config, key)),
            Some(serde_json::Value::String(id)) => Ok(vec![SignalId::from(id.as_str())]),
            _ => Err(BuildError::invalid(
                config,
                key,
                if optional {
                    "must be a signal id string or null"
                } else {
                    "must be a signal id string"
                },
            )),
        }
    };
    let inputs = Ports::<C>::inputs()
        .map(|spec| Ok((spec, parse(spec)?)))
        .collect::<Result<_, BuildError>>()?;
    Ok(Definition::new(signal, inputs, subscriptions))
}

/// Shared depth calculations for the current book update.
#[derive(Clone, Copy)]
pub struct BookPricing<'a> {
    context: &'a SignalContext,
    exclude_own_orders: bool,
}
impl sealed::Port for BookPricing<'_> {}
impl<'a> Port<'a> for BookPricing<'a> {
    type Layout = ();
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn layout(_: &mut Wiring<'_>, _: &'static str) {}
    unsafe fn view(_: &'a (), frame: &'a Frame<'a>, _: &'a Local) -> Self {
        Self {
            context: frame.cold.ctx,
            exclude_own_orders: false,
        }
    }
}

// Static dispatch keeps the cursor walk specialized for each book view.
macro_rules! pricing_method {
    ($name:ident, $($arg:ident: $ty:ty),+) => {
        pub fn $name(self, feed: &Feed, $($arg: $ty),+) -> Option<f64> {
            if self.exclude_own_orders && let Some(own) = self.context.own_resting_orders(feed.instrument()) {
                let book = crate::book_pricing::BookWithoutOwn { feed, own };
                self.context.adjusted_pricing_cache.borrow_mut().$name(&book, $($arg),+)
            } else {
                self.context.book_pricing_cache.borrow_mut().$name(feed, $($arg),+)
            }
        }
    };
}

impl BookPricing<'_> {
    pub fn excluding_own_orders(self, exclude_own_orders: bool) -> Self {
        Self {
            exclude_own_orders,
            ..self
        }
    }

    pricing_method!(price_for_size, side: Side, target_qty: f64,
        invalid_if_out_of_size: bool, max_depth_bps: Option<f64>);
    pricing_method!(price_for_notional, side: Side, target_notional: f64,
        invalid_if_out_of_size: bool, max_depth_bps: Option<f64>);
    pricing_method!(price_for_resting_quantity, resting_side: Side, levels: usize,
        max_size: Option<f64>, max_depth_bps: f64);
}

#[derive(Clone, Copy)]
pub struct OwnOrders<'a>(&'a SignalContext, Option<&'a BookLayout>);

pub(crate) type OrderDepth = (std::sync::Arc<[InstrumentId]>, [usize; 2]);

#[doc(hidden)]
pub struct BookLayout {
    instruments: std::sync::Arc<[InstrumentId]>,
    slots: Box<[u32]>,
    depth: [usize; 2],
}

impl sealed::Port for OwnOrders<'_> {}
impl<'a> Port<'a> for OwnOrders<'a> {
    type Layout = Option<BookLayout>;
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn layout(wiring: &mut Wiring<'_>, _: &'static str) -> Self::Layout {
        let (instruments, depth) = wiring.own_orders.as_ref()?;
        if *depth == [0, 0] {
            return None;
        }
        let slots = instruments
            .iter()
            .map(|id| wiring.context.request_book(id, *depth))
            .collect();
        Some(BookLayout {
            instruments: instruments.clone(),
            slots,
            depth: *depth,
        })
    }
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, _: &'a Local) -> Self {
        Self(frame.cold.ctx, layout.as_ref())
    }
}
impl<'a> OwnOrders<'a> {
    pub fn get(self, instrument: &InstrumentId) -> Option<&'a crate::OwnRestingOrders> {
        self.0.own_resting_orders(instrument)
    }

    pub(crate) fn best(
        self,
        instrument: &InstrumentId,
    ) -> (Option<crate::AdjustedLevel>, Option<crate::AdjustedLevel>) {
        self.book(instrument)
            .map_or((None, None), crate::own_orders::AdjustedBook::best)
    }

    /// The level after removing our resting orders, best first on each side.
    pub fn level(
        self,
        instrument: &InstrumentId,
        side: monte_core::Side,
        index: usize,
    ) -> Option<&'a crate::AdjustedLevel> {
        if index >= self.1?.depth[usize::from(side == Side::Sell)] {
            return None;
        }
        self.book(instrument)?.level(side, index)
    }

    fn book(self, instrument: &InstrumentId) -> Option<&'a crate::own_orders::AdjustedBook> {
        let layout = self.1?;
        let i = layout.instruments.iter().position(|id| id == instrument)?;
        Some(&self.0.adjusted_books[layout.slots[i] as usize])
    }
}

#[derive(Clone, Copy)]
pub struct Now<'a>(&'a SignalContext);
impl sealed::Port for Now<'_> {}
impl<'a> Port<'a> for Now<'a> {
    type Layout = ();
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn layout(_: &mut Wiring<'_>, _: &'static str) {}
    unsafe fn view(_: &'a (), frame: &'a Frame<'a>, _: &'a Local) -> Self {
        Self(frame.cold.ctx)
    }
}
impl Now<'_> {
    pub fn ns(self) -> u64 {
        self.0.now_ns()
    }
}

#[doc(hidden)]
pub trait Instruments {
    fn instruments(&self) -> &[InstrumentId];
}
impl Instruments for InstrumentId {
    fn instruments(&self) -> &[InstrumentId] {
        std::slice::from_ref(self)
    }
}
impl Instruments for Option<InstrumentId> {
    fn instruments(&self) -> &[InstrumentId] {
        self.as_slice()
    }
}
#[doc(hidden)]
#[derive(Default)]
pub struct Subscriptions {
    pub book: Vec<InstrumentId>,
    pub book_reach: crate::BookReach,
    pub trade: Vec<InstrumentId>,
    pub scalar: Vec<InstrumentId>,
    pub market_data: Option<(Vec<InstrumentId>, crate::MarketDataUpdateFilter)>,
    pub own_orders: Option<OrderDepth>,
    pub callbacks: Vec<(usize, &'static Callback)>,
    pub candle: Vec<InstrumentId>,
    pub clock: Option<u64>,
    pub gate: Option<&'static str>,
    pub before: bool,
}
impl Subscriptions {
    pub(crate) fn active(&self, route: Route) -> bool {
        match route {
            Route::Cleanup => false, // Uses the change bit.
            Route::BeforeEndOfPacket => self.before,
            Route::Clock => self.clock.is_some(),
            Route::Book | Route::MultiBook => !self.book.is_empty(),
            Route::Trade => !self.trade.is_empty(),
            Route::Scalar => !self.scalar.is_empty(),
            Route::MarketData => self
                .market_data
                .as_ref()
                .is_some_and(|(ids, filter)| !ids.is_empty() && filter.bits() != 0),
            Route::OwnOrders => self
                .own_orders
                .as_ref()
                .is_some_and(|(ids, _)| !ids.is_empty()),
            Route::Candle => !self.candle.is_empty(),
            Route::Startup
            | Route::Change
            | Route::Now
            | Route::AfterPacket
            | Route::ClockReset => true,
        }
    }

    pub(crate) fn bit(&self, route: Route) -> Option<usize> {
        self.callbacks
            .iter()
            .find_map(|&(i, c)| c.0.contains(&route).then_some(i))
    }

    pub(crate) fn feeds(&self) -> impl Iterator<Item = &InstrumentId> {
        let raw = self
            .market_data
            .as_ref()
            .map_or(&[][..], |(instruments, _)| instruments);
        let own = self
            .own_orders
            .as_ref()
            .map_or(&[][..], |(instruments, _)| instruments);
        self.book
            .iter()
            .chain(&self.trade)
            .chain(&self.scalar)
            .chain(raw)
            .chain(own)
    }
}

/// Queue this signal's manual packet-end callback once for this packet.
pub struct AfterPacket<'a>(&'a Frame<'a>, u32);

impl AfterPacket<'_> {
    #[inline(always)]
    pub fn schedule(&self) {
        // SAFETY: layout binds this port to the same signal's packet-end bit.
        unsafe {
            self.0.schedule_after(self.1);
        }
    }
}

impl sealed::Port for AfterPacket<'_> {}
impl<'a> Port<'a> for AfterPacket<'a> {
    type Layout = u32;
    const SPEC: Spec = Spec::new(Kind::AfterPacket, PortType::Number);
    fn layout(wiring: &mut Wiring<'_>, _: &'static str) -> u32 {
        wiring.after.unwrap() as u32
    }
    unsafe fn view(index: &'a u32, frame: &'a Frame<'a>, _: &'a Local) -> Self {
        Self(frame, *index)
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Address {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
}

pub struct Input<'a, T: ValueKind> {
    frame: &'a Frame<'a>,
    address: Address,
    value: PhantomData<&'a T>,
}

impl<'a, T: ValueKind> Input<'a, T> {
    #[inline(always)]
    fn stored(self) -> Option<&'a T> {
        if !self.is_valid() {
            return None;
        }
        // SAFETY: the builder checked the type and the source precedes this node.
        Some(unsafe { T::stored(self.frame, self.address.offset) })
    }
    #[inline(always)]
    pub fn get(self) -> Option<T::Read<'a>> {
        self.stored().map(T::read)
    }
    pub fn cloned(self) -> Option<T>
    where
        T: PortValue,
    {
        self.stored().cloned()
    }
    #[inline(always)]
    pub fn is_valid(self) -> bool {
        self.frame.valid(self.address.slot)
    }
    pub fn fired(self) -> Option<T::Read<'a>> {
        let slot = self.address.slot;
        if self.frame.output_bits(slot).get().written & (1 << (slot % 64)) != 0 {
            self.get()
        } else {
            None
        }
    }
}

impl<T: AlwaysReadable> Input<'_, T> {
    /// Reads the stored value without checking validity.
    #[inline(always)]
    pub fn read_raw(self) -> T {
        // SAFETY: the builder checked the type, and the slot is initialized even when invalid.
        unsafe { T::stored(self.frame, self.address.offset) }.read()
    }
}

impl Input<'_, f64> {
    pub fn active(self) -> bool {
        self.get().is_some_and(|n| n != 0.0)
    }
}

fn address(wiring: &Wiring<'_>, id: &SignalId) -> Address {
    let slot = wiring.context.signal_indices[id];
    Address {
        slot: slot as u32,
        offset: wiring.offsets[slot],
    }
}

impl<T: ValueKind> sealed::Port for Input<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Input<'a, T> {
    type Layout = Address;
    const SPEC: Spec = Spec::new(Kind::Required, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        address(wiring, &wiring.input(key)[0])
    }
    #[inline(always)]
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, _: &'a Local) -> Self {
        Self {
            frame,
            address: *layout,
            value: PhantomData,
        }
    }
}

impl<T: ValueKind> sealed::Port for Option<Input<'_, T>> {}
impl<'a, T: ValueKind> Port<'a> for Option<Input<'a, T>> {
    type Layout = Address;
    const SPEC: Spec = Spec::new(Kind::Optional, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        wiring.input(key).first().map_or(
            Address {
                slot: u32::MAX,
                offset: 0,
            },
            |id| address(wiring, id),
        )
    }
    #[inline(always)]
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, _: &'a Local) -> Self {
        (layout.slot != u32::MAX).then_some(Input {
            frame,
            address: *layout,
            value: PhantomData,
        })
    }
}

pub struct Inputs<'a, T: ValueKind> {
    frame: &'a Frame<'a>,
    addresses: &'a [Address],
    value: PhantomData<&'a T>,
}

impl<T: ValueKind> sealed::Port for Inputs<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Inputs<'a, T> {
    type Layout = Span;
    const SPEC: Spec = Spec::new(Kind::List, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Span {
        let addresses = wiring
            .input(key)
            .iter()
            .map(|id| address(wiring, id))
            .collect();
        wiring.arena.slice(addresses)
    }
    #[inline(always)]
    unsafe fn view(span: &'a Span, frame: &'a Frame<'a>, _: &'a Local) -> Self {
        // SAFETY: layout stored a slice of exactly Address in this frame's arena.
        Self {
            frame,
            addresses: unsafe { frame.slice(*span) },
            value: PhantomData,
        }
    }
}

impl<'a, T: ValueKind> Inputs<'a, T> {
    pub fn len(self) -> usize {
        self.addresses.len()
    }
    pub fn is_empty(self) -> bool {
        self.addresses.is_empty()
    }
    #[inline(always)]
    fn at(self, address: Address) -> Input<'a, T> {
        Input {
            frame: self.frame,
            address,
            value: PhantomData,
        }
    }
    pub fn get(self, index: usize) -> Option<T::Read<'a>> {
        self.at(*self.addresses.get(index)?).get()
    }
    pub fn iter(self) -> impl ExactSizeIterator<Item = Option<T::Read<'a>>> {
        self.addresses.iter().map(move |&s| self.at(s).get())
    }
}

impl<T: AlwaysReadable> Inputs<'_, T> {
    /// Reads each stored value without checking validity.
    pub fn iter_raw(self) -> impl ExactSizeIterator<Item = T> {
        self.addresses.iter().map(move |&s| self.at(s).read_raw())
    }
}

macro_rules! copy_port {
    ($name:ident) => {
        impl<T: ValueKind> Copy for $name<'_, T> {}
        impl<T: ValueKind> Clone for $name<'_, T> {
            fn clone(&self) -> Self {
                *self
            }
        }
    };
}
copy_port!(Input);
copy_port!(Inputs);

pub struct Output<'a, T: ValueKind> {
    out: &'a Out,
    frame: &'a Frame<'a>,
    local: &'a Local,
    value: PhantomData<&'a mut T>,
}

impl<T: ValueKind> sealed::Port for Output<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Output<'a, T> {
    type Layout = Out;
    const SPEC: Spec = Spec::new(Kind::Output, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Out {
        wiring.output(key)
    }
    #[inline(always)]
    unsafe fn view(out: &'a Out, frame: &'a Frame<'a>, local: &'a Local) -> Self {
        Self {
            out,
            frame,
            local,
            value: PhantomData,
        }
    }
}

impl<T: ValueKind> Output<'_, T> {
    #[inline(always)]
    fn valid(&self) -> bool {
        self.frame.valid(self.out.slot)
    }

    pub(crate) fn matches(&self, input: Input<'_, T>) -> bool
    where
        T: ValueEq,
    {
        match (self.valid(), input.stored()) {
            (false, None) => true,
            (true, Some(new)) => {
                // SAFETY: the output is valid and only borrowed for the comparison.
                let old = unsafe { T::stored(self.frame, self.out.offset) };
                old.check_eq(new)
            }
            _ => false,
        }
    }

    #[inline(always)]
    fn publish(&self) {
        let word = self.frame.output_bits(self.out.slot);
        let mut bits = word.get();
        let mask = 1 << (self.out.slot % 64);
        bits.valid |= mask;
        bits.written |= mask;
        word.set(bits);
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn invalidate(self) {
        let word = self.frame.output_bits(self.out.slot);
        let mut bits = word.get();
        let mask = 1 << (self.out.slot % 64);
        if bits.valid & mask == 0 {
            return;
        }
        T::on_invalidate(&self);
        bits.valid &= !mask;
        bits.written |= mask;
        word.set(bits);
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn write(self, value: T)
    where
        T: ValueEq,
    {
        value.store(self, T::check_eq);
    }
    #[inline(always)]
    pub fn write_noeq(self, value: T) {
        value.store(self, |_, _| false);
    }
    #[inline(always)]
    pub fn write_or_invalidate(self, value: Option<T>)
    where
        T: ValueEq,
    {
        match value {
            Some(value) => self.write(value),
            None => self.invalidate(),
        }
    }
    pub fn write_or_invalidate_noeq(self, value: Option<T>) {
        match value {
            Some(value) => self.write_noeq(value),
            None => self.invalidate(),
        }
    }
}

impl ValueKind for f64 {
    type Read<'a> = f64;
    const TYPE: PortType = PortType::Number;
    #[inline(always)]
    fn read(&self) -> f64 {
        *self
    }
    #[inline(always)]
    fn on_invalidate(out: &Output<'_, Self>) {
        // SAFETY: only this port writes the number at this offset.
        unsafe {
            *out.frame.data.add(out.out.offset as usize).cast::<f64>() = f64::NAN;
        }
    }
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        if !self.is_finite() {
            return out.invalidate();
        }
        // SAFETY: only this port writes the slot, and no input aliases it.
        let old = unsafe { &mut *out.frame.data.add(out.out.offset as usize).cast::<f64>() };
        // An invalid number is NaN, unequal even to a recovering signed zero.
        if equal(old, &self) {
            return;
        }
        *old = self;
        out.publish();
    }
}

impl ValueKind for i128 {
    type Read<'a> = i128;
    const TYPE: PortType = PortType::Integer;
    fn read(&self) -> i128 {
        *self
    }
    fn store(self, out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        // SAFETY: this port owns the integer initialized by Data::new.
        let old = unsafe { &mut *out.frame.data.add(out.out.offset as usize).cast::<i128>() };
        if equal(old, &self) && out.valid() {
            return;
        }
        *old = self;
        out.publish();
    }
}

impl ValueKind for String {
    type Read<'a> = &'a str;
    const TYPE: PortType = PortType::Text;
    fn read(&self) -> &str {
        self
    }
    fn store(self, out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        out.store_text(self, equal);
    }
}

impl Output<'_, String> {
    pub fn write_str(self, value: &str) {
        self.store_text(value, PartialEq::eq);
    }
    pub fn write_str_noeq(self, value: &str) {
        self.store_text(value, |_, _| false);
    }

    #[inline]
    fn store_text<'a, S: Into<Cow<'a, str>>>(
        self,
        value: S,
        equal: impl FnOnce(&String, &S) -> bool,
    ) {
        // SAFETY: the destination is this port's String, disjoint from every input.
        let old = unsafe {
            &mut *self
                .frame
                .data
                .add(self.out.offset as usize)
                .cast::<String>()
        };
        if !equal(old, &value) {
            match value.into() {
                Cow::Borrowed(text) => text.clone_into(old),
                Cow::Owned(text) => *old = text,
            }
        } else if self.valid() {
            return;
        }
        self.publish();
    }
}

impl<T: Value> ValueKind for T {
    type Read<'a> = &'a T;
    const TYPE: PortType = PortType::Named(&NamedType {
        id: TypeId::of::<T>(),
        name: T::NAME,
        allocate: |builder| builder.push(None::<T>),
    });
    fn read(&self) -> &T {
        self
    }
    unsafe fn stored<'a>(frame: &'a Frame<'_>, offset: u32) -> &'a T {
        // SAFETY: the graph matched TypeIds. Only initialized values can become
        // valid and inputs precede the current writer.
        unsafe {
            (&*frame.data.add(offset as usize).cast::<Option<T>>())
                .as_ref()
                .unwrap_unchecked()
        }
    }
    fn store(self, mut out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        if !self.validate() {
            return out.invalidate();
        }
        if out.cell().as_ref().is_some_and(|old| equal(old, &self)) && out.valid() {
            return;
        }
        *out.cell() = Some(self);
        out.publish();
    }
}

impl<T: Value> Output<'_, T> {
    fn cell(&mut self) -> &mut Option<T> {
        // SAFETY: the borrow cannot outlive the unique port. The slot was
        // initialized by this exact type's allocator, even before its first write.
        unsafe {
            &mut *self
                .frame
                .data
                .add(self.out.offset as usize)
                .cast::<Option<T>>()
        }
    }
    /// Edits the value in place. Return `true` to wake the readers, or `false`
    /// after leaving the value as it was.
    pub fn update(mut self, change: impl FnOnce(&mut T) -> bool)
    where
        T: Default,
    {
        let value = self.cell().get_or_insert_with(T::default);
        if !change(value) {
            return;
        }
        if value.validate() {
            self.publish();
        } else {
            self.invalidate();
        }
    }
}
