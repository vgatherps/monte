use crate::data::Arena;
#[doc(hidden)]
pub use crate::data::OutputBits;
use crate::nodes::Definition;
pub use crate::nodes::{Callback, Event, Frame, Hot, Node, Out, Route, Wiring};
use crate::context::SignalContext;
use crate::{BuildError, Calculation};
use std::borrow::Cow;
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::Feed;
use serde::Serialize;
use std::any::TypeId;
use std::cell::Cell;
use std::marker::PhantomData;

/// A named value travels between signals, never to a sampled column.
/// Its output holds the default until a signal writes it, but reads as invalid.
pub trait Value: Default + 'static {
    const NAME: &'static str;
    fn validate(&self) -> bool {
        true
    }
}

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
    pub(crate) allocate: fn(&mut Arena) -> u32,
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
pub(crate) enum Kind {
    #[serde(rename = "one")]
    Required,
    Optional,
    List,
    Context,
    AfterPacket,
    ClockReset,
    Output,
}

impl Spec {
    pub(crate) const fn new(kind: Kind, value: PortType) -> Self {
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
    /// Which of a signal's outputs the port at `index` is.
    pub const fn output_index(ports: &[Self], index: usize) -> usize {
        let (mut count, mut i) = (0, 0);
        while i < index {
            count += ports[i].is_output() as usize;
            i += 1;
        }
        count
    }
    pub const fn is_output(&self) -> bool {
        matches!(self.kind, Kind::Output)
    }
    pub const fn check(mut ports: &[Self], after_packet: bool, clock_reset: bool) {
        let mut after = false;
        let mut reset = false;
        let mut output = false;
        while let [port, rest @ ..] = ports {
            after |= matches!(port.kind, Kind::AfterPacket);
            reset |= matches!(port.kind, Kind::ClockReset);
            output |= port.is_output();
            ports = rest;
        }
        assert!(output, "Io needs at least one output");
        assert!(
            after == after_packet,
            "use an AfterPacket port with #[on(after_packet)]"
        );
        assert!(
            reset == clock_reset,
            "use a ClockReset port with #[on(clock_reset)]"
        );
    }
}

#[doc(hidden)]
pub trait Port<'a>: sealed::Port + Sized {
    type Layout: 'static;
    const SPEC: Spec;
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout;
    /// # Safety
    /// `layout` is the field bound for this port and graph. Outputs must be unique.
    unsafe fn view(layout: &'a Self::Layout, hot: Hot<'a>, fired: &'a Cell<bool>) -> Self;
    /// The readers to wake if this port is an output.
    #[inline(always)]
    fn readers(_: &Self::Layout) -> Option<&Out> {
        None
    }
}

/// # Safety
/// The derive binds and opens each field once, using the identical port type and name.
#[doc(hidden)]
pub unsafe trait Io<'a>: Sized {
    type Layout: 'static;
    /// One flag per port. An output sets its own when a handler writes it.
    type Fired: 'a;
    fn fired() -> Self::Fired;
    const PORTS: &'static [Spec];
    fn inputs() -> impl Iterator<Item = &'static Spec> + Clone {
        Self::PORTS
            .iter()
            .filter(|p| matches!(p.kind, Kind::Required | Kind::Optional | Kind::List))
    }
    fn outputs() -> impl Iterator<Item = &'static Spec> {
        Self::PORTS.iter().filter(|p| p.is_output())
    }
    fn layout(wiring: &mut Wiring<'_>) -> Self::Layout;
    /// # Safety
    /// The caller has exclusive access to the current node's outputs during this callback.
    unsafe fn view(layout: &'a Self::Layout, hot: Hot<'a>, fired: &'a Self::Fired) -> Self;
    /// Wakes readers in later words and returns those in the callback's own word.
    fn wake<const FAR: u8, const EARLY: bool>(
        layout: &Self::Layout,
        frame: &Frame<'_>,
        fired: &Self::Fired,
    ) -> u64;
}

pub(crate) type Ports<C> = <C as Calculation>::Io<'static>;

mod sealed {
    use super::*;
    pub trait Port {}
    pub trait ValueKind: Sized + 'static {
        type Read<'a>;
        const TYPE: PortType;
        fn read(&self) -> Self::Read<'_>;
        fn accepted(&self) -> bool {
            true
        }
        fn on_invalidate(&mut self) {}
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
    #[serde(skip_serializing_if = "Option::is_none")]
    variant: Option<&'static str>,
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
    let outputs = Ports::<C>::outputs().map(Spec::describe).collect();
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
        variant: C::VARIANT.map(PortType::name),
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

fn input<'a>(inputs: &'a [(&Spec, Vec<SignalId>)], key: &str) -> &'a [SignalId] {
    &inputs.iter().find(|(spec, _)| spec.key == key).unwrap().1
}

pub struct Setup<'a> {
    pub config: &'a SignalConfig,
    inputs: &'a [(&'static Spec, Vec<SignalId>)],
}

impl Setup<'_> {
    pub fn count(&self, key: &str) -> usize {
        input(self.inputs, key).len()
    }

    pub fn invalid(&self, field: &str, message: impl Into<String>) -> BuildError {
        BuildError::invalid(self.config, field, message)
    }
}

pub(crate) fn build<C: Calculation>(config: &SignalConfig) -> Result<Definition, BuildError> {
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
        .collect::<Result<Vec<_>, BuildError>>()?;
    let setup = Setup {
        config,
        inputs: &inputs,
    };
    let signal = C::build(&setup)?;
    let mut subscriptions = signal.subscriptions();
    subscriptions.declared = C::CALLBACKS.into();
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
    unsafe fn view(_: &'a (), hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self {
            context: hot.frame.ctx,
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
        let (instruments, depth) = wiring.subs.own_orders.as_ref()?;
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
    unsafe fn view(layout: &'a Self::Layout, hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self(hot.frame.ctx, layout.as_ref())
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
    unsafe fn view(_: &'a (), hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self(hot.frame.ctx)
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
    pub declared: Cow<'static, [Callback]>,
    pub callbacks: Vec<(usize, Callback)>,
    pub candle: Vec<InstrumentId>,
    pub clock: Option<u64>,
    pub before: bool,
}
impl Subscriptions {
    pub(crate) fn active(&self, route: Route) -> bool {
        match route {
            Route::Cleanup => false,
            Route::Clock => self.clock.is_some(),
            Route::BeforeEndOfPacket => self.before,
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
            .find_map(|&(i, c)| c.routes.contains(&route).then_some(i))
    }

    pub(crate) fn feeds(&self) -> impl Iterator<Item = &InstrumentId> {
        let raw = self
            .market_data
            .as_ref()
            .map_or(&[][..], |(instruments, _)| instruments);
        self.book
            .iter()
            .chain(&self.trade)
            .chain(&self.scalar)
            .chain(raw)
    }
}

/// Queue this signal's packet-end callback once for this packet.
pub struct AfterPacket<'a>(&'a [Cell<u64>], u32);

impl AfterPacket<'_> {
    #[inline(always)]
    pub fn schedule(&self) {
        let word = &self.0[self.1 as usize / 64];
        word.set(word.get() | crate::data::bit(self.1 as usize));
    }
}

impl sealed::Port for AfterPacket<'_> {}
impl<'a> Port<'a> for AfterPacket<'a> {
    type Layout = u32;
    const SPEC: Spec = Spec::new(Kind::AfterPacket, PortType::Number);
    fn layout(wiring: &mut Wiring<'_>, _: &'static str) -> u32 {
        wiring.subs.bit(Route::AfterPacket).unwrap() as u32
    }
    unsafe fn view(index: &'a u32, hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self(hot.frame.after, *index)
    }
}

/// Queue this signal's clock reset once for this packet.
pub struct ClockReset<'a>(&'a [Cell<u64>], u32);

impl ClockReset<'_> {
    #[inline(always)]
    pub fn schedule(&self) {
        let word = &self.0[self.1 as usize / 64];
        word.set(word.get() | crate::data::bit(self.1 as usize));
    }
}

impl sealed::Port for ClockReset<'_> {}
impl<'a> Port<'a> for ClockReset<'a> {
    type Layout = u32;
    const SPEC: Spec = Spec::new(Kind::ClockReset, PortType::Number);
    fn layout(wiring: &mut Wiring<'_>, _: &'static str) -> u32 {
        wiring.subs.bit(Route::ClockReset).unwrap() as u32
    }
    unsafe fn view(index: &'a u32, hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self(hot.frame.resets, *index)
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Address {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
}

pub struct Input<'a, T: ValueKind> {
    hot: Hot<'a>,
    address: Address,
    value: PhantomData<&'a T>,
}

impl<'a, T: ValueKind> Input<'a, T> {
    #[inline(always)]
    fn raw(self) -> &'a T {
        // SAFETY: the builder checked the type and initialized every slot.
        // The graph rejects cycles, so this input cannot be our own output.
        unsafe { &*self.hot.data.add(self.address.offset as usize).cast() }
    }
    #[inline(always)]
    fn stored(self) -> Option<&'a T> {
        self.is_valid().then(|| self.raw())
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
        self.hot.valid(self.address)
    }
    /// Whether this round wrote or invalidated the input.
    #[inline(always)]
    pub fn written(self) -> bool {
        let (word, mask) = self.hot.output_bits(self.address);
        word.get().written & mask != 0
    }
    /// The value if this round wrote it and it is valid.
    #[inline(always)]
    pub fn written_valid(self) -> Option<T::Read<'a>> {
        let (word, mask) = self.hot.output_bits(self.address);
        let bits = word.get();
        (bits.written & bits.valid & mask != 0).then(|| self.raw().read())
    }
}

impl<T: AlwaysReadable> Input<'_, T> {
    /// Reads the stored value without checking validity.
    #[inline(always)]
    pub fn read_raw(self) -> T {
        self.raw().read()
    }
}

impl Input<'_, f64> {
    /// Valid and nonzero.
    #[inline(always)]
    pub fn active(self) -> bool {
        self.read_raw().abs() > 0.0
    }
}

fn addresses(wiring: &Wiring<'_>, key: &str) -> impl Iterator<Item = Address> {
    input(wiring.inputs, key)
        .iter()
        .map(|id| wiring.address(wiring.context.signal_indices[id]))
}

impl<T: ValueKind> sealed::Port for Input<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Input<'a, T> {
    type Layout = Address;
    const SPEC: Spec = Spec::new(Kind::Required, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        addresses(wiring, key).next().unwrap()
    }
    #[inline(always)]
    unsafe fn view(layout: &'a Self::Layout, hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self {
            hot,
            address: *layout,
            value: PhantomData,
        }
    }
}

impl<T: ValueKind> sealed::Port for Option<Input<'_, T>> {}
impl<'a, T: ValueKind> Port<'a> for Option<Input<'a, T>> {
    type Layout = Option<Address>;
    const SPEC: Spec = Spec::new(Kind::Optional, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        addresses(wiring, key).next()
    }
    #[inline(always)]
    unsafe fn view(layout: &'a Self::Layout, hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        layout.map(|address| Input {
            hot,
            address,
            value: PhantomData,
        })
    }
}

pub struct Inputs<'a, T: ValueKind> {
    hot: Hot<'a>,
    addresses: &'a [Address],
    value: PhantomData<&'a T>,
}

impl<T: ValueKind> sealed::Port for Inputs<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Inputs<'a, T> {
    type Layout = Box<[Address]>;
    const SPEC: Spec = Spec::new(Kind::List, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        addresses(wiring, key).collect()
    }
    #[inline(always)]
    unsafe fn view(addresses: &'a Self::Layout, hot: Hot<'a>, _: &'a Cell<bool>) -> Self {
        Self {
            hot,
            addresses,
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
            hot: self.hot,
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
    pub(crate) out: &'a Out,
    pub(crate) hot: Hot<'a>,
    pub(crate) fired: &'a Cell<bool>,
    pub(crate) value: PhantomData<&'a mut T>,
}

impl<T: ValueKind> sealed::Port for Output<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Output<'a, T> {
    type Layout = Out;
    const SPEC: Spec = Spec::new(Kind::Output, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Out {
        wiring.output(key)
    }
    #[inline(always)]
    unsafe fn view(out: &'a Out, hot: Hot<'a>, fired: &'a Cell<bool>) -> Self {
        Self {
            out,
            hot,
            fired,
            value: PhantomData,
        }
    }
    #[inline(always)]
    fn readers(out: &Out) -> Option<&Out> {
        Some(out)
    }
}

impl<T: ValueKind> Output<'_, T> {
    fn ptr(&self) -> *mut T {
        // SAFETY: this port's slot, which holds a T from the start.
        unsafe { self.hot.data.add(self.out.address.offset as usize).cast() }
    }

    #[inline(always)]
    fn stored(&self) -> Option<&T> {
        // SAFETY: only this port writes the slot.
        self.hot
            .valid(self.out.address)
            .then(|| unsafe { &*self.ptr() })
    }

    #[inline(always)]
    fn slot(&mut self) -> &mut T {
        // SAFETY: Io opens each output once per call. No input aliases it,
        // and &mut self gives exclusive access to that one view.
        unsafe { &mut *self.ptr() }
    }

    pub(crate) fn matches(&self, input: Input<'_, T>) -> bool
    where
        T: PartialEq,
    {
        self.stored() == input.stored()
    }

    #[inline(always)]
    fn publish(&self) {
        let (word, mask) = self.hot.output_bits(self.out.address);
        let mut bits = word.get();
        bits.valid |= mask;
        bits.written |= mask;
        word.set(bits);
        self.fired.set(true);
    }

    #[inline(always)]
    pub fn invalidate(mut self) {
        let (word, mask) = self.hot.output_bits(self.out.address);
        let mut bits = word.get();
        if bits.valid & mask == 0 {
            return;
        }
        self.slot().on_invalidate();
        bits.valid &= !mask;
        bits.written |= mask;
        word.set(bits);
        self.fired.set(true);
    }

    #[inline(always)]
    pub fn write(self, value: T)
    where
        T: PartialEq,
    {
        if !value.accepted() {
            self.invalidate();
        } else if self.stored() != Some(&value) {
            self.write_valid(value);
        }
    }
    /// Wakes the readers even if the value is the same.
    #[inline(always)]
    pub fn write_noeq(self, value: T) {
        if !value.accepted() {
            return self.invalidate();
        }
        self.write_valid(value);
    }
    #[inline(always)]
    fn write_valid(mut self, value: T) {
        *self.slot() = value;
        self.publish();
    }
    #[inline(always)]
    pub fn write_or_invalidate(self, value: Option<T>)
    where
        T: PartialEq,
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
    fn accepted(&self) -> bool {
        self.is_finite()
    }
    #[inline(always)]
    fn on_invalidate(&mut self) {
        *self = f64::NAN;
    }
}

impl ValueKind for i128 {
    type Read<'a> = i128;
    const TYPE: PortType = PortType::Integer;
    fn read(&self) -> i128 {
        *self
    }
}

impl ValueKind for String {
    type Read<'a> = &'a str;
    const TYPE: PortType = PortType::Text;
    fn read(&self) -> &str {
        self
    }
}

/// Text writes that reuse the output's buffer.
impl Output<'_, String> {
    pub fn write_str(self, value: &str) {
        if self.stored().is_none_or(|old| old != value) {
            self.write_str_noeq(value);
        }
    }
    pub fn write_str_noeq(mut self, value: &str) {
        value.clone_into(self.slot());
        self.publish();
    }
}

impl<T: Value> ValueKind for T {
    type Read<'a> = &'a T;
    const TYPE: PortType = PortType::Named(&NamedType {
        id: TypeId::of::<T>(),
        name: T::NAME,
        allocate: |arena| arena.push(T::default()),
    });
    fn read(&self) -> &T {
        self
    }
    fn accepted(&self) -> bool {
        self.validate()
    }
}

impl<T: Value> Output<'_, T> {
    /// The stored value, to edit in place. Readers wake only on `trigger`,
    /// so call that after any change they should see.
    pub fn untriggered_mut(&mut self) -> &mut T {
        self.slot()
    }
    /// Publishes the stored value, or invalidates it if `validate` refuses it.
    pub fn trigger(mut self) {
        if self.slot().validate() {
            self.publish();
        } else {
            self.invalidate();
        }
    }
}
