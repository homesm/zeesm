//! `#[derive(Held)]` for zeesm's `held_bytes::Held`: the heap bytes a struct or enum holds are
//! what its fields hold. A field marked `#[held(skip)]` is left out (a handle or cache the
//! gateway does not count as its data). The generated code names `crate::held_bytes`, so the
//! derive is for types inside the zeesm crate.
use proc_macro::TokenStream;
use proc_macro2::TokenStream as Tokens;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, parse_macro_input, spanned::Spanned};

#[proc_macro_derive(Held, attributes(held))]
pub fn derive(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(input: &DeriveInput) -> syn::Result<Tokens> {
    let name = &input.ident;
    let mut generics = input.generics.clone();
    for parameter in generics.type_params_mut() {
        parameter
            .bounds
            .push(syn::parse_quote!(crate::held_bytes::Held));
    }
    let (implementation, arguments, clause) = generics.split_for_impl();
    let body = match &input.data {
        Data::Struct(data) => {
            let mut sum = Vec::new();
            for (index, field) in data.fields.iter().enumerate() {
                if skipped(field)? {
                    continue;
                }
                let member = match &field.ident {
                    Some(ident) => quote!(#ident),
                    None => {
                        let index = syn::Index::from(index);
                        quote!(#index)
                    }
                };
                sum.push(quote!(crate::held_bytes::Held::held(&self.#member, seen)));
            }
            quote!(0usize #(+ #sum)*)
        }
        Data::Enum(data) => {
            let mut arms = Vec::new();
            for variant in &data.variants {
                let ident = &variant.ident;
                let mut bound = Vec::new();
                let pattern = match &variant.fields {
                    Fields::Named(fields) => {
                        let mut names = Vec::new();
                        for field in &fields.named {
                            if skipped(field)? {
                                continue;
                            }
                            let name = field.ident.as_ref().expect("named field");
                            names.push(quote!(#name));
                            bound.push(quote!(#name));
                        }
                        quote!({ #(#names,)* .. })
                    }
                    Fields::Unnamed(fields) => {
                        let mut names = Vec::new();
                        for (index, field) in fields.unnamed.iter().enumerate() {
                            if skipped(field)? {
                                names.push(quote!(_));
                                continue;
                            }
                            let name = format_ident!("field{index}");
                            names.push(quote!(#name));
                            bound.push(quote!(#name));
                        }
                        quote!((#(#names),*))
                    }
                    Fields::Unit => quote!(),
                };
                arms.push(quote!(
                    Self::#ident #pattern => 0usize #(+ crate::held_bytes::Held::held(#bound, seen))*,
                ));
            }
            if arms.is_empty() {
                quote!(match *self {})
            } else {
                quote!(match self { #(#arms)* })
            }
        }
        Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "Held cannot be derived for a union",
            ));
        }
    };
    Ok(quote! {
        impl #implementation crate::held_bytes::Held for #name #arguments #clause {
            fn held(&self, seen: &mut crate::held_bytes::Seen) -> usize {
                #body
            }
        }
    })
}

/// Whether the field carries `#[held(skip)]`; any other `held` argument is an error.
fn skipped(field: &syn::Field) -> syn::Result<bool> {
    let mut skip = false;
    for attribute in field.attrs.iter().filter(|a| a.path().is_ident("held")) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("skip") {
                skip = true;
                Ok(())
            } else {
                Err(meta.error("expected `skip`"))
            }
        })?;
    }
    Ok(skip)
}
