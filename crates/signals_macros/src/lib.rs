use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{
    Error, Expr, FnArg, Ident, ImplItem, ImplItemFn, Index, ItemImpl, LitStr, Pat, Result, Token,
    Type, parenthesized, parse::Parser, parse_macro_input,
};

#[proc_macro_attribute]
pub fn signal(args: TokenStream, item: TokenStream) -> TokenStream {
    let block = parse_macro_input!(item as ItemImpl);
    expand(args, block)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

struct Param {
    name: Ident,
    ty: Type,
    default: Option<Expr>,
}

#[derive(Default)]
struct Options {
    name: Option<LitStr>,
    initial: Option<Expr>,
    params: Vec<Param>,
}

impl Options {
    fn parse(args: TokenStream) -> Result<Self> {
        let mut options = Self::default();
        syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                options.name = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("initial") {
                options.initial = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("params") {
                let args;
                parenthesized!(args in meta.input);
                while !args.is_empty() {
                    let name = args.parse()?;
                    args.parse::<Token![:]>()?;
                    let ty = args.parse()?;
                    let default = if args.peek(Token![=]) {
                        args.parse::<Token![=]>()?;
                        Some(args.parse()?)
                    } else {
                        None
                    };
                    options.params.push(Param { name, ty, default });
                    if !args.is_empty() {
                        args.parse::<Token![,]>()?;
                    }
                }
            } else {
                return Err(meta.error("expected name, params or initial"));
            }
            Ok(())
        })
        .parse(args)?;
        Ok(options)
    }
}

#[derive(Default)]
struct Bindings {
    types: Vec<Tokens>,
    values: Vec<Tokens>,
    setup: Vec<Tokens>,
    inputs: Vec<(Ident, String, Tokens)>,
    fixed: usize,
    variable: bool,
}

impl Bindings {
    fn store(&mut self, ty: Tokens, value: Tokens) -> Tokens {
        let index = Index::from(self.types.len());
        self.types.push(ty);
        self.values.push(value);
        quote!(__params.#index)
    }

    fn dependency(&mut self, name: &Ident, ty: &Type) -> Result<Tokens> {
        let kind = type_name(ty)?;
        if let Some((_, previous, read)) = self.inputs.iter().find(|(id, ..)| id == name) {
            if *previous != kind {
                return Err(Error::new_spanned(ty, "conflicting argument types"));
            }
            return Ok(read.clone());
        }
        let key = name.unraw().to_string();
        let var = format_ident!("__input_{}", name);
        let read = match kind.as_str() {
            "Number" | "Value" => {
                let idx = if self.variable {
                    self.setup.push(quote!(let #var = __ids.len();));
                    self.store(quote!(usize), quote!(#var))
                } else {
                    let index = self.fixed;
                    self.fixed += 1;
                    quote!(#index)
                };
                self.setup.push(quote! {
                    __ids.push(::monte_signals::required_signal_id_param(__config, #key)?);
                });
                if kind == "Number" {
                    quote!(__cx.number(#idx))
                } else {
                    quote!(__cx.value(#idx))
                }
            }
            "Option<Number>" => {
                self.variable = true;
                self.setup.push(quote! {
                    let #var = ::monte_signals::author::optional_input(__config, #key, &mut __ids)?;
                });
                let idx = self.store(quote!(::core::option::Option<usize>), quote!(#var));
                quote!(#idx.map(|i| __cx.number(i)))
            }
            "Numbers" => {
                self.variable = true;
                self.setup.push(quote! {
                    let __start = __ids.len();
                    __ids.extend(::monte_signals::required_signal_id_array_param(__config, #key)?);
                    let #var = __start..__ids.len();
                });
                let range = self.store(quote!(::core::ops::Range<usize>), quote!(#var));
                quote!(__cx.numbers(#range.clone()))
            }
            "Last<f64>" => quote!(__cx.last()),
            _ => return Err(Error::new_spanned(ty, "unknown signal argument type")),
        };
        self.inputs.push((name.clone(), kind, read.clone()));
        Ok(read)
    }
}

fn type_name(ty: &Type) -> Result<String> {
    let Type::Path(path) = ty else {
        return Err(Error::new_spanned(ty, "unknown signal argument type"));
    };
    let segment = path.path.segments.last().unwrap();
    let name = segment.ident.to_string();
    if matches!(name.as_str(), "Last" | "Option") {
        let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
            return Err(Error::new_spanned(
                ty,
                "expected Last<f64> or Option<Number>",
            ));
        };
        if let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
            return Ok(format!("{name}<{}>", type_name(inner)?));
        }
    }
    Ok(name)
}

fn arguments(method: &ImplItemFn) -> Result<Vec<(&Ident, &Type)>> {
    let mut out = Vec::new();
    for arg in &method.sig.inputs {
        if let FnArg::Typed(arg) = arg {
            let Pat::Ident(pattern) = &*arg.pat else {
                return Err(Error::new_spanned(&arg.pat, "expected a config key"));
            };
            out.push((&pattern.ident, &*arg.ty));
        }
    }
    Ok(out)
}

fn expand(args: TokenStream, mut block: ItemImpl) -> Result<Tokens> {
    let options = Options::parse(args)?;
    let ty = &block.self_ty;
    let name = options
        .name
        .ok_or_else(|| Error::new_spanned(ty, "expected name = \"...\""))?;
    let initial = options
        .initial
        .map(|x| quote!(::core::option::Option::Some(#x)))
        .unwrap_or(quote!(::core::option::Option::None));
    let mut bindings = Bindings::default();
    let mut params = Vec::new();
    for Param { name, ty, default } in &options.params {
        let key = name.unraw().to_string();
        let var = format_ident!("__param_{}", name);
        let mut read = quote!(<#ty as ::monte_signals::author::SignalParam>::read(__config, #key)?);
        if let Some(default) = default {
            read = quote!(if __config.params.contains_key(#key) { #read } else { #default });
        }
        bindings.setup.push(quote!(let #var: #ty = #read;));
        params.push((name, var, ty, None::<Tokens>));
    }
    let mut init = None;
    let mut declared = std::collections::BTreeSet::new();
    let mut handlers = Vec::new();
    let mut feed_fields = Vec::new();
    let mut after = quote!(Never);
    let mut emit = None;
    let mut numeric = true;
    for item in &mut block.items {
        let ImplItem::Fn(method) = item else {
            return Err(Error::new_spanned(item, "expected a signal method"));
        };
        let id = &method.sig.ident;
        let mut routes = Vec::new();
        let mut cleanup = None;
        for attr in &method.attrs {
            if attr.path().is_ident("init") {
                if init.replace(method.clone()).is_some() {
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
                            let Some((_, var, ty, slot)) = params.iter_mut().find(|(k, ..)| **k == key) else {
                                return Err(Error::new_spanned(key, "undeclared instrument parameter"));
                            };
                            if !arg.is_empty() || type_name(ty)? != "InstrumentId" {
                                return Err(Error::new_spanned(key, "expected one InstrumentId parameter"));
                            }
                            let slot = slot.get_or_insert_with(|| bindings.store(quote!(#ty), quote!(#var)));
                            feed_fields.push(quote!(#token: ::core::option::Option::Some(&#slot),));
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
                return Err(Error::new_spanned(
                    change.unwrap_or(id),
                    "change requires cleanup or ignore_cleanup",
                ));
            }
            let mut args = Vec::new();
            for (name, ty) in arguments(method)? {
                let arg = if let Some((_, var, param_ty, slot)) =
                    params.iter_mut().find(|(k, ..)| *k == name)
                {
                    let slot =
                        slot.get_or_insert_with(|| bindings.store(quote!(#param_ty), quote!(#var)));
                    if matches!(ty, Type::Reference(_)) {
                        quote!(&#slot)
                    } else {
                        slot.clone()
                    }
                } else if let Type::Reference(reference) = ty {
                    let event = type_name(&reference.elem)?;
                    if !routes.iter().all(|route| {
                        matches!(
                            (route.to_string().as_str(), event.as_str()),
                            ("book", "FeedBookUpdate") | ("trade", "FeedTradeUpdate")
                        )
                    }) {
                        return Err(Error::new_spanned(ty, "expected the event of this handler"));
                    }
                    quote!(__event)
                } else {
                    bindings.dependency(name, ty)?
                };
                args.push(arg);
            }
            let receiver = method.sig.receiver().map(|_| quote!(self,));
            let syn::ReturnType::Type(_, result) = &method.sig.output else {
                return Err(Error::new_spanned(id, "expected Out<T> or Emit<T>"));
            };
            let Type::Path(path) = &**result else {
                return Err(Error::new_spanned(result, "expected Out<T> or Emit<T>"));
            };
            let output_type = path.path.segments.last().unwrap();
            let syn::PathArguments::AngleBracketed(args_ty) = &output_type.arguments else {
                return Err(Error::new_spanned(result, "expected Out<T> or Emit<T>"));
            };
            numeric &= matches!(args_ty.args.first(), Some(syn::GenericArgument::Type(Type::Path(p))) if p.path.is_ident("f64"));
            let output = if output_type.ident == "Emit" {
                emit = Some(result.clone());
                quote!(emit)
            } else {
                quote!(output)
            };
            if cleanup == Some(true) {
                routes.push(format_ident!("cleanup"));
            }
            for route in routes {
                let key = route.to_string();
                let entry = if key == "change" {
                    format_ident!("on_inputs")
                } else {
                    format_ident!("on_{}", route)
                };
                let event = match key.as_str() {
                    "book" => quote!(, __event: &::monte_signals::prelude::FeedBookUpdate<'_>),
                    "trade" => quote!(, __event: &::monte_signals::prelude::FeedTradeUpdate<'_>),
                    _ => quote!(),
                };
                handlers.push(quote! {
                    #[inline(always)]
                    fn #entry(&mut self, __cx: &::monte_signals::author::Reads<'_, Self::Params> #event) -> ::monte_signals::Action {
                        let __params = __cx.params;
                        __cx.#output(Self::#id(#receiver #(#args),*))
                    }
                });
            }
            method.attrs.push(syn::parse_quote!(#[inline(always)]));
        } else if !method.attrs.iter().any(|a| a.path().is_ident("init")) {
            return Err(Error::new_spanned(id, "expected #[on(...)] or #[init]"));
        }
        method
            .attrs
            .retain(|a| !a.path().is_ident("on") && !a.path().is_ident("init"));
    }
    let make = if let Some(init) = init {
        let mut args = Vec::new();
        for (name, ty) in arguments(&init)? {
            if let Some((_, var, ..)) = params.iter().find(|(k, ..)| *k == name) {
                args.push(if matches!(ty, Type::Reference(_)) {
                    quote!(&#var)
                } else {
                    quote!(#var)
                });
            } else if type_name(ty)? == "Arity"
                && bindings
                    .inputs
                    .iter()
                    .any(|(k, t, _)| k == name && t == "Numbers")
            {
                let var = format_ident!("__input_{}", name);
                args.push(quote!(::monte_signals::author::Arity(#var.len())));
            } else {
                return Err(Error::new_spanned(
                    name,
                    "expected a parameter or list input arity",
                ));
            }
        }
        let id = init.sig.ident;
        quote!(Self::#id(#(#args),*).map_err(|e| ::monte_signals::author::ParamError::at(e, __config))?)
    } else {
        quote!(<Self as ::core::default::Default>::default())
    };
    if !numeric && let Some((last, ..)) = bindings.inputs.iter().find(|(_, t, _)| t == "Last<f64>")
    {
        return Err(Error::new_spanned(
            last,
            "Last<f64> requires numeric outputs; implement Signal for other payloads",
        ));
    }
    let Bindings {
        types,
        values,
        setup,
        ..
    } = bindings;
    if let Some(result) = emit
        && !declared.contains("after_packet")
    {
        return Err(Error::new_spanned(
            result,
            "Emit requires an after_packet handler",
        ));
    }
    if handlers.is_empty() {
        return Err(Error::new_spanned(ty, "expected at least one handler"));
    }
    let before = declared.contains("before_end_of_packet");
    Ok(quote! {
        #block
        impl ::monte_signals::Calculation for #ty {
            type Params = (#(#types,)*);
            const NAME: &'static str = #name;
            const INITIAL: ::core::option::Option<f64> = #initial;
            fn build(__config: &::monte_signals::author::SignalConfig) -> ::core::result::Result<::monte_signals::author::Built<Self>, ::monte_signals::BuildError> {
                let mut __ids = ::std::vec::Vec::new();
                #(#setup)*
                let __calc = #make;
                ::core::result::Result::Ok((__calc, (#(#values,)*), __ids))
            }
            const AFTER: ::monte_signals::author::After = ::monte_signals::author::After::#after;
            fn subscriptions(__params: &Self::Params) -> ::monte_signals::author::Subscriptions<'_> {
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
