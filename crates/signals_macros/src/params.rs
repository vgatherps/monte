use proc_macro2::TokenStream;
use quote::quote;
use syn::{Error, Expr, Fields, ItemEnum, ItemStruct, Result, ext::IdentExt};

pub fn params(item: ItemStruct) -> Result<TokenStream> {
    let name = item.ident;
    let Fields::Named(fields) = item.fields else {
        return Err(Error::new_spanned(name, "Params needs named fields"));
    };
    let mut parse = Vec::new();
    let mut describe = Vec::new();
    for field in fields.named {
        let id = field.ident.unwrap();
        let name = id.unraw().to_string();
        let ty = field.ty;
        let mut default = quote!(::core::option::Option::None);
        let mut rules = Vec::new();
        let mut flatten = false;
        for attr in field.attrs.iter().filter(|a| a.path().is_ident("param")) {
            attr.parse_nested_meta(|meta| {
                let key = &meta.path;
                if key.is_ident("flatten") {
                    flatten = true;
                } else if key.is_ident("default") {
                    let value: Expr = meta.value()?.parse()?;
                    default = quote!(::core::option::Option::Some(|| #value));
                } else if key.is_ident("min") || key.is_ident("gt") || key.is_ident("lt") {
                    let value: Expr = meta.value()?.parse()?;
                    rules.push(quote!(#key: ::core::option::Option::Some({
                        const {
                            use ::monte_signals::params::{Kind, Param};
                            ::core::assert!(::core::matches!(<#ty as Param>::KIND, Kind::Float | Kind::Int),
                                "min, gt and lt require a numeric setting");
                        }
                        ::core::convert::Into::into(#value)
                    })));
                } else {
                    return Err(meta.error("unknown parameter rule"));
                }
                Ok(())
            })?;
        }
        if flatten {
            parse.push(quote!(#id: <#ty as ::monte_signals::params::Params>::parse(config)?));
            describe.push(quote!(<#ty as ::monte_signals::params::Params>::describe(fields);));
        } else {
            let rule = quote!(::monte_signals::params::Rule { #(#rules,)* ..::core::default::Default::default() });
            parse.push(quote!(#id: #rule.read::<#ty>(config, #name, #default)?));
            describe.push(quote!(fields.push(#rule.describe::<#ty>(#name, #default));));
        }
    }
    Ok(quote! {
        impl ::monte_signals::params::Params for #name {
            fn parse(config: &::monte_signals::author::SignalConfig) -> ::core::result::Result<Self, ::monte_signals::BuildError> {
                ::core::result::Result::Ok(Self { #(#parse),* })
            }
            fn describe(fields: &mut ::std::vec::Vec<::monte_signals::params::ParamSchema>) {
                #(#describe)*
            }
        }
    })
}

pub fn choice(item: ItemEnum) -> Result<TokenStream> {
    let name = item.ident;
    let variants: Vec<_> = item.variants.iter().map(|v| &v.ident).collect();
    let choices: Vec<_> = variants
        .iter()
        .map(|id| {
            let mut key = String::new();
            for c in id.unraw().to_string().chars() {
                if c.is_uppercase() && !key.is_empty() {
                    key.push('_');
                }
                key.push(c.to_ascii_lowercase());
            }
            key
        })
        .collect();
    Ok(quote! {
        impl ::monte_signals::params::Serialize for #name {
            fn serialize<S: ::monte_signals::params::Serializer>(&self, serializer: S) -> ::core::result::Result<
                <S as ::monte_signals::params::Serializer>::Ok,
                <S as ::monte_signals::params::Serializer>::Error,
            > {
                ::monte_signals::params::Serializer::serialize_str(serializer, match self { #(Self::#variants => #choices,)* })
            }
        }
        impl ::monte_signals::params::Param for #name {
            const KIND: ::monte_signals::params::Kind = ::monte_signals::params::Kind::Choice { choices: &[#(#choices),*] };
            fn parse(value: &::monte_signals::params::Value) -> ::core::option::Option<Self> {
                match value.as_str()? {
                    #(#choices => ::core::option::Option::Some(Self::#variants),)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    })
}
