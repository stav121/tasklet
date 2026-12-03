//! Attribute macros for the `tasklet` crate.
//!
//! Use them through tasklet's `macros` feature (`tasklet::step`, `tasklet::task`,
//! `tasklet::main`); the documentation with examples is on those re-exports. The code
//! these macros generate names items under `::tasklet`, so the crate must be available
//! under that name.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Expr, ExprLit, FnArg, GenericArgument, ItemFn, Lit, LitStr, Meta, Pat, PathArguments,
    ReturnType, Token, Type,
};

/// Turn an `async fn` into a reusable step. See `tasklet::step`.
#[proc_macro_attribute]
pub fn step(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = syn::parse_macro_input!(attr as Args);
    let function = syn::parse_macro_input!(item as ItemFn);
    expand_step(args, function)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Turn a function returning a `Pipeline` into a scheduled task. See `tasklet::task`.
#[proc_macro_attribute]
pub fn task(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = syn::parse_macro_input!(attr as Args);
    let function = syn::parse_macro_input!(item as ItemFn);
    expand_task(args, function)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Run an `async fn main` on a multi-thread Tokio runtime. See `tasklet::main`.
#[proc_macro_attribute]
pub fn main(attr: TokenStream, item: TokenStream) -> TokenStream {
    let function = syn::parse_macro_input!(item as ItemFn);
    match expand_main(attr.into(), function.clone()) {
        Ok(tokens) => tokens.into(),
        // Keep the function, so the only error is ours and not also "`main` not found".
        Err(error) => {
            let error = error.into_compile_error();
            let mut function = function;
            function.sig.asyncness = None;
            quote!(#error #function).into()
        }
    }
}

/// Attribute arguments: an optional leading string literal followed by `key = value`
/// pairs, all separated by commas.
struct Args {
    positional: Option<LitStr>,
    pairs: Vec<(syn::Ident, Expr)>,
    /// Bare keys without a value, such as `once` or `parallel`.
    flags: Vec<syn::Ident>,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut positional = None;
        if input.peek(LitStr) {
            positional = Some(input.parse()?);
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        let metas = Punctuated::<Meta, Token![,]>::parse_terminated(input)?;
        let mut pairs = Vec::new();
        let mut flags: Vec<syn::Ident> = Vec::new();
        for meta in metas {
            match meta {
                Meta::Path(path) if path.get_ident().is_some() => {
                    let flag = path.get_ident().cloned().unwrap();
                    if flags.contains(&flag) {
                        return Err(syn::Error::new(
                            flag.span(),
                            format!("`{flag}` is set twice"),
                        ));
                    }
                    flags.push(flag);
                }
                Meta::NameValue(pair) => {
                    let key = pair.path.get_ident().cloned().ok_or_else(|| {
                        syn::Error::new(pair.path.span(), "expected a plain key such as `name`")
                    })?;
                    if pairs.iter().any(|(k, _): &(syn::Ident, Expr)| *k == key) {
                        return Err(syn::Error::new(key.span(), format!("`{key}` is set twice")));
                    }
                    pairs.push((key, pair.value));
                }
                other => {
                    return Err(syn::Error::new(
                        other.span(),
                        "expected `key = value`, for example `name = \"export\"`",
                    ))
                }
            }
        }
        Ok(Args {
            positional,
            pairs,
            flags,
        })
    }
}

impl Args {
    fn take(&mut self, key: &str) -> Option<(syn::Ident, Expr)> {
        let index = self.pairs.iter().position(|(k, _)| k == key)?;
        Some(self.pairs.remove(index))
    }

    /// Take a bare flag such as `once`.
    fn take_flag(&mut self, flag: &str) -> Option<syn::Ident> {
        let index = self.flags.iter().position(|f| f == flag)?;
        Some(self.flags.remove(index))
    }

    fn reject_rest(&self, allowed: &str) -> syn::Result<()> {
        if let Some(flag) = self.flags.first() {
            return Err(syn::Error::new(
                flag.span(),
                format!("unknown argument `{flag}`; expected one of: {allowed}"),
            ));
        }
        match self.pairs.first() {
            Some((key, _)) => Err(syn::Error::new(
                key.span(),
                format!("unknown argument `{key}`; expected one of: {allowed}"),
            )),
            None => Ok(()),
        }
    }
}

/// The path the generated code uses to reach tasklet: `::tasklet`, or the path given
/// with `crate = "..."` when tasklet is reached through a re-export.
fn crate_path(args: &mut Args) -> syn::Result<TokenStream2> {
    match args.take("crate") {
        None => Ok(quote!(::tasklet)),
        Some((_, value)) => {
            let lit = string_literal(&value, "`crate`")?;
            let path: syn::Path = lit.parse().map_err(|_| {
                syn::Error::new(
                    lit.span(),
                    "`crate` must be a path, for example \"::my_crate::tasklet\"",
                )
            })?;
            Ok(quote!(#path))
        }
    }
}

fn string_literal(expr: &Expr, what: &str) -> syn::Result<LitStr> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Str(lit), ..
        }) => Ok(lit.clone()),
        other => Err(syn::Error::new(
            other.span(),
            format!("{what} must be a string literal"),
        )),
    }
}

fn int_literal(expr: &Expr, what: &str) -> syn::Result<u32> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Int(lit), ..
        }) => lit.base10_parse::<u32>(),
        other => Err(syn::Error::new(
            other.span(),
            format!("{what} must be an integer literal"),
        )),
    }
}

/// A duration: a string literal such as `"500ms"`, `"5s"`, `"2m"` or `"1h"`, or any
/// expression of type `std::time::Duration`.
fn duration(expr: &Expr) -> syn::Result<TokenStream2> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Str(lit), ..
    }) = expr
    {
        let text = lit.value();
        let text = text.trim();
        let split = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        let (number, unit) = text.split_at(split);
        let number: u64 = number.parse().map_err(|_| {
            syn::Error::new(
                lit.span(),
                "expected a duration such as \"500ms\", \"5s\", \"2m\" or \"1h\"",
            )
        })?;
        let millis = match unit {
            "ms" => Some(number),
            "s" => number.checked_mul(1_000),
            "m" => number.checked_mul(60_000),
            "h" => number.checked_mul(3_600_000),
            _ => {
                return Err(syn::Error::new(
                    lit.span(),
                    "unknown unit; use ms, s, m or h, for example \"30s\"",
                ))
            }
        }
        .ok_or_else(|| syn::Error::new(lit.span(), "duration is too large"))?;
        return Ok(quote_spanned!(lit.span()=> ::std::time::Duration::from_millis(#millis)));
    }
    Ok(quote!(#expr))
}

/// How a step argument is supplied.
enum ArgKind {
    /// `&TaskContext` / `&Ctx`.
    ContextRef,
    /// `TaskContext` / `Ctx` by value.
    ContextOwned,
    /// `&T`: borrowed from the run's values.
    Borrow(Type),
    /// `&mut T`: mutably borrowed from the run's values.
    BorrowMut(Type),
    /// `T`: cloned from the run's values.
    Cloned(Type),
    /// `Shared<T>`: a scheduler resource.
    Resource(Type),
}

fn last_segment_is(ty: &Type, names: &[&str]) -> bool {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| names.iter().any(|name| segment.ident == name)),
        _ => false,
    }
}

const CONTEXT_NAMES: &[&str] = &["TaskContext", "Ctx"];

/// Types that cannot be stored as a run value because their size is not known.
fn reject_unsized(ty: &Type) -> syn::Result<()> {
    let unsized_type = match ty {
        Type::Slice(_) | Type::TraitObject(_) => true,
        Type::Path(path) => path.qself.is_none() && path.path.is_ident("str"),
        _ => false,
    };
    if unsized_type {
        return Err(syn::Error::new(
            ty.span(),
            "run values are stored by type and need a sized, owned type; \
             use `String`, `Vec<T>` or a struct instead",
        ));
    }
    Ok(())
}

/// Remove the invisible groups `macro_rules!` wraps around substituted types.
fn ungroup(ty: &Type) -> &Type {
    match ty {
        Type::Group(group) => ungroup(&group.elem),
        Type::Paren(paren) => ungroup(&paren.elem),
        other => other,
    }
}

fn classify(ty: &Type) -> syn::Result<ArgKind> {
    let ty = ungroup(ty);
    match ty {
        Type::Reference(reference) => {
            if reference.lifetime.is_some() {
                return Err(syn::Error::new(
                    reference.span(),
                    "step arguments cannot name a lifetime",
                ));
            }
            let inner = ungroup(&reference.elem).clone();
            reject_unsized(&inner)?;
            if last_segment_is(&inner, CONTEXT_NAMES) {
                if reference.mutability.is_some() {
                    return Err(syn::Error::new(
                        reference.span(),
                        "take the context as `&TaskContext` or `TaskContext`, not `&mut`",
                    ));
                }
                Ok(ArgKind::ContextRef)
            } else if reference.mutability.is_some() {
                Ok(ArgKind::BorrowMut(inner))
            } else {
                Ok(ArgKind::Borrow(inner))
            }
        }
        Type::Path(path) => {
            if last_segment_is(ty, CONTEXT_NAMES) {
                return Ok(ArgKind::ContextOwned);
            }
            let segment = path.path.segments.last().expect("a path has a segment");
            if segment.ident == "Shared" {
                if let PathArguments::AngleBracketed(arguments) = &segment.arguments {
                    if let (1, Some(GenericArgument::Type(inner))) =
                        (arguments.args.len(), arguments.args.first())
                    {
                        return Ok(ArgKind::Resource(inner.clone()));
                    }
                }
                return Err(syn::Error::new(
                    segment.span(),
                    "expected `Shared<T>` with one type argument",
                ));
            }
            Ok(ArgKind::Cloned(ty.clone()))
        }
        Type::ImplTrait(_) => Err(syn::Error::new(
            ty.span(),
            "step arguments need a concrete type; `impl Trait` cannot be looked up by type",
        )),
        other => {
            reject_unsized(other)?;
            Ok(ArgKind::Cloned(other.clone()))
        }
    }
}

/// Whether the token stream mentions `Self`. The function body moves into an `impl`
/// block, where `Self` would silently mean the generated struct.
/// `Self` inside a local `impl` or `trait` block is valid and is skipped.
fn mentions_self(tokens: TokenStream2) -> Option<Span> {
    let mut in_item_header = false;
    for token in tokens {
        match token {
            proc_macro2::TokenTree::Ident(ident) if ident == "impl" || ident == "trait" => {
                in_item_header = true;
            }
            proc_macro2::TokenTree::Ident(ident) if ident == "Self" && !in_item_header => {
                return Some(ident.span())
            }
            proc_macro2::TokenTree::Group(group) => {
                let is_item_body =
                    in_item_header && group.delimiter() == proc_macro2::Delimiter::Brace;
                if is_item_body {
                    in_item_header = false;
                } else if let Some(span) = mentions_self(group.stream()) {
                    return Some(span);
                }
            }
            proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ';' => {
                in_item_header = false;
            }
            _ => {}
        }
    }
    None
}

fn type_key(ty: &Type) -> String {
    quote!(#ty).to_string()
}

fn check_plain_fn(function: &ItemFn, what: &str) -> syn::Result<()> {
    let signature = &function.sig;
    if !signature.generics.params.is_empty() || signature.generics.where_clause.is_some() {
        return Err(syn::Error::new(
            signature.generics.span(),
            format!("a {what} cannot be generic"),
        ));
    }
    if let Some(receiver) = signature.receiver() {
        return Err(syn::Error::new(
            receiver.span(),
            format!("a {what} must be a free function, not a method"),
        ));
    }
    if let Some(span) = mentions_self(quote!(#function)) {
        return Err(syn::Error::new(
            span,
            format!("`Self` has no meaning in a free function; a {what} cannot use it"),
        ));
    }
    if let Some(variadic) = &signature.variadic {
        return Err(syn::Error::new(
            variadic.span(),
            format!("a {what} cannot be variadic"),
        ));
    }
    if signature.constness.is_some() || signature.unsafety.is_some() || signature.abi.is_some() {
        return Err(syn::Error::new(
            signature.span(),
            format!("a {what} cannot be `const`, `unsafe` or `extern`"),
        ));
    }
    Ok(())
}

/// The attributes kept on the generated struct: documentation and lints.
fn outer_docs(function: &ItemFn) -> Vec<&syn::Attribute> {
    function
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .collect()
}

fn expand_step(mut args: Args, function: ItemFn) -> syn::Result<TokenStream2> {
    let krate = crate_path(&mut args)?;
    check_plain_fn(&function, "step")?;
    if function.sig.asyncness.is_none() {
        return Err(syn::Error::new(
            function.sig.fn_token.span(),
            "a step must be an `async fn`",
        ));
    }
    if let Some(positional) = &args.positional {
        return Err(syn::Error::new(
            positional.span(),
            "unexpected string; use `name = \"...\"` to rename a step",
        ));
    }

    let ident = &function.sig.ident;
    let vis = &function.vis;
    let docs = outer_docs(&function);

    let name = match args.take("name") {
        Some((_, value)) => string_literal(&value, "`name`")?,
        None => LitStr::new(&ident.to_string(), ident.span()),
    };
    let mut config = quote!(#krate::step::StepConfig::new());
    if let Some((_, value)) = args.take("timeout") {
        let value = duration(&value)?;
        config = quote!(#config.timeout(#value));
    }
    if let Some((_, value)) = args.take("retry") {
        config = quote!(#config.retry(#value));
    }
    args.reject_rest("name, timeout, retry, crate")?;

    // Classify the arguments.
    let mut extract = Vec::new();
    let mut lock = Vec::new();
    let mut pass = Vec::new();
    let mut signature = quote!(#krate::step::StepSignature::new());
    let mut seen: Vec<(String, Span)> = Vec::new();
    for (index, input) in function.sig.inputs.iter().enumerate() {
        let FnArg::Typed(typed) = input else {
            unreachable!("receivers are rejected above")
        };
        if !matches!(&*typed.pat, Pat::Ident(_) | Pat::Wild(_)) {
            return Err(syn::Error::new(
                typed.pat.span(),
                "step arguments must be plain names",
            ));
        }
        let slot = format_ident!("__tasklet_slot_{}", index);
        let value = format_ident!("__tasklet_value_{}", index);
        let kind = classify(&typed.ty)?;
        if let ArgKind::Borrow(ty) | ArgKind::BorrowMut(ty) | ArgKind::Cloned(ty) = &kind {
            let key = type_key(ty);
            if let Some((_, _)) = seen.iter().find(|(k, _)| *k == key) {
                return Err(syn::Error::new(
                    typed.ty.span(),
                    "a step can take each value type once; it would otherwise borrow the same value twice",
                ));
            }
            seen.push((key, typed.ty.span()));
        }
        match kind {
            ArgKind::ContextRef => pass.push(quote!(&__tasklet_ctx)),
            ArgKind::ContextOwned => pass.push(quote!(::std::clone::Clone::clone(&__tasklet_ctx))),
            ArgKind::Borrow(ty) => {
                signature = quote!(#signature.reads::<#ty>());
                extract.push(quote!(let #slot = #krate::__private::input::<#ty>(&__tasklet_ctx)?;));
                lock.push(quote!(let #value = #krate::__private::borrow(&#slot)?;));
                pass.push(quote!(&*#value));
            }
            ArgKind::BorrowMut(ty) => {
                signature = quote!(#signature.modifies::<#ty>());
                extract.push(quote!(let #slot = #krate::__private::input::<#ty>(&__tasklet_ctx)?;));
                lock.push(quote!(let mut #value = #krate::__private::borrow_mut(&#slot)?;));
                pass.push(quote!(&mut *#value));
            }
            ArgKind::Cloned(ty) => {
                signature = quote!(#signature.reads::<#ty>());
                extract.push(quote!(let #slot = #krate::__private::input::<#ty>(&__tasklet_ctx)?;));
                lock.push(quote!(
                    let #value: #ty = ::std::clone::Clone::clone(&*#krate::__private::borrow(&#slot)?);
                ));
                pass.push(quote!(#value));
            }
            ArgKind::Resource(ty) => {
                signature = quote!(#signature.uses::<#ty>());
                extract.push(quote!(
                    let #value = #krate::__private::resource::<#ty>(&__tasklet_ctx)?;
                ));
                pass.push(quote!(#value));
            }
        }
    }

    let output_type = match &function.sig.output {
        ReturnType::Default => quote!(()),
        ReturnType::Type(_, ty) => {
            if let Type::ImplTrait(_) = &**ty {
                return Err(syn::Error::new(
                    ty.span(),
                    "a step must return a named type (later steps look its output up by type), \
                     for example `StepResult<Rows>`",
                ));
            }
            quote!(#ty)
        }
    };

    // The user's function becomes a private associated function of a hidden struct that
    // implements `Step`. The function's own name is given to a plain function returning
    // that struct: tasklet implements `Step` for such functions, and unlike a unit
    // struct, a function does not collide with local bindings of the same name.
    let hidden = format_ident!("__tasklet_step_{}", ident);
    let mut inner = function.clone();
    inner.sig.ident = format_ident!("run");
    inner.vis = syn::Visibility::Inherited;
    inner.attrs.retain(|attr| !attr.path().is_ident("doc"));

    Ok(quote! {
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, Default)]
        #vis struct #hidden;

        impl #hidden {
            #inner
        }

        impl #krate::step::Step for #hidden {
            fn name(&self) -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(#name)
            }

            fn signature(&self) -> ::std::option::Option<#krate::step::StepSignature> {
                ::std::option::Option::Some(#krate::__private::writes::<#output_type>(#signature))
            }

            fn config(&self) -> #krate::step::StepConfig {
                #config
            }

            fn call(&mut self, __tasklet_ctx: #krate::TaskContext) -> #krate::task::StepFuture {
                ::std::boxed::Box::pin(async move {
                    #(#extract)*
                    #(#lock)*
                    let __tasklet_output: #output_type = #hidden::run(#(#pass),*).await;
                    #krate::__private::finish(&__tasklet_ctx, __tasklet_output)
                })
            }
        }

        #(#docs)*
        #vis fn #ident(_: #krate::step::StepToken) -> #hidden {
            #hidden
        }
    })
}

/// The schedule keys a task accepts, with the builder call each one becomes.
const SCHEDULE_KEYS: &str =
    "cron, every_seconds, every_minutes, every_hours, hourly_at, daily_at, once";

fn expand_task(mut args: Args, function: ItemFn) -> syn::Result<TokenStream2> {
    let krate = crate_path(&mut args)?;
    check_plain_fn(&function, "task function")?;
    if let Some(asyncness) = &function.sig.asyncness {
        return Err(syn::Error::new(
            asyncness.span(),
            "a task function only describes the task and runs once at startup; \
             make it a plain `fn` and put the async work in steps",
        ));
    }
    if let Some(input) = function.sig.inputs.first() {
        return Err(syn::Error::new(
            input.span(),
            "a task function takes no arguments; steps receive their inputs instead",
        ));
    }

    let ident = &function.sig.ident;
    let vis = &function.vis;
    let docs = outer_docs(&function);

    // Exactly one schedule.
    let mut schedules = Vec::new();
    if let Some(cron) = args.positional.take() {
        schedules.push((cron.span(), cron_call(&cron)?));
    }
    if let Some((key, value)) = args.take("cron") {
        schedules.push((key.span(), cron_call(&string_literal(&value, "`cron`")?)?));
    }
    for key in ["every_seconds", "every_minutes", "every_hours", "hourly_at"] {
        if let Some((key, value)) = args.take(key) {
            let n = int_literal(&value, &format!("`{key}`"))?;
            check_helper(&key, &value, n)?;
            let method = format_ident!("{}", key);
            schedules.push((key.span(), quote!(.#method(#n))));
        }
    }
    if let Some((key, value)) = args.take("daily_at") {
        let lit = string_literal(&value, "`daily_at`")?;
        let (hour, minute) = parse_time(&lit)?;
        schedules.push((key.span(), quote!(.daily_at(#hour, #minute))));
    }
    if let Some(flag) = args.take_flag("once") {
        schedules.push((flag.span(), quote!(.once())));
    }
    let schedule = match schedules.len() {
        1 => schedules.remove(0).1,
        0 => {
            return Err(syn::Error::new(
                ident.span(),
                format!("a task needs a schedule: a cron string or one of {SCHEDULE_KEYS}"),
            ))
        }
        _ => {
            return Err(syn::Error::new(
                schedules[1].0,
                "a task takes exactly one schedule",
            ))
        }
    };

    let name = match args.take("name") {
        Some((_, value)) => string_literal(&value, "`name`")?,
        None => LitStr::new(&ident.to_string(), ident.span()),
    };
    let description = match args.take("description") {
        Some((_, value)) => string_literal(&value, "`description`")?,
        None => name.clone(),
    };
    let parallel = args.take_flag("parallel").map(|_| quote!(.parallel()));
    args.reject_rest(&format!(
        "{SCHEDULE_KEYS}, name, description, parallel, crate"
    ))?;

    // As for steps: a hidden struct implements `IntoTask`, and the function's name is
    // given to a plain function returning it.
    let hidden = format_ident!("__tasklet_task_{}", ident);
    let mut inner = function.clone();
    inner.sig.ident = format_ident!("pipeline");
    inner.vis = syn::Visibility::Inherited;
    inner.attrs.retain(|attr| !attr.path().is_ident("doc"));

    Ok(quote! {
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, Default)]
        #vis struct #hidden;

        impl #hidden {
            #inner
        }

        impl #krate::IntoTask for #hidden {
            fn into_task<__TaskletTz>(
                self,
                timezone: __TaskletTz,
            ) -> #krate::TaskResult<#krate::Task<__TaskletTz>>
            where
                __TaskletTz: #krate::__private::chrono::TimeZone
                    + ::std::clone::Clone
                    + ::std::marker::Send
                    + 'static,
                <__TaskletTz as #krate::__private::chrono::TimeZone>::Offset: ::std::marker::Send,
            {
                #krate::TaskBuilder::new(timezone)
                    #schedule
                    .name(#name)
                    .description(#description)
                    .pipeline(#hidden::pipeline())
                    #parallel
                    .build()
            }
        }

        #(#docs)*
        #vis fn #ident(_: #krate::TaskToken) -> #hidden {
            #hidden
        }
    })
}

/// Check a schedule helper's number by parsing the cron expression the `TaskBuilder`
/// helper of the same name builds, so both reject the same values.
fn check_helper(key: &syn::Ident, value: &Expr, n: u32) -> syn::Result<()> {
    let (expression, range) = match key.to_string().as_str() {
        "every_seconds" => (format!("*/{n} * * * * * *"), "between 1 and 59"),
        "every_minutes" => (format!("0 */{n} * * * * *"), "between 1 and 59"),
        "every_hours" => (format!("0 0 */{n} * * * *"), "between 1 and 23"),
        _ => (format!("0 {n} * * * * *"), "between 0 and 59"),
    };
    let in_range = match key.to_string().as_str() {
        "every_hours" => (1..=23).contains(&n),
        "hourly_at" => n <= 59,
        _ => (1..=59).contains(&n),
    };
    if !in_range || expression.parse::<cron::Schedule>().is_err() {
        return Err(syn::Error::new(
            value.span(),
            format!("`{key}` must be {range}"),
        ));
    }
    Ok(())
}

/// `.every("...")` after checking the expression at compile time.
fn cron_call(lit: &LitStr) -> syn::Result<TokenStream2> {
    let expression = lit.value();
    let fields = expression.split_whitespace().count();
    if !(6..=7).contains(&fields) {
        return Err(syn::Error::new(
            lit.span(),
            format!(
                "expected a cron expression with 6 or 7 fields (sec min hour day month weekday [year]), found {fields}"
            ),
        ));
    }
    if let Err(error) = expression.parse::<cron::Schedule>() {
        return Err(syn::Error::new(
            lit.span(),
            format!("invalid cron expression: {error}"),
        ));
    }
    Ok(quote!(.every(#lit)))
}

/// `"HH:MM"` to (hour, minute).
fn parse_time(lit: &LitStr) -> syn::Result<(u32, u32)> {
    let text = lit.value();
    let error = || {
        syn::Error::new(
            lit.span(),
            "expected a time of day as \"HH:MM\", for example \"02:30\"",
        )
    };
    let (hour, minute) = text.split_once(':').ok_or_else(error)?;
    let hour: u32 = hour.trim().parse().map_err(|_| error())?;
    let minute: u32 = minute.trim().parse().map_err(|_| error())?;
    if hour > 23 || minute > 59 {
        return Err(error());
    }
    Ok((hour, minute))
}

fn expand_main(attr: TokenStream2, function: ItemFn) -> syn::Result<TokenStream2> {
    let mut args: Args = syn::parse2(attr)?;
    let krate = crate_path(&mut args)?;
    if let Some(positional) = &args.positional {
        return Err(syn::Error::new(
            positional.span(),
            "`#[tasklet::main]` takes no schedule; its only argument is `crate`",
        ));
    }
    args.reject_rest("crate")?;
    if function.sig.asyncness.is_none() {
        return Err(syn::Error::new(
            function.sig.fn_token.span(),
            "`#[tasklet::main]` goes on an `async fn`",
        ));
    }
    if !function.sig.inputs.is_empty() || !function.sig.generics.params.is_empty() {
        return Err(syn::Error::new(
            function.sig.inputs.span(),
            "`main` takes no arguments and no generics",
        ));
    }
    let attrs = &function.attrs;
    let vis = &function.vis;
    let ident = &function.sig.ident;
    let output = &function.sig.output;
    let body = &function.block;
    Ok(quote! {
        #(#attrs)*
        #vis fn #ident() #output {
            #krate::__private::block_on(async move #body)
        }
    })
}
