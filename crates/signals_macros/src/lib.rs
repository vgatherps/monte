use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{
    Error, Expr, Ident, ImplItem, Item, ItemImpl, ItemStruct, LitStr, Result, Type,
    parenthesized, parse::Parser, parse_macro_input,
};

#[proc_macro_attribute]
pub fn signal(args: TokenStream, item: TokenStream) -> TokenStream {
    let result = match parse_macro_input!(item as Item) {
        Item::Struct(item) if args.is_empty() => ports(item),
        Item::Impl(block) => expand(args, block),
        item => Err(Error::new_spanned(item, "expected a signal struct or impl")),
    };
    result.unwrap_or_else(Error::into_compile_error).into()
}

fn port(mut ty: Type) -> Result<Type> {
    let Type::Path(path) = &mut ty else { return Err(Error::new_spanned(ty, "expected a port")) };
    let last = path.path.segments.last_mut().unwrap();
    match &mut last.arguments {
        syn::PathArguments::AngleBracketed(args) => args.args.insert(0, syn::parse_quote!('a)),
        args => *args = syn::PathArguments::AngleBracketed(syn::parse_quote!(<'a>)),
    }
    Ok(ty)
}

fn cfg(attrs: &[syn::Attribute]) -> Tokens {
    let gates = attrs.iter().filter(|a| a.path().is_ident("cfg"));
    quote!(#(#gates)*)
}

fn ports(item: ItemStruct) -> Result<Tokens> {
    let name = item.ident;
    let vis = item.vis;
    let attrs = item.attrs;
    let syn::Fields::Named(fields) = item.fields else {
        return Err(Error::new_spanned(name, "expected named fields"));
    };
    let mut inputs = Vec::new();
    let mut readers = Vec::new();
    let mut outputs = Vec::new();
    let mut output_cfg = Vec::new();
    let mut default_output = None;
    let mut specs = Vec::new();
    let mut state = Vec::new();
    let mut defaults = Vec::new();
    let mut ports = Vec::new();
    for mut field in fields.named {
        let id = field.ident.as_ref().unwrap();
        let gate = cfg(&field.attrs);
        let ty = &field.ty;
        let key = id.unraw().to_string();
        let input = field.attrs.iter().find(|a| a.path().is_ident("input"));
        let mut attrs = field.attrs.iter().filter(|a| a.path().is_ident("output"));
        if let Some(attr) = attrs.next() {
            if let Some(duplicate) = attrs.next() {
                return Err(Error::new_spanned(duplicate, "duplicate #[output]"));
            }
            if input.is_some() {
                return Err(Error::new_spanned(attr, "an input cannot be an output"));
            }
            let mut initial = None;
            if !matches!(attr.meta, syn::Meta::Path(_)) {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("default") {
                        let default = quote! {
                            #gate const DEFAULT_OUTPUT: ::core::option::Option<usize> =
                                ::core::option::Option::Some(<[()]>::len(&[#(#output_cfg (),)*]));
                        };
                        if default_output.replace(default).is_some() {
                            return Err(meta.error("only one output can be the default"));
                        }
                        return Ok(());
                    }
                    if !meta.path.is_ident("initial") {
                        return Err(meta.error("expected initial or default"));
                    }
                    if initial.is_some() {
                        return Err(meta.error("duplicate initial"));
                    }
                    initial = Some(meta.value()?.parse::<Expr>()?);
                    Ok(())
                })?;
            }
            let initial = match initial {
                Some(value) => quote!(::core::option::Option::Some(#value)),
                None => quote!(::core::option::Option::None),
            };
            specs.push(quote!(#gate <#ty>::spec(#key, #initial)));
            outputs.push(quote!(#gate #id: <#ty>::view(call, next(1))));
            output_cfg.push(gate);
        } else if let Some(attr) = input {
            let spec = if matches!(attr.meta, syn::Meta::Path(_)) {
                quote!(<#ty>::spec(#key))
            } else if attr.parse_args::<Ident>()? == "optional" {
                quote!(<#ty>::optional(#key))
            } else {
                return Err(Error::new_spanned(attr, "expected #[input] or #[input(optional)]"));
            };
            readers.push(quote!(#gate #spec));
            inputs.push(quote!(#gate #id: <#ty>::view(call, next(#spec.width()))));
        } else {
            defaults.push(quote!(#gate #id: ::core::default::Default::default()));
            state.push(field);
            continue;
        }
        field.attrs.retain(|a| !a.path().is_ident("input") && !a.path().is_ident("output"));
        field.ty = port(field.ty)?;
        ports.push(field);
    }
    if outputs.is_empty() {
        return Err(Error::new_spanned(&name, "expected #[output]"));
    }
    let fields = format_ident!("{name}Fields");
    let init = format_ident!("__init_{name}");
    Ok(quote! {
        #[doc(hidden)]
        #vis struct #fields { #(#state,)* }

        #(#attrs)*
        #vis struct #name<'a> {
            #(#ports,)*
            __fields: &'a mut #fields,
        }

        impl ::core::ops::Deref for #name<'_> {
            type Target = #fields;
            fn deref(&self) -> &#fields { self.__fields }
        }
        impl ::core::ops::DerefMut for #name<'_> {
            fn deref_mut(&mut self) -> &mut #fields { self.__fields }
        }

        impl<'a> #name<'a> {
            #[inline(always)]
            fn __view(fields: &'a mut #fields, call: &'a ::monte_signals::author::Call<'a>) -> Self {
                let mut offset = 0;
                let mut next = |width| { let start = offset; offset += width; start };
                Self { #(#outputs,)* #(#inputs,)* __fields: fields }
            }
        }
        macro_rules! #init {
            () => { #fields { #(#defaults,)* } };
            ($init:path, $config:expr) => { $init($config)? };
        }

        impl ::monte_signals::author::Ports for #name<'static> {
            type Fields = #fields;
            type Slots = [u32; {
                let mut n = Self::OUTPUTS.len();
                let mut inputs = Self::INPUTS;
                while let [first, rest @ ..] = inputs { n += first.width(); inputs = rest; }
                n
            }];
            const INPUTS: &'static [::monte_signals::author::InputSpec] = &[#(#readers),*];
            const OUTPUTS: &'static [::monte_signals::author::OutputSpec] = &[#(#specs),*];
            #[inline(always)]
            fn for_each_output(mut visit: impl FnMut(usize)) {
                let mut ordinal = 0usize..;
                #(#output_cfg visit(ordinal.next().unwrap());)*
            }
            #default_output
        }
    })
}

#[derive(Default)]
struct Options {
    name: Option<LitStr>,
    output: Option<LitStr>,
}

impl Options {
    fn parse(args: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                options.name = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("output") {
                options.output = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error("expected name or output"));
            }
            Ok(())
        })
        .parse(args)?;
        Ok(options)
    }
}

fn expand(args: TokenStream, mut block: ItemImpl) -> Result<Tokens> {
    let options = Options::parse(args)?;
    let Type::Path(path) = &*block.self_ty else {
        return Err(Error::new_spanned(&block.self_ty, "expected a signal type"));
    };
    let ty = &path.path.segments.last().unwrap().ident.clone();
    block.self_ty = Box::new(syn::parse_quote!(#ty<'_>));
    let init_macro = format_ident!("__init_{ty}");
    let name = options.name.ok_or_else(|| Error::new_spanned(ty, "expected name = \"...\""))?;
    let mut init = None;
    let mut declared = std::collections::BTreeSet::new();
    let mut handlers = Vec::new();
    let mut feed_fields = Vec::new();
    let mut after = quote!(Never);
    let selector = options.output.unwrap_or_else(|| syn::parse_quote!("output"));
    for item in &mut block.items {
        let ImplItem::Fn(method) = item else {
            return Err(Error::new_spanned(item, "expected a signal method"));
        };
        let id = &method.sig.ident;
        let mut routes = Vec::new();
        for attr in &method.attrs {
            if attr.path().is_ident("init") {
                if init.replace(id.clone()).is_some() {
                    return Err(Error::new_spanned(attr, "duplicate initializer"));
                }
            } else if attr.path().is_ident("on") {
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
                        "change" | "cleanup" | "before_end_of_packet" | "now" => {}
                        "ignore_cleanup" => return Ok(()),
                        "after_packet" if meta.input.peek(syn::token::Paren) => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            if arg.parse::<Ident>()? != "updated" || !arg.is_empty() {
                                return Err(meta.error("expected after_packet(updated)"));
                            }
                            after = quote!(Updated);
                        }
                        "after_packet" => after = quote!(Always),
                        "book" | "trade" | "market_data" => {
                            let arg;
                            parenthesized!(arg in meta.input);
                            let key: Ident = arg.parse()?;
                            let filter = if kind == "market_data" {
                                arg.parse::<syn::Token![,]>()?;
                                let filter: Ident = arg.parse()?;
                                Some(quote!(.map(|id| (id, ::monte_signals::MarketDataUpdateFilter::#filter))))
                            } else {
                                None
                            };
                            if !arg.is_empty() {
                                return Err(arg.error("unexpected subscription argument"));
                            }
                            feed_fields.push(quote! {
                                #token: ::core::option::Option::<&::monte_signals::prelude::InstrumentId>::from(&__fields.#key) #filter,
                            });
                        }
                        _ => return Err(meta.error("supported handlers: change, now, before_end_of_packet, after_packet, after_packet(updated), book(instrument), trade(instrument), market_data(instrument, FILTER); implement Signal for other events")),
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
                    "trade" => Some(quote!(::monte_signals::prelude::FeedTradeUpdate<'_>)),
                    "market_data" => Some(quote!(::monte_signals::prelude::MarketDataUpdate)),
                    _ => None,
                };
                let arg = event.as_ref().map(|_| quote!(__event));
                let event = event.map(|ty| quote!(, __event: &#ty));
                handlers.push(quote! {
                    #[inline(always)]
                    fn #entry(fields: &mut Self::Fields, call: &::monte_signals::author::Call<'_> #event) {
                        #ty::__view(fields, call).#id(#arg)
                    }
                });
            }
            method.attrs.push(syn::parse_quote!(#[inline(always)]));
        }
        method.attrs.retain(|a| !a.path().is_ident("on") && !a.path().is_ident("init"));
    }
    if declared.contains("ignore_cleanup") && (!declared.contains("change") || declared.contains("cleanup")) {
        return Err(Error::new_spanned(ty, "use ignore_cleanup with change instead of cleanup"));
    }
    if declared.contains("change") && !declared.contains("cleanup") && !declared.contains("ignore_cleanup") {
        return Err(Error::new_spanned(ty, "change requires cleanup or ignore_cleanup"));
    }
    if handlers.is_empty() {
        return Err(Error::new_spanned(ty, "expected at least one handler"));
    }
    let before = declared.contains("before_end_of_packet");
    let now = declared.contains("now");
    let make = match init {
        Some(id) => quote!(#init_macro!(Self::#id, __config)),
        None => quote!(#init_macro!()),
    };
    Ok(quote! {
        #block
        impl ::monte_signals::Calculation for #ty<'static> {
            const NAME: &'static str = #name;
            const SELECTOR: &'static str = #selector;
            fn fields(__config: &::monte_signals::author::SignalConfig) -> ::core::result::Result<Self::Fields, ::monte_signals::BuildError> {
                ::core::result::Result::Ok(#make)
            }
            const AFTER: ::monte_signals::author::AfterPacket = ::monte_signals::author::AfterPacket::#after;
            fn subscriptions(__fields: &Self::Fields) -> ::monte_signals::author::Subscriptions<'_> {
                ::monte_signals::author::Subscriptions {
                    #(#feed_fields)*
                    before: #before,
                    now: #now,
                    ..::core::default::Default::default()
                }
            }
            #(#handlers)*
        }
    })
}
