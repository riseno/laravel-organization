//! The attributes of [laravel-organization](https://github.com/riseno/laravel-organization) that
//! scope a model to the current organization or project, or keep its table to each organization's
//! database. The `laravel_organization` crate re-exports and documents them.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::{Attribute, ItemStruct, Meta, Type, parse_macro_input, parse_quote};

#[derive(Clone, Copy)]
enum Level {
    Organization,
    Project,
}

impl Level {
    const fn column(self) -> &'static str {
        match self {
            Self::Organization => "organization_id",
            Self::Project => "project_id",
        }
    }

    const fn attribute(self) -> &'static str {
        match self {
            Self::Organization => "belongs_to_organization",
            Self::Project => "belongs_to_project",
        }
    }
}

/// Scopes a model to the current organization. See `laravel_organization::belongs_to_organization`.
#[proc_macro_attribute]
pub fn belongs_to_organization(args: TokenStream, item: TokenStream) -> TokenStream {
    expand(
        args,
        parse_macro_input!(item as ItemStruct),
        Level::Organization,
    )
}

/// Scopes a model to the current project. See `laravel_organization::belongs_to_project`.
#[proc_macro_attribute]
pub fn belongs_to_project(args: TokenStream, item: TokenStream) -> TokenStream {
    expand(args, parse_macro_input!(item as ItemStruct), Level::Project)
}

/// Keeps a model's table to each organization's database. See
/// `laravel_organization::in_organization_database`.
#[proc_macro_attribute]
pub fn in_organization_database(args: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemStruct);
    let args = TokenStream2::from(args);
    let name = &item.ident;
    let result = if !args.is_empty() {
        Err(syn::Error::new_spanned(
            args,
            "`#[in_organization_database]` takes no arguments",
        ))
    } else if !item.attrs.iter().any(is_model) {
        Err(syn::Error::new(
            Span::call_site(),
            format!(
                "put `#[in_organization_database]` above `#[model]`, so it can register `{name}`'s table"
            ),
        ))
    } else {
        let table = organization_table(
            name,
            quote!(::core::option::Option::Some(|| {
                ::laravel_organization::__private::export_organization_table(#name::query())
            })),
        );
        Ok(quote!(#item #table))
    };
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Registers the model's table as one in each organization's database, for the guard of
/// `DatabasePerOrganization` and, with `export`, the organization's export.
fn organization_table(name: &syn::Ident, export: TokenStream2) -> TokenStream2 {
    let model_name = name.to_string();
    quote! {
        ::laravel_organization::__private::inventory::submit! {
            ::laravel_organization::__private::OrganizationTable {
                model: #model_name,
                table: <#name as ::laravel::model::Model>::META.table,
                export: #export,
            }
        }
    }
}

fn expand(args: TokenStream, item: ItemStruct, level: Level) -> TokenStream {
    let args = TokenStream2::from(args);
    // `central`, which only laravel-organization's own `Project` takes, keeps the model on the
    // application's connection when an organization has a database of its own, and leaves its
    // trashed rows out of `scoped()`, as soft deletes do...
    let central = args.to_string() == "central";
    let result = if args.is_empty() || central {
        scope(item, level, central)
    } else {
        Err(syn::Error::new_spanned(
            args,
            format!("`#[{}]` takes no arguments", level.attribute()),
        ))
    };
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}

fn scope(mut item: ItemStruct, level: Level, central: bool) -> syn::Result<TokenStream2> {
    let name = item.ident.clone();
    let attribute = level.attribute();
    let column = level.column();

    let Some(model) = item.attrs.iter_mut().find(|attribute| is_model(attribute)) else {
        return Err(syn::Error::new(
            Span::call_site(),
            format!(
                "put `#[{attribute}]` above `#[model]`, so it can give `{name}` the hooks that fill and check `{column}`"
            ),
        ));
    };
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "a scoped model can't be generic",
        ));
    }
    let own_hooks = add_hooks(model)?;

    let field = item
        .fields
        .iter()
        .find(|field| field.ident.as_ref().is_some_and(|ident| ident == column));
    match field {
        None => {
            return Err(syn::Error::new_spanned(
                &item.ident,
                format!(
                    "`#[{attribute}]` needs a `pub {column}: i64` field on `{name}`, the tenant each row belongs to"
                ),
            ));
        }
        Some(field) if !is_i64(&field.ty) => {
            return Err(syn::Error::new_spanned(
                &field.ty,
                format!("`{column}` must be an `i64`: every row belongs to a tenant"),
            ));
        }
        Some(_) => {}
    }

    let column_ident = format_ident!("{column}");
    let variant = match level {
        Level::Organization => quote!(Organization),
        Level::Project => quote!(Project),
    };
    let project = matches!(level, Level::Project)
        .then(|| quote!(impl ::laravel_organization::BelongsToProject for #name {}));
    let hooks = (!own_hooks).then(|| {
        quote! {
            impl ::laravel::model::Hooks for #name {
                async fn creating(draft: &mut ::laravel::model::Draft<Self>) -> ::laravel::Result<()> {
                    ::laravel_organization::hooks::creating(draft)
                }

                async fn updating(&mut self, changes: &::laravel::model::Changes<Self>) -> ::laravel::Result<()> {
                    ::laravel_organization::hooks::updating(self, changes).await
                }

                async fn deleting(&self) -> ::laravel::Result<()> {
                    ::laravel_organization::hooks::deleting(self).await
                }
            }
        }
    });
    let model_name = name.to_string();
    let query = if central {
        quote!(Self::query().connection(::laravel_organization::__private::central_name()))
    } else {
        quote!(Self::query())
    };
    let scoped = central.then(|| {
        quote! {
            fn scoped() -> ::laravel::db::Builder<Self> {
                Self::__query().filter(Self::tenant_scope() & Self::deleted_at.is_null())
            }
        }
    });
    // A scoped model's rows are in each organization's database when it has one...
    let organization_table =
        (!central).then(|| organization_table(&name, quote!(::core::option::Option::None)));

    Ok(quote! {
        #item

        impl ::laravel_organization::BelongsToTenant for #name {
            const __TENANT: ::laravel_organization::__private::TenantColumn<Self> =
                ::laravel_organization::__private::TenantColumn {
                    level: ::laravel_organization::__private::Level::#variant,
                    column: Self::#column_ident,
                };

            fn __query() -> ::laravel::db::Builder<Self> {
                #query
            }

            #scoped
        }

        #project

        #hooks

        #organization_table

        ::laravel_organization::__private::inventory::submit! {
            ::laravel_organization::__private::ScopedTable {
                model: #model_name,
                table: <#name as ::laravel::model::Model>::META.table,
                key: <#name as ::laravel::model::Model>::META.key.name(),
                column: #column,
                level: ::laravel_organization::__private::Level::#variant,
                export: ::laravel_organization::__private::export::<#name>,
                purge: ::laravel_organization::__private::purge::<#name>,
            }
        }
    })
}

/// Whether the attribute is `#[model]` or `#[model(..)]`, by any path.
fn is_model(attribute: &Attribute) -> bool {
    attribute
        .path()
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "model")
}

/// Adds `hooks` to `#[model(..)]`, and returns whether the model already had hooks of its own.
fn add_hooks(model: &mut Attribute) -> syn::Result<bool> {
    let path = model.path().clone();
    match &model.meta {
        Meta::Path(_) => {
            *model = parse_quote!(#[#path(hooks)]);
            Ok(false)
        }
        Meta::List(list) => {
            let own = list.tokens.clone().into_iter().any(
                |token| matches!(&token, proc_macro2::TokenTree::Ident(ident) if ident == "hooks"),
            );
            if !own {
                let tokens = &list.tokens;
                *model = parse_quote!(#[#path(#tokens, hooks)]);
            }
            Ok(own)
        }
        Meta::NameValue(_) => Err(syn::Error::new_spanned(
            model,
            "expected `#[model]` or `#[model(..)]`",
        )),
    }
}

fn is_i64(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.qself.is_none() && path.path.is_ident("i64"))
}
