use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{
    DeriveInput, Error, Expr, Ident, ImplItem, ItemImpl, LitStr, Result, Type,
    parenthesized, parse::Parser, parse_macro_input,
};

#[proc_macro_derive(Signal, attributes(input, output))]
pub fn derive_signal(item: TokenStream) -> TokenStream {
    ports(parse_macro_input!(item as DeriveInput))
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn ports(item: DeriveInput) -> Result<Tokens> {
    let name = item.ident;
    let vis = item.vis;
    let syn::Data::Struct(data) = item.data else {
        return Err(Error::new_spanned(name, "expected a struct with named fields"));
    };
    let syn::Fields::Named(fields) = data.fields else {
        return Err(Error::new_spanned(name, "expected named fields"));
    };
    let mut inputs = Vec::new();
    let mut input_types = Vec::new();
    let mut output = None;
    let mut initial = quote!(::core::option::Option::None);
    let mut state = Vec::new();
    let mut state_types = Vec::new();
    for field in fields.named {
        let id = field.ident.unwrap();
        let input = field.attrs.iter().any(|a| a.path().is_ident("input"));
        if let Some(attr) = field.attrs.iter().find(|a| a.path().is_ident("output")) {
            if input || output.is_some() {
                return Err(Error::new_spanned(attr, "expected one output field"));
            }
            if !matches!(attr.meta, syn::Meta::Path(_)) {
                attr.parse_nested_meta(|meta| {
                    if !meta.path.is_ident("initial") {
                        return Err(meta.error("expected initial"));
                    }
                    let value: Expr = meta.value()?.parse()?;
                    initial = quote!(::core::option::Option::Some(#value));
                    Ok(())
                })?;
            }
            output = Some((id, field.ty));
        } else if input {
            inputs.push(id);
            input_types.push(field.ty);
        } else {
            state.push(id);
            state_types.push(field.ty);
        }
    }
    let (out, out_type) = output.ok_or_else(|| Error::new_spanned(&name, "expected #[output]"))?;
    let keys = inputs.iter().map(|id| id.unraw().to_string()).collect::<Vec<_>>();
    let fields = format_ident!("{name}Fields");
    let init = format_ident!("__init_{name}");
    Ok(quote! {
        #vis struct #fields { #(#state: #state_types,)* }

        // The derive knows the fields; the impl decides whether to call an initializer.
        macro_rules! #init {
            () => { #fields { #(#state: ::core::default::Default::default(),)* } };
            ($init:path, $config:expr) => { $init($config)? };
        }

        impl ::monte_signals::author::Ports for #name {
            type Fields = #fields;
            const INPUTS: &'static [&'static str] = &[#(#keys),*];
            const INITIAL: ::core::option::Option<f64> = #initial;

            fn assemble(
                config: &::monte_signals::author::SignalConfig,
                ids: &mut ::std::vec::Vec<::monte_signals::author::SignalId>,
                fields: Self::Fields,
            ) -> ::core::result::Result<Self, ::monte_signals::BuildError> {
                ::core::result::Result::Ok(Self {
                    #(#inputs: <#input_types as ::monte_signals::author::InputPort>::read(config, #keys, ids)?,)*
                    #out: <#out_type>::new(Self::INITIAL),
                    #(#state: fields.#state,)*
                })
            }

            fn bind_outputs(&mut self, slots: &[usize]) {
                self.#out.bind(slots[0]);
            }

            #[inline(always)]
            fn publish(&mut self, p: &mut ::monte_signals::author::Publish<'_>) -> ::monte_signals::SignalUpdate {
                p.lead(&mut self.#out)
            }

            fn resolve(&mut self, ctx: &::monte_signals::SignalContext) {
                #(::monte_signals::author::InputPort::resolve(&mut self.#inputs, ctx);)*
            }

            fn visit_inputs(&self, visit: &mut dyn FnMut(&::monte_signals::author::SignalId)) {
                #(::monte_signals::author::InputPort::visit(&self.#inputs, visit);)*
            }
        }
    })
}

#[proc_macro_attribute]
pub fn signal(args: TokenStream, item: TokenStream) -> TokenStream {
    let block = parse_macro_input!(item as ItemImpl);
    expand(args, block)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

#[derive(Default)]
struct Options {
    name: Option<LitStr>,
}

impl Options {
    fn parse(args: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                options.name = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error("expected name"));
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
    let Type::Path(path) = &**ty else {
        return Err(Error::new_spanned(ty, "expected a signal type"));
    };
    let init_macro = format_ident!("__init_{}", path.path.segments.last().unwrap().ident);
    let name = options.name.ok_or_else(|| Error::new_spanned(ty, "expected name = \"...\""))?;
    let mut init = None;
    let mut declared = std::collections::BTreeSet::new();
    let mut handlers = Vec::new();
    let mut feed_fields = Vec::new();
    let mut after = quote!(Never);
    for item in &mut block.items {
        let ImplItem::Fn(method) = item else {
            return Err(Error::new_spanned(item, "expected a signal method"));
        };
        let id = &method.sig.ident;
        let mut routes = Vec::new();
        let mut cleanup = None;
        for attr in &method.attrs {
            if attr.path().is_ident("init") {
                if init.replace(id.clone()).is_some() {
                    return Err(Error::new_spanned(attr, "duplicate initializer"));
                }
            } else if attr.path().is_ident("on") {
                attr.parse_nested_meta(|meta| {
                    let token = meta.path.get_ident().ok_or_else(|| meta.error("expected handler kind"))?;
                    let kind = token.to_string();
                    if matches!(kind.as_str(), "cleanup" | "ignore_cleanup") {
                        if cleanup.replace(kind == "cleanup").is_some() {
                            return Err(meta.error("choose cleanup or ignore_cleanup, not both"));
                        }
                        return Ok(());
                    }
                    if !declared.insert(kind.clone()) {
                        return Err(meta.error("duplicate handler kind"));
                    }
                    if declared.contains("change") && declared.contains("before_end_of_packet") {
                        return Err(meta.error("implement Signal to combine change and before_end_of_packet"));
                    }
                    match kind.as_str() {
                        "change" | "before_end_of_packet" => {}
                        "after_packet" if meta.input.peek(syn::token::Paren) => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            if arg.parse::<Ident>()? != "updated" || !arg.is_empty() {
                                return Err(meta.error("expected after_packet(updated)"));
                            }
                            after = quote!(Updated);
                        }
                        "after_packet" => after = quote!(Always),
                        "book" | "trade" => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            let key: Ident = arg.parse()?;
                            if !arg.is_empty() {
                                return Err(Error::new_spanned(key, "expected one InstrumentId field"));
                            }
                            feed_fields.push(quote!(#token: ::core::option::Option::Some(&self.#key),));
                        }
                        _ => return Err(meta.error("supported handlers: change, before_end_of_packet, after_packet, after_packet(updated), book(instrument), trade(instrument); implement Signal for other events")),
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
            let change = routes.iter().find(|k| *k == "change");
            if change.is_some() != cleanup.is_some() {
                return Err(Error::new_spanned(change.unwrap_or(id), "change requires cleanup or ignore_cleanup"));
            }
            if cleanup == Some(true) {
                routes.push(format_ident!("cleanup"));
            }
            for route in routes {
                let key = route.to_string();
                let entry = if key == "change" { format_ident!("on_inputs") } else { format_ident!("on_{}", route) };
                let event = match key.as_str() {
                    "book" => Some(quote!(::monte_signals::prelude::FeedBookUpdate<'_>)),
                    "trade" => Some(quote!(::monte_signals::prelude::FeedTradeUpdate<'_>)),
                    _ => None,
                };
                let arg = event.as_ref().map(|_| quote!(, __event));
                let event = event.map(|ty| quote!(, __event: &#ty));
                handlers.push(quote! {
                    #[inline(always)]
                    fn #entry(&mut self, io: ::monte_signals::author::Io<'_> #event) {
                        Self::#id(self, io #arg)
                    }
                });
            }
            method.attrs.push(syn::parse_quote!(#[inline(always)]));
        }
        method.attrs.retain(|a| !a.path().is_ident("on") && !a.path().is_ident("init"));
    }
    if handlers.is_empty() {
        return Err(Error::new_spanned(ty, "expected at least one handler"));
    }
    let before = declared.contains("before_end_of_packet");
    let make = match init {
        Some(id) => quote!(#init_macro!(Self::#id, __config)),
        None => quote!(#init_macro!()),
    };
    Ok(quote! {
        #block
        impl ::monte_signals::Calculation for #ty {
            const NAME: &'static str = #name;
            fn build(__config: &::monte_signals::author::SignalConfig) -> ::core::result::Result<::monte_signals::author::Built<Self>, ::monte_signals::BuildError> {
                let fields = #make;
                let mut ids = ::std::vec::Vec::new();
                let signal = <Self as ::monte_signals::author::Ports>::assemble(__config, &mut ids, fields)?;
                ::core::result::Result::Ok((signal, ids))
            }
            const AFTER: ::monte_signals::author::After = ::monte_signals::author::After::#after;
            fn subscriptions(&self) -> ::monte_signals::author::Subscriptions<'_> {
                ::monte_signals::author::Subscriptions {
                    #(#feed_fields)*
                    before: #before,
                    ..::core::default::Default::default()
                }
            }
            #(#handlers)*
        }
    })
}
