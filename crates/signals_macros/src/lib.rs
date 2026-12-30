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
    params::params(parse_macro_input!(item as syn::ItemStruct))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[proc_macro_derive(Choice)]
pub fn derive_choice(item: TokenStream) -> TokenStream {
    params::choice(parse_macro_input!(item as syn::ItemEnum))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[proc_macro_attribute]
pub fn signal(args: TokenStream, item: TokenStream) -> TokenStream {
    expand(args, parse_macro_input!(item as ItemImpl))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[proc_macro_derive(Io)]
pub fn io(item: TokenStream) -> TokenStream {
    ports(parse_macro_input!(item as ItemStruct))
        .unwrap_or_else(Error::into_compile_error)
        .into()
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
    if let Some(param) = item.generics.const_params().next() {
        return Err(Error::new_spanned(
            param,
            "Io does not support const generic parameters",
        ));
    }
    let syn::Fields::Named(fields) = item.fields else {
        return Err(Error::new_spanned(name, "expected named ports"));
    };
    let mut specs = Vec::new();
    let mut members = Vec::new();
    let mut bindings = Vec::new();
    let mut views = Vec::new();
    let mut wakes = Vec::new();
    let count = fields.named.len();
    let io = quote!(<Self as ::monte_signals::author::Io<#lifetime>>);
    for (i, field) in fields.named.iter().enumerate() {
        let id = field.ident.as_ref().unwrap();
        let ty = &field.ty;
        let key = id.unraw().to_string();
        let port = quote!(<#ty as ::monte_signals::author::Port<#lifetime>>);
        specs.push(quote!(#port::SPEC.named(#key)));
        members.push(quote!(#id: #port::Layout));
        bindings.push(quote!(#id: #port::layout(wiring, #key)));
        views.push(quote!(#id: unsafe { #port::view(&layout.#id, frame, &fired[#i]) }));
        wakes.push(quote! {
            if fired[#i].get() && let ::core::option::Option::Some(out) = #port::readers(&layout.#id) {
                local |= match const { ::monte_signals::author::Spec::output_index(#io::PORTS, #i) } {
                    0 => __A::wake(out, frame),
                    1 => __B::wake(out, frame),
                    2 => __C::wake(out, frame),
                    _ => __Rest::wake(out, frame),
                };
            }
        });
    }
    Ok(quote! {
        #[doc(hidden)]
        #vis struct #layout #impl_generics #where_clause { #(#members,)* }
        // SAFETY: one immutable layout field per sealed port, used in the same order and type.
        unsafe impl #impl_generics ::monte_signals::author::Io<#lifetime> for #name #ty_generics #where_clause {
            type Layout = #layout<'static #(, #static_args)*>;
            type Fired = [::core::cell::Cell<bool>; #count];
            const PORTS: &'static [::monte_signals::author::Spec] = &[#(#specs),*];
            fn layout(wiring: &mut ::monte_signals::author::Wiring<'_>) -> #io::Layout {
                #layout { #(#bindings,)* }
            }
            #[inline(always)]
            unsafe fn view(layout: &#lifetime #io::Layout, frame: &#lifetime ::monte_signals::author::Frame<#lifetime>,
                           fired: &#lifetime #io::Fired) -> Self {
                // SAFETY: each output appears once; all fields belong to this frame's graph.
                Self { #(#views,)* }
            }
            #[inline(always)]
            fn wake<__A, __B, __C, __Rest>(layout: &#io::Layout, frame: &::monte_signals::author::Frame<'_>, fired: &#io::Fired) -> u64
            where
                __A: ::monte_signals::author::Waker,
                __B: ::monte_signals::author::Waker,
                __C: ::monte_signals::author::Waker,
                __Rest: ::monte_signals::author::Waker,
            {
                let mut local = 0;
                #(#wakes)*
                local
            }
        }
    })
}

#[derive(Default)]
struct Options {
    name: Option<LitStr>,
    params: Option<Type>,
    pure: bool,
}

impl Options {
    fn parse(args: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        syn::meta::parser(|meta| {
            if meta.path.is_ident("name") && options.name.is_none() {
                options.name = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("params") && options.params.is_none() {
                options.params = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("pure") && !options.pure {
                options.pure = true;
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
    let doc = block
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("doc"))
        .filter_map(|attr| {
            if let syn::Meta::NameValue(pair) = &attr.meta
                && let Expr::Lit(lit) = &pair.value
                && let syn::Lit::Str(text) = &lit.lit
            {
                Some(text.value().trim().to_owned())
            } else {
                None
            }
        })
        .take_while(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let (impl_generics, _, where_clause) = block.generics.split_for_impl();
    let (variant, io_type) = match block.generics.params.len() {
        0 => (quote!(), quote!()),
        1 if let GenericParam::Type(param) = &block.generics.params[0] => {
            let t = &param.ident;
            (
                quote! {
                    const VARIANT: ::core::option::Option<::monte_signals::author::PortType> =
                        ::core::option::Option::Some(<#t as ::monte_signals::author::PortValue>::PORT_TYPE);
                },
                quote!(, #t),
            )
        }
        _ => {
            return Err(Error::new_spanned(
                &block.generics,
                "expected a single value type",
            ));
        }
    };
    let mut io = None;
    let mut params = options.params;
    let name = options
        .name
        .ok_or_else(|| Error::new_spanned(ty, "expected name = \"...\""))?;
    let mut init = None;
    let mut declared = std::collections::BTreeSet::new();
    let mut methods = Vec::new();
    let mut feed_fields = Vec::new();
    let mut book = None;
    let mut reach_declared = false;
    let mut manual = false;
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
                if on {
                    return Err(Error::new_spanned(
                        attr,
                        "put all handlers in one #[on(...)]",
                    ));
                }
                on = true;
                attr.parse_nested_meta(|meta| {
                    let token = meta.path.get_ident().ok_or_else(|| meta.error("expected handler kind"))?;
                    let kind = token.to_string();
                    if !declared.insert(kind.clone()) {
                        return Err(meta.error("duplicate handler kind"));
                    }
                    let event = match kind.as_str() {
                        "startup" | "change" | "cleanup" | "now" | "clock_reset" => None,
                        "after_packet" => {
                            if meta.input.peek(syn::token::Paren) {
                                let arg;
                                parenthesized!(arg in meta.input);
                                let mode: Ident = arg.parse()?;
                                if mode != "manual" || !arg.is_empty() { return Err(arg.error("expected after_packet(manual)")); }
                                manual = true;
                            }
                            None
                        }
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
                        "ignore_cleanup" => return Ok(()),
                        "clock" => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            let key: Ident = arg.parse()?;
                            if !arg.is_empty() { return Err(arg.error("expected one clock interval field")); }
                            feed_fields.push(quote!(clock: ::core::convert::From::from(self.#key),));
                            None
                        }
                        "book" => Some(quote!(Book(event) | Event::Books { last: event, .. })),
                        "multi_book" => Some(quote!(Books { batch: event, .. })),
                        "trade" => Some(quote!(Trade(event))),
                        "scalar" => Some(quote!(Scalar(event))),
                        "own_orders" => Some(quote!(Orders(event))),
                        "candle" => Some(quote!(Candle(event))),
                        "market_data" => Some(quote!(Raw(event))),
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
                            feed_fields.push(quote!(market_data: ::core::option::Option::Some((#ids, #filter)),));
                        } else if kind == "own_orders" {
                            arg.parse::<syn::Token![,]>()?;
                            let depth: Expr = arg.parse()?;
                            feed_fields.push(quote!(own_orders: <::core::option::Option<[usize; 2]> as ::core::convert::From<_>>::from(#depth).map(|depth| (::monte_signals::author::Instruments::instruments(&self.#key).into(), depth)),));
                        } else if matches!(kind.as_str(), "book" | "multi_book") {
                            if !arg.is_empty() {
                                if reach_declared { return Err(arg.error("declare book reach only once")); }
                                reach_declared = true;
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
            let payload = routes.iter().find_map(|(_, event)| event.as_ref());
            if payload.is_some() && routes.len() != 1 {
                return Err(Error::new_spanned(
                    id,
                    "a callback taking an event cannot handle another route",
                ));
            }
            if payload.is_some()
                && !matches!(method.sig.inputs.last(), Some(FnArg::Typed(arg)) if matches!(*arg.ty, Type::Reference(_)))
            {
                return Err(Error::new_spanned(
                    id,
                    "feed callbacks take the event by reference as their last argument",
                ));
            }
            let view = match method.sig.inputs.len() - usize::from(payload.is_some()) {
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
                    Some(quote!(io,))
                }
                _ => {
                    return Err(Error::new_spanned(
                        id,
                        "expected self, optional io, and the event if any",
                    ));
                }
            };
            let event = payload.map(|pattern| {
                quote!({
                    use ::monte_signals::author::Event;
                    match frame.cold.event { Event::#pattern => event, _ => ::core::unreachable!() }
                })
            });
            let routes: Vec<_> = routes
                .into_iter()
                .map(|(route, _)| route.to_string())
                .collect();
            let call = quote!(let () = node.signal.#id(#view #event););
            let call = match &view {
                None => call,
                Some(_) => quote! {
                    let io = unsafe {
                        <<Self as ::monte_signals::Calculation>::Io<'_> as ::monte_signals::author::Io<'_>>::view(&node.ports, frame, &fired)
                    };
                    #call
                },
            };
            methods.push((routes, id.clone(), call));
            if !method.attrs.iter().any(|a| a.path().is_ident("inline")) {
                method.attrs.push(syn::parse_quote!(#[inline(always)]));
            }
        }
        method
            .attrs
            .retain(|a| !a.path().is_ident("on") && !a.path().is_ident("init"));
    }
    if declared.contains("cleanup") && !declared.contains("change") {
        return Err(Error::new_spanned(ty, "cleanup requires change"));
    }
    if declared.contains("ignore_cleanup")
        && (!declared.contains("change") || declared.contains("cleanup"))
    {
        return Err(Error::new_spanned(
            ty,
            "use ignore_cleanup with change instead of cleanup",
        ));
    }
    if declared.contains("change")
        && !declared.contains("cleanup")
        && !declared.contains("ignore_cleanup")
    {
        return Err(Error::new_spanned(
            ty,
            "change requires cleanup or ignore_cleanup",
        ));
    }
    if declared.len() == 1 && declared.contains("after_packet") {
        return Err(Error::new_spanned(
            ty,
            "after_packet needs another handler to schedule it",
        ));
    }
    let io = io.ok_or_else(|| Error::new_spanned(ty, "at least one handler must take io"))?;
    if declared.contains("clock_reset") && !declared.contains("clock") {
        return Err(Error::new_spanned(ty, "clock_reset requires clock"));
    }
    let pure = options.pure;
    if pure
        && let Some(route) = declared
            .iter()
            .find(|r| !matches!(r.as_str(), "startup" | "change" | "cleanup"))
    {
        let message =
            format!("a pure signal depends only on its inputs, so it cannot handle {route}");
        return Err(Error::new_spanned(ty, message));
    }
    if pure && !declared.contains("change") {
        return Err(Error::new_spanned(
            ty,
            "a pure signal needs a change method",
        ));
    }
    let after = declared.contains("after_packet") && !manual;
    let reset = declared.contains("clock_reset");
    let mut callbacks = Vec::new();
    let mut handlers = Vec::new();
    let ports = quote!(
        <<Self as ::monte_signals::Calculation>::Io<'static> as ::monte_signals::author::Io<
            'static,
        >>::PORTS
    );
    let count = quote!(::monte_signals::author::Spec::output_index(#ports, #ports.len()));
    let schedules = |route: &str| {
        (
            after
                && !matches!(
                    route,
                    "startup" | "cleanup" | "after_packet" | "clock_reset"
                ),
            reset && route == "clock",
        )
    };
    for (mut routes, id, call) in methods {
        let mut wrapper = |routes: &[String], (after, reset): (bool, bool)| {
            let routes = routes.iter().map(|route| {
                let name: String = route
                    .split('_')
                    .map(|s| s[..1].to_uppercase() + &s[1..])
                    .collect();
                let name = format_ident!("{}", name);
                quote!(::monte_signals::author::Route::#name)
            });
            let after = after.then(|| quote!(frame.schedule_after(node.after);));
            let reset = reset.then(|| quote!(frame.schedule_reset(node.reset);));
            let handler = format_ident!("__callback_{}", handlers.len());
            handlers.push(quote! {
                unsafe fn #handler<__A, __B, __C, __Rest>(
                    node: *mut u8,
                    frame: &::monte_signals::author::Frame<'_>,
                ) -> u64
                where
                    __A: ::monte_signals::author::Waker,
                    __B: ::monte_signals::author::Waker,
                    __C: ::monte_signals::author::Waker,
                    __Rest: ::monte_signals::author::Waker,
                {
                    // SAFETY: the graph passes this signal's own Node<Self>.
                    let node = unsafe { &mut *node.cast::<::monte_signals::author::Node<Self>>() };
                    let fired = ::core::default::Default::default();
                    { #call }
                    #after
                    #reset
                    <<Self as ::monte_signals::Calculation>::Io<'_> as ::monte_signals::author::Io<'_>>::wake::<__A, __B, __C, __Rest>(&node.ports, frame, &fired)
                }
            });
            // One version for each way the first three outputs can wake their readers.
            let versions = (0..8u64).map(|far| {
                let [a, b, c] = [0, 1, 2].map(|output| {
                    if far >> output & 1 == 0 { quote!(Near) } else { quote!(Far) }
                });
                quote!(::core::option::Option::Some(#far) if const { #far < 1 << #count } => Self::#handler::<#a, #b, #c, Far>,)
            });
            quote! {
                ::monte_signals::author::Callback(&[#(#routes),*], |far| {
                    use ::monte_signals::author::{Early, Far, Near};
                    match far.map(|far| far & 7) {
                        #(#versions)*
                        _ => Self::#handler::<Early, Early, Early, Early>,
                    }
                })
            }
        };
        let schedule = routes
            .iter()
            .find(|r| *r != "cleanup")
            .map_or((false, false), |r| schedules(r));
        if schedule != (false, false) && routes.iter().any(|r| r == "cleanup") {
            callbacks.push(wrapper(&["cleanup".into()], (false, false)));
            routes.retain(|r| r != "cleanup");
        }
        if routes.iter().any(|r| schedules(r) != schedule) {
            return Err(Error::new_spanned(
                id,
                "routes that schedule different packet callbacks need separate methods",
            ));
        }
        callbacks.push(wrapper(&routes, schedule));
    }
    let make = match init {
        Some((id, 0)) => quote!(Self::#id()),
        Some((id, 1)) => quote!(Self::#id(params)),
        Some((id, 2)) => quote!(Self::#id(params, __config)),
        Some((id, _)) => {
            return Err(Error::new_spanned(
                id,
                "init takes params and optionally &SignalConfig",
            ));
        }
        None if params.is_some() => quote!(::core::result::Result::Ok(params)),
        None => quote!(::core::result::Result::Ok(
            <Self as ::core::default::Default>::default()
        )),
    };
    let read = params
        .as_ref()
        .map(|ty| quote!(let params = <#ty as ::monte_signals::params::Params>::parse(__config)?;));
    let params = params.unwrap_or_else(|| syn::parse_quote!(()));
    let check = block.generics.params.is_empty().then(|| {
        quote! {
            const _: () = { let _ = <#ty as ::monte_signals::Calculation>::CALLBACKS; };
        }
    });
    let [after_ty, reset_ty] = [after, reset].map(|on| if on { quote!(u32) } else { quote!(()) });
    Ok(quote! {
        #block
        #[doc(hidden)]
        impl #impl_generics #ty #where_clause { #(#handlers)* }
        #check
        // SAFETY: every wrapper opens exactly Node<Self> with the Io type below.
        unsafe impl #impl_generics ::monte_signals::Calculation for #ty #where_clause {
            type Layout = <#io<'static #io_type> as ::monte_signals::author::Io<'static>>::Layout;
            const CALLBACKS: &'static [::monte_signals::author::Callback] = {
                ::monte_signals::author::Spec::check(
                    <<Self as ::monte_signals::Calculation>::Io<'static> as ::monte_signals::author::Io<'static>>::PORTS,
                    #manual,
                );
                &[#(#callbacks),*]
            };
            type Io<'a> = #io<'a #io_type>;
            #variant
            const NAME: &'static str = #name;
            const PURE: bool = #pure;
            type After = #after_ty;
            type Reset = #reset_ty;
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
                    ..::core::default::Default::default()
                }
            }
        }
    })
}
