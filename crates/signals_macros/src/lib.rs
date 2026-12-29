mod params;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{
    Error, Expr, FnArg, GenericParam, Ident, ImplItem, ItemImpl, ItemStruct, LitStr, Result, Type,
    parenthesized, parse::Parser, parse_macro_input,
};

#[proc_macro_derive(Params, attributes(param))]
pub fn derive_params(item: TokenStream) -> TokenStream {
    params::params(parse_macro_input!(item as syn::ItemStruct)).unwrap_or_else(Error::into_compile_error).into()
}

#[proc_macro_derive(Choice)]
pub fn derive_choice(item: TokenStream) -> TokenStream {
    params::choice(parse_macro_input!(item as syn::ItemEnum)).unwrap_or_else(Error::into_compile_error).into()
}

#[proc_macro_attribute]
pub fn signal(args: TokenStream, item: TokenStream) -> TokenStream {
    expand(args, parse_macro_input!(item as ItemImpl)).unwrap_or_else(Error::into_compile_error).into()
}

#[proc_macro_derive(Io)]
pub fn io(item: TokenStream) -> TokenStream {
    ports(parse_macro_input!(item as ItemStruct)).unwrap_or_else(Error::into_compile_error).into()
}

fn ports(item: ItemStruct) -> Result<Tokens> {
    let name = item.ident;
    let (impl_generics, ty_generics, where_clause) = item.generics.split_for_impl();
    let mut lifetimes = item.generics.lifetimes();
    let (Some(lifetime), None) = (lifetimes.next(), lifetimes.next()) else {
        return Err(Error::new_spanned(name, "Io needs one lifetime"));
    };
    let lifetime = &lifetime.lifetime;
    let layout = format_ident!("{}Layout", name);
    let vis = item.vis;
    let static_args = item.generics.type_params().map(|ty| &ty.ident);
    let layout_types = item.generics.type_params().map(|_| quote!(f64));
    let syn::Fields::Named(fields) = item.fields else {
        return Err(Error::new_spanned(name, "expected named ports"));
    };
    let mut specs = Vec::new();
    let mut members = Vec::new();
    let mut bindings = Vec::new();
    let mut views = Vec::new();
    for field in &fields.named {
        let id = field.ident.as_ref().unwrap();
        let ty = &field.ty;
        let key = id.unraw().to_string();
        let port = quote!(<#ty as ::monte_signals::author::Port<#lifetime>>);
        specs.push(quote!(#port::SPEC.named(#key)));
        members.push(quote!(#id: #port::Layout));
        bindings.push(quote!(#id: #port::layout(wiring, #key)));
        views.push(quote!(#id: unsafe { #port::view(&layout.#id, frame, local, index) }));
    }
    let ports = quote!(<#name<'static #(, #layout_types)*> as ::monte_signals::author::Io<'static>>::PORTS);
    Ok(quote! {
        #[doc(hidden)]
        #vis struct #layout #impl_generics #where_clause { #(#members,)* }
        // SAFETY: one immutable layout field per sealed port, used in the same order and type.
        unsafe impl #impl_generics ::monte_signals::author::Io<#lifetime> for #name #ty_generics #where_clause {
            type Layout = #layout<'static #(, #static_args)*>;
            const PORTS: &'static [::monte_signals::author::Spec] = &[#(#specs),*];
            const OUTPUTS: &'static [::monte_signals::author::Spec] =
                &::monte_signals::author::Spec::outputs::<{::monte_signals::author::Spec::output_count(#ports)}>(Self::PORTS);
            fn layout(wiring: &mut ::monte_signals::author::Wiring<'_>) -> Self::Layout {
                #layout { #(#bindings,)* }
            }
            #[inline(always)]
            unsafe fn view(layout: &#lifetime Self::Layout, frame: &#lifetime ::monte_signals::author::Frame<#lifetime>,
                           local: &#lifetime ::core::cell::Cell<u64>, index: u32) -> Self {
                // SAFETY: each output appears once; all fields belong to this frame's graph.
                Self { #(#views,)* }
            }
        }
    })
}

#[derive(Default)]
struct Options {
    name: Option<LitStr>,
    params: Option<Type>,
}

impl Options {
    fn parse(args: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        syn::meta::parser(|meta| {
            if meta.path.is_ident("name") && options.name.is_none() {
                options.name = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("params") && options.params.is_none() {
                options.params = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error("unknown or duplicate signal option"));
            }
            Ok(())
        })
        .parse(args)?;
        Ok(options)
    }
}

fn expand(args: TokenStream, mut block: ItemImpl) -> Result<Tokens> {
    let options = Options::parse(args)?;
    let ty = &block.self_ty;
    let doc = block.attrs.iter().filter(|a| a.path().is_ident("doc")).filter_map(|attr| {
        if let syn::Meta::NameValue(pair) = &attr.meta
            && let Expr::Lit(lit) = &pair.value && let syn::Lit::Str(text) = &lit.lit {
            Some(text.value().trim().to_owned())
        } else { None }
    }).take_while(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    let (impl_generics, _, where_clause) = block.generics.split_for_impl();
    let (variant, io_type) = match block.generics.params.len() {
        0 => (quote!(), quote!()),
        1 if let GenericParam::Type(param) = &block.generics.params[0] => {
            let t = &param.ident;
            (quote! {
                const VARIANT: Option<::monte_signals::author::PortType> =
                    Some(<#t as ::monte_signals::author::PortValue>::PORT_TYPE);
            }, quote!(, #t))
        }
        _ => return Err(Error::new_spanned(&block.generics, "expected a single value type")),
    };
    let mut io = None;
    let mut params = options.params;
    let name = options.name.ok_or_else(|| Error::new_spanned(ty, "expected name = \"...\""))?;
    let mut init = None;
    let mut declared = std::collections::BTreeSet::new();
    let mut handlers = Vec::new();
    let mut feed_fields = Vec::new();
    let mut book = None;
    for item in &mut block.items {
        let ImplItem::Fn(method) = item else { continue };
        let id = &method.sig.ident;
        if id == "init" && !method.attrs.iter().any(|a| a.path().is_ident("init")) {
            return Err(Error::new_spanned(id, "mark init with #[init]"));
        }
        let mut routes = Vec::new();
        let mut on = false;
        for attr in &method.attrs {
            if attr.path().is_ident("init") {
                if init.is_some() || params.is_some() {
                    return Err(Error::new_spanned(attr, "duplicate initializer"));
                }
                if let Some(FnArg::Typed(arg)) = method.sig.inputs.first() {
                    params = Some((*arg.ty).clone());
                }
                init = Some((id.clone(), method.sig.inputs.len()));
            } else if attr.path().is_ident("on") {
                if on { return Err(Error::new_spanned(attr, "put all handlers in one #[on(...)]")); }
                on = true;
                attr.parse_nested_meta(|meta| {
                    let token = meta.path.get_ident().ok_or_else(|| meta.error("expected handler kind"))?;
                    let kind = token.to_string();
                    if !declared.insert(kind.clone()) {
                        return Err(meta.error("duplicate handler kind"));
                    }
                    let event = match kind.as_str() {
                        "startup" | "change" | "cleanup" | "now" | "clock_reset" | "after_packet" => None,
                        "before_end_of_packet" => {
                            let enabled: Expr = if meta.input.peek(syn::token::Paren) {
                                let arg;
                                parenthesized!(arg in meta.input);
                                let condition = arg.parse()?;
                                if !arg.is_empty() { return Err(arg.error("expected one subscription condition")); }
                                condition
                            } else { syn::parse_quote!(true) };
                            feed_fields.push(quote!(before: #enabled,));
                            None
                        }
                        "while_active" => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            let clock: Ident = arg.parse()?;
                            if !arg.is_empty() { return Err(arg.error("expected one clock input")); }
                            let key = clock.unraw().to_string();
                            feed_fields.push(quote!(gate: Some(#key),));
                            return Ok(());
                        }
                        "ignore_cleanup" => return Ok(()),
                        "clock" => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            let key: Ident = arg.parse()?;
                            if !arg.is_empty() { return Err(arg.error("expected one clock interval field")); }
                            feed_fields.push(quote!(clock: ::core::option::Option::<u64>::from(self.#key),));
                            None
                        }
                        "book" => Some(quote!(FeedBookUpdate<'_>)),
                        "multi_book" => Some(quote!(FeedMultiLevelBookUpdate<'_>)),
                        "trade" => Some(quote!(FeedTradeUpdate<'_>)),
                        "scalar" => Some(quote!(FeedScalarUpdate<'_>)),
                        "own_orders" => Some(quote!(InstrumentId)),
                        "candle" => Some(quote!(Candle)),
                        "market_data" => Some(quote!(MarketDataUpdate)),
                        _ => return Err(meta.error("unknown handler kind")),
                    };
                    if event.is_some() {
                        let arg;
                        parenthesized!(arg in meta.input);
                        let key: Ident = arg.parse()?;
                        let ids = quote!(::monte_signals::author::Instruments::instruments(&self.#key).to_vec());
                        if kind == "market_data" {
                            arg.parse::<syn::Token![,]>()?;
                            let filter: Expr = arg.parse()?;
                            feed_fields.push(quote!(market_data: Some((#ids, #filter)),));
                        } else if kind == "own_orders" {
                            arg.parse::<syn::Token![,]>()?;
                            let depth: Expr = arg.parse()?;
                            feed_fields.push(quote!(own_orders: Option::<[usize; 2]>::from(#depth).map(|depth| (#ids, depth)),));
                        } else if matches!(kind.as_str(), "book" | "multi_book") {
                            if kind == "book" && !arg.is_empty() {
                                arg.parse::<syn::Token![,]>()?;
                                let reach: Expr = arg.parse()?;
                                feed_fields.push(quote!(book_reach: #reach,));
                            }
                            match &book {
                                Some(previous) if previous != &key => return Err(arg.error("book and multi_book must use the same instrument field")),
                                Some(_) => {}
                                None => {
                                    feed_fields.push(quote!(book: #ids,));
                                    book = Some(key);
                                }
                            }
                        } else {
                            feed_fields.push(quote!(#token: #ids,));
                        }
                        if !arg.is_empty() { return Err(arg.error("unexpected subscription argument")); }
                    }
                    routes.push((token.clone(), event));
                    Ok(())
                })?;
            }
        }
        if !routes.is_empty() {
            if method.attrs.iter().any(|a| a.path().is_ident("init")) {
                return Err(Error::new_spanned(id, "an initializer cannot be a handler"));
            }
            for (route, event) in routes {
                let entry = format_ident!("__monte_{}", route);
                if event.is_some() && !matches!(method.sig.inputs.last(), Some(FnArg::Typed(arg)) if matches!(*arg.ty, Type::Reference(_))) {
                    return Err(Error::new_spanned(id, "feed handlers take the event by reference as their last argument"));
                }
                let n = method.sig.inputs.len() - usize::from(event.is_some());
                let view = match n {
                    1 => None,
                    2 => {
                        let Some(FnArg::Typed(arg)) = method.sig.inputs.iter().nth(1) else {
                            return Err(Error::new_spanned(id, "expected an io argument"));
                        };
                        let Type::Path(mut path) = (*arg.ty).clone() else {
                            return Err(Error::new_spanned(arg, "pass io by value"));
                        };
                        path.path.segments.last_mut().unwrap().arguments = syn::PathArguments::None;
                        io.get_or_insert(path);
                        Some(quote!(unsafe { <<Self as ::monte_signals::Calculation>::Io<'_> as ::monte_signals::author::Io<'_>>::view(&node.ports, frame, &local, node.index) },))
                    }
                    _ => return Err(Error::new_spanned(id, "expected self, optional io, and the event if any")),
                };
                let arg = event.as_ref().map(|_| quote!(__event));
                let event = event.map(|ty| quote!(, __event: &::monte_signals::prelude::#ty));
                handlers.push((route, entry, id.clone(), event, view, arg));
            }
            if !method.attrs.iter().any(|a| a.path().is_ident("inline")) {
                method.attrs.push(syn::parse_quote!(#[inline(always)]));
            }
        }
        method.attrs.retain(|a| !a.path().is_ident("on") && !a.path().is_ident("init"));
    }
    if declared.contains("while_active") && !declared.contains("change") {
        return Err(Error::new_spanned(ty, "while_active requires change"));
    }
    if declared.contains("cleanup") && !declared.contains("change") {
        return Err(Error::new_spanned(ty, "cleanup requires change"));
    }
    if declared.contains("ignore_cleanup") && (!declared.contains("change") || declared.contains("cleanup")) {
        return Err(Error::new_spanned(ty, "use ignore_cleanup with change instead of cleanup"));
    }
    if declared.contains("change") && !declared.contains("cleanup") && !declared.contains("ignore_cleanup") && !declared.contains("while_active") {
        return Err(Error::new_spanned(ty, "change requires cleanup or ignore_cleanup"));
    }
    if declared.len() == 1 && declared.contains("after_packet") {
        return Err(Error::new_spanned(ty, "after_packet needs another handler to schedule it"));
    }
    let io = io.ok_or_else(|| Error::new_spanned(ty, "at least one handler must take io"))?;
    let change = declared.contains("change");
    let single_book = declared.contains("book");
    let now = declared.contains("now");
    let after = declared.contains("after_packet");
    let clock_reset = declared.contains("clock_reset");
    if clock_reset && !declared.contains("clock") {
        return Err(Error::new_spanned(ty, "clock_reset requires clock"));
    }
    let mut routes = Vec::new();
    let mut wrappers = Vec::new();
    for (route, entry, id, event, view, arg) in handlers {
        let schedule = (after && !matches!(route.to_string().as_str(), "startup" | "cleanup" | "after_packet"))
            .then(|| quote!(unsafe { frame.schedule_after(node.index) };));
        let reset = (clock_reset && route == "clock").then(|| quote!(unsafe { frame.schedule_reset(node.index) };));
        routes.push(quote!(#route: Some(Self::#entry),));
        wrappers.push(quote! {
            unsafe fn #entry(ptr: *mut u8, frame: &::monte_signals::author::Frame<'_> #event) -> u64 {
                let local = ::core::cell::Cell::new(0u64);
                // SAFETY: only the graph invokes this wrapper with its matching typed node.
                let node = unsafe { &mut *ptr.cast::<::monte_signals::author::Node<Self>>() };
                let () = node.signal.#id(#view #arg);
                #schedule
                #reset
                local.get()
            }
        });
    }
    if single_book && !declared.contains("multi_book") {
        routes.push(quote!(multi_book: Some(Self::__monte_multi_book),));
        wrappers.push(quote! {
            unsafe fn __monte_multi_book(ptr: *mut u8, frame: &::monte_signals::author::Frame<'_>,
                                        event: &::monte_signals::prelude::FeedMultiLevelBookUpdate<'_>) -> u64 {
                // SAFETY: the single and multi-book handlers use the same typed node.
                unsafe { Self::__monte_book(ptr, frame, &event.as_book_update()) }
            }
        });
    }
    let make = match init {
        Some((id, 0)) => quote!(Self::#id()),
        Some((id, 1)) => quote!(Self::#id(params)),
        Some((id, 2)) => quote!(Self::#id(params, __config)),
        Some((id, _)) => return Err(Error::new_spanned(id, "init takes params and optionally &SignalConfig")),
        None if params.is_some() => quote!(Ok(params)),
        None => quote!(Ok(Self::default())),
    };
    let read = params.as_ref().map(|ty| quote!(let params = <#ty as ::monte_signals::params::Params>::parse(__config)?;));
    let params = params.unwrap_or_else(|| syn::parse_quote!(()));
    Ok(quote! {
        #block
        impl #impl_generics #ty #where_clause { #(#wrappers)* }
        // SAFETY: every wrapper opens exactly Node<Self> with the Io type below.
        unsafe impl #impl_generics ::monte_signals::Calculation for #ty #where_clause {
            type Layout = <#io<'static #io_type> as ::monte_signals::author::Io<'static>>::Layout;
            const HANDLERS: &'static ::monte_signals::author::Handlers = &::monte_signals::author::Handlers {
                #(#routes)*
                ..::monte_signals::author::Handlers::EMPTY
            };
            type Io<'a> = #io<'a #io_type>;
            #variant
            const NAME: &'static str = #name;
            fn build(__config: &::monte_signals::author::SignalConfig) -> ::core::result::Result<Self, ::monte_signals::BuildError> {
                #read
                #make
            }
            fn schema() -> ::monte_signals::author::SignalSchema {
                ::monte_signals::author::schema::<Self, #params>(#doc)
            }
            fn subscriptions(&self) -> ::monte_signals::author::Subscriptions {
                ::monte_signals::author::Subscriptions {
                    #(#feed_fields)*
                    change: #change,
                    single_book: #single_book,
                    now: #now,
                    ..::core::default::Default::default()
                }
            }
        }
    })
}
