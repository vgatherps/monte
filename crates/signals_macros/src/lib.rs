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

#[proc_macro_derive(Io, attributes(output))]
pub fn io(item: TokenStream) -> TokenStream {
    ports(parse_macro_input!(item as ItemStruct)).unwrap_or_else(Error::into_compile_error).into()
}

fn ports(item: ItemStruct) -> Result<Tokens> {
    let name = item.ident;
    let mut params = item.generics.params.iter();
    let (Some(GenericParam::Lifetime(lifetime)), None) = (params.next(), params.next()) else {
        return Err(Error::new_spanned(name, "Io needs one lifetime and no other generics"));
    };
    let lifetime = &lifetime.lifetime;
    let syn::Fields::Named(fields) = item.fields else {
        return Err(Error::new_spanned(name, "expected named ports"));
    };
    let mut specs = Vec::new();
    let mut views = Vec::new();
    let mut visits = Vec::new();
    let mut has_default = false;
    for field in fields.named {
        let id = field.ident.unwrap();
        let ty = field.ty;
        let key = id.unraw().to_string();
        let mut default = false;
        let mut attrs = field.attrs.iter().filter(|a| a.path().is_ident("output"));
        if let Some(attr) = attrs.next() {
            if let Some(duplicate) = attrs.next() {
                return Err(Error::new_spanned(duplicate, "duplicate #[output]"));
            }
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("default") {
                    if has_default { return Err(meta.error("only one output can be the default")); }
                    has_default = true;
                    default = true;
                } else {
                    return Err(meta.error("expected default"));
                }
                Ok(())
            })?;
        }
        let port = quote!(<#ty as ::monte_signals::author::Port<#lifetime>>::SPEC);
        specs.push(quote!(#port.named(#key, #default)));
        views.push(quote!(#id: call.port::<#ty>(&mut next)));
        visits.push(quote!(if #port.is_output() { visit(ordinal.next().unwrap()); }));
    }
    let ports = quote!(<#name<'static> as ::monte_signals::author::Io<'static>>::PORTS);
    Ok(quote! {
        impl<#lifetime> ::monte_signals::author::Io<#lifetime> for #name<#lifetime> {
            const PORTS: &'static [::monte_signals::author::Spec] = &[#(#specs),*];
            const OUTPUTS: &'static [::monte_signals::author::Spec] =
                &::monte_signals::author::Spec::outputs::<{::monte_signals::author::Spec::counts(#ports).0}>(#ports);
            type Slots = [u32; ::monte_signals::author::Spec::counts(#ports).1];
            #[inline(always)]
            fn view(call: &#lifetime ::monte_signals::author::Call<#lifetime>) -> Self {
                let mut next = [Self::OUTPUTS.len(), 0];
                Self { #(#views,)* }
            }
            #[inline(always)]
            fn for_each_output(mut visit: impl FnMut(usize)) {
                let mut ordinal = 0usize..;
                #(#visits)*
            }
        }
    })
}

#[derive(Default)]
struct Options {
    name: Option<LitStr>,
    output: Option<LitStr>,
    params: Option<Type>,
}

impl Options {
    fn parse(args: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        syn::meta::parser(|meta| {
            if meta.path.is_ident("name") && options.name.is_none() {
                options.name = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("output") && options.output.is_none() {
                options.output = Some(meta.value()?.parse()?);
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
    if !block.generics.params.is_empty() {
        return Err(Error::new_spanned(&block.generics, "signals cannot be generic"));
    }
    let mut io = None;
    let mut params = options.params;
    let name = options.name.ok_or_else(|| Error::new_spanned(ty, "expected name = \"...\""))?;
    let mut init = None;
    let mut declared = std::collections::BTreeSet::new();
    let mut handlers = Vec::new();
    let mut feed_fields = Vec::new();
    let mut book = None;
    let selector = options.output.unwrap_or_else(|| syn::parse_quote!("output"));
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
                    if declared.contains("change") && declared.contains("before_end_of_packet") {
                        return Err(meta.error("implement Signal to combine change and before_end_of_packet"));
                    }
                    match kind.as_str() {
                        "startup" | "change" | "cleanup" | "before_end_of_packet" | "now" | "after_packet" => {}
                        "ignore_cleanup" => return Ok(()),
                        "book" | "multi_book" | "trade" | "market_data" => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            let key: Ident = arg.parse()?;
                            let filter = if kind == "market_data" {
                                arg.parse::<syn::Token![,]>()?;
                                let filter: Ident = arg.parse()?;
                                quote!(.map(|id| (::core::slice::from_ref(id), ::monte_signals::MarketDataUpdateFilter::#filter)))
                            } else {
                                quote!(.map_or(&[][..], ::core::slice::from_ref))
                            };
                            if !arg.is_empty() {
                                return Err(arg.error("unexpected subscription argument"));
                            }
                            let value = quote!(::core::option::Option::<&::monte_signals::prelude::InstrumentId>::from(&self.#key) #filter);
                            if matches!(kind.as_str(), "book" | "multi_book") {
                                match &book {
                                    Some(previous) if previous != &key => return Err(arg.error("book and multi_book must use the same instrument field")),
                                    Some(_) => {}
                                    None => {
                                        feed_fields.push(quote!(book: #value,));
                                        book = Some(key);
                                    }
                                }
                            } else {
                                feed_fields.push(quote!(#token: #value,));
                            }
                        }
                        _ => return Err(meta.error("expected change, cleanup, ignore_cleanup, now, before_end_of_packet, after_packet, book, multi_book, trade or market_data")),
                    }
                    routes.push(token.clone());
                    Ok(())
                })?;
            }
        }
        if !routes.is_empty() {
            if method.attrs.iter().any(|a| a.path().is_ident("init")) {
                return Err(Error::new_spanned(id, "an initializer cannot be a handler"));
            }
            for route in routes {
                let key = route.to_string();
                let entry = format_ident!("on_{}", route);
                let event = match key.as_str() {
                    "book" => Some(quote!(::monte_signals::prelude::FeedBookUpdate<'_>)),
                    "multi_book" => Some(quote!(::monte_signals::prelude::FeedMultiLevelBookUpdate<'_>)),
                    "trade" => Some(quote!(::monte_signals::prelude::FeedTradeUpdate<'_>)),
                    "market_data" => Some(quote!(::monte_signals::prelude::MarketDataUpdate)),
                    _ => None,
                };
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
                        Some(quote!(<Self::Io<'_> as ::monte_signals::author::Io<'_>>::view(call),))
                    }
                    _ => return Err(Error::new_spanned(id, "expected self, optional io, and the event if any")),
                };
                let arg = event.as_ref().map(|_| quote!(__event));
                let event = event.map(|ty| quote!(, __event: &#ty));
                handlers.push(quote! {
                    #[inline(always)]
                    fn #entry(&mut self, call: &::monte_signals::author::Call<'_> #event) -> bool {
                        let () = self.#id(#view #arg);
                        true
                    }
                });
            }
            if !method.attrs.iter().any(|a| a.path().is_ident("inline")) {
                method.attrs.push(syn::parse_quote!(#[inline(always)]));
            }
        }
        method.attrs.retain(|a| !a.path().is_ident("on") && !a.path().is_ident("init"));
    }
    if declared.contains("cleanup") && !declared.contains("change") {
        return Err(Error::new_spanned(ty, "cleanup requires change"));
    }
    if declared.contains("ignore_cleanup") && (!declared.contains("change") || declared.contains("cleanup")) {
        return Err(Error::new_spanned(ty, "use ignore_cleanup with change instead of cleanup"));
    }
    if declared.contains("change") && !declared.contains("cleanup") && !declared.contains("ignore_cleanup") {
        return Err(Error::new_spanned(ty, "change requires cleanup or ignore_cleanup"));
    }
    if declared.len() == 1 && declared.contains("after_packet") {
        return Err(Error::new_spanned(ty, "after_packet needs another handler to schedule it"));
    }
    let io = io.ok_or_else(|| Error::new_spanned(ty, "at least one handler must take io"))?;
    let change = declared.contains("change");
    let before = declared.contains("before_end_of_packet");
    let now = declared.contains("now");
    let after = declared.contains("after_packet");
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
        impl ::monte_signals::Calculation for #ty {
            type Io<'a> = #io<'a>;
            const NAME: &'static str = #name;
            const SELECTOR: &'static str = #selector;
            fn build(__config: &::monte_signals::author::SignalConfig) -> ::core::result::Result<Self, ::monte_signals::BuildError> {
                #read
                #make
            }
            fn schema() -> ::monte_signals::author::SignalSchema {
                ::monte_signals::author::schema::<Self, #params>(#doc)
            }
            const AFTER: bool = #after;
            fn subscriptions(&self) -> ::monte_signals::author::Subscriptions<'_> {
                ::monte_signals::author::Subscriptions {
                    #(#feed_fields)*
                    change: #change,
                    before: #before,
                    now: #now,
                    ..::core::default::Default::default()
                }
            }
            #(#handlers)*
        }
    })
}
