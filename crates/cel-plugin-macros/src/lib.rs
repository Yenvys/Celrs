use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{Expr, ExprArray, ExprLit, ItemFn, Lit, Meta, Token};

fn parse_str_lit(expr: &Expr) -> syn::Result<String> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Str(s), ..
    }) = expr
    {
        return Ok(s.value());
    }
    Err(syn::Error::new_spanned(expr, "harus berupa string literal"))
}

fn parse_bool_lit(expr: &Expr) -> syn::Result<bool> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Bool(b), ..
    }) = expr
    {
        return Ok(b.value());
    }
    Err(syn::Error::new_spanned(expr, "harus berupa boolean literal"))
}

fn parse_str_array(expr: &Expr) -> syn::Result<Vec<String>> {
    if let Expr::Array(ExprArray { elems, .. }) = expr {
        return elems.iter().map(parse_str_lit).collect();
    }
    Err(syn::Error::new_spanned(expr, "harus berupa array string"))
}

/// Registers a `fn(&PluginContext) -> BotResult<()>` into `cel_plugin_api::PLUGIN_REGISTRY`.
#[proc_macro_attribute]
pub fn cel_plugin(attr: TokenStream, item: TokenStream) -> TokenStream {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let args = match parser.parse(attr) {
        Ok(v) => v,
        Err(e) => return e.to_compile_error().into(),
    };
    let func: ItemFn = match syn::parse(item) {
        Ok(f) => f,
        Err(e) => return e.to_compile_error().into(),
    };

    let fn_ident = &func.sig.ident;
    let mut name = fn_ident.to_string();
    let mut aliases: Vec<String> = Vec::new();
    let mut category = "general".to_owned();
    let mut description = String::new();
    let mut usage = String::new();
    let mut scope = "anywhere".to_owned();
    let mut owner_only = false;
    let mut admin_only = false;
    let mut bot_admin_only = false;

    for meta in args {
        let Meta::NameValue(nv) = meta else {
            return syn::Error::new_spanned(meta, "argumen harus berbentuk key = value")
                .to_compile_error()
                .into();
        };
        let key = nv
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        let res = match key.as_str() {
            "name" => parse_str_lit(&nv.value).map(|v| name = v),
            "aliases" => parse_str_array(&nv.value).map(|v| aliases = v),
            "category" => parse_str_lit(&nv.value).map(|v| category = v),
            "description" => parse_str_lit(&nv.value).map(|v| description = v),
            "usage" => parse_str_lit(&nv.value).map(|v| usage = v),
            "scope" => parse_str_lit(&nv.value).map(|v| scope = v),
            "owner_only" => parse_bool_lit(&nv.value).map(|v| owner_only = v),
            "admin_only" => parse_bool_lit(&nv.value).map(|v| admin_only = v),
            "bot_admin_only" => parse_bool_lit(&nv.value).map(|v| bot_admin_only = v),
            _ => Err(syn::Error::new_spanned(nv.path, "atribut plugin tidak dikenal")),
        };
        if let Err(e) = res {
            return e.to_compile_error().into();
        }
    }

    if aliases.is_empty() {
        aliases.push(name.clone());
    }

    let cat_tokens = match category.to_ascii_lowercase().as_str() {
        "general" => quote!(::cel_plugin_api::CommandCategory::General),
        "downloader" => quote!(::cel_plugin_api::CommandCategory::Downloader),
        "media" => quote!(::cel_plugin_api::CommandCategory::Media),
        "sticker" => quote!(::cel_plugin_api::CommandCategory::Sticker),
        "search" => quote!(::cel_plugin_api::CommandCategory::Search),
        "owner" => quote!(::cel_plugin_api::CommandCategory::Owner),
        _ => {
            return syn::Error::new_spanned(
                &func.sig.ident,
                "category harus 'general', 'downloader', 'media', 'sticker', 'search', atau 'owner'",
            )
            .to_compile_error()
            .into();
        }
    };

    let scope_tokens = match scope.to_ascii_lowercase().as_str() {
        "anywhere" => quote!(::cel_plugin_api::CommandScope::Anywhere),
        "group" => quote!(::cel_plugin_api::CommandScope::GroupOnly),
        "private" => quote!(::cel_plugin_api::CommandScope::PrivateOnly),
        _ => {
            return syn::Error::new_spanned(&func.sig.ident, "scope harus 'anywhere', 'group', atau 'private'")
                .to_compile_error()
                .into();
        }
    };

    let ident_suffix = if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        name.to_ascii_uppercase()
    } else {
        fn_ident
            .to_string()
            .strip_prefix("handle_")
            .unwrap_or(&fn_ident.to_string())
            .to_ascii_uppercase()
    };
    let static_ident = format_ident!("PLUGIN_{}", ident_suffix);
    let alias_lits = aliases.iter();

    quote! {
        #func

        #[::cel_plugin_api::linkme::distributed_slice(::cel_plugin_api::PLUGIN_REGISTRY)]
        #[linkme(crate = ::cel_plugin_api::linkme)]
        pub static #static_ident: ::cel_plugin_api::PluginEntry = ::cel_plugin_api::PluginEntry {
            meta: ::cel_plugin_api::PluginMeta {
                name: #name,
                aliases: &[#(#alias_lits),*],
                category: #cat_tokens,
                description: #description,
                usage: #usage,
                scope: #scope_tokens,
                owner_only: #owner_only,
                admin_only: #admin_only,
                bot_admin_only: #bot_admin_only,
            },
            handler: #fn_ident,
        };
    }
    .into()
}
