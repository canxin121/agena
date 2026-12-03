//! Plugin `impl`-level configuration parsing.

use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{Expr, ExprLit, Ident, Lit, Meta, Result, Token, Type, parse_quote};

use super::parse_expr_list;
use crate::tool_spec_support::{LocalizedToolDocs, parse_localized_tool_docs};

/// Configuration of a plugin impl.
pub struct PluginImplConfig {
    pub namespace: Option<Expr>,
    pub name: Option<Expr>,
    pub version: Option<Expr>,
    pub display_name: Option<Expr>,
    pub icon: Option<Expr>,
    pub summary: Option<Expr>,
    pub help: Option<Expr>,
    pub translations: Vec<LocalizedToolDocs>,
    pub authors: Option<Expr>,
    pub transports: Option<Expr>,
    pub surface: Option<Expr>,
    pub skills: Option<Expr>,
    /// Data-style command declarations, mirroring `skills = [...]`. The bridge
    /// plugin and the built-in command table declare their catalog as data
    /// rather than through method-level `#[command(...)]`.
    pub commands: Option<Expr>,
    pub activity_kinds: Option<Expr>,
    /// Typed settings are compiled internally to the constrained contract.
    pub settings: Option<Type>,
    pub settings_default: Option<Expr>,
    /// Presentation-only decoration applied after compiling `settings = Type`.
    pub settings_metadata: Option<Expr>,
    pub settings_field: Option<Ident>,
    pub plugin_tags: Vec<Expr>,
    /// Declarative consumer dependencies. Provider exports are generated only
    /// from method-level `#[service]` handlers so manifest and dispatch cannot drift.
    pub service_imports: Vec<Expr>,
    pub export: Option<Ident>,
    pub export_bind: Option<Expr>,
    pub mcp_exposure: Option<Expr>,
}

pub fn parse_plugin_impl_config(attr: proc_macro2::TokenStream) -> Result<PluginImplConfig> {
    let metas = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(attr)?;
    let mut namespace = None;
    let mut name = None;
    let mut version = None;
    let mut display_name = None;
    let mut icon = None;
    let mut summary = None;
    let mut help = None;
    let mut translations = Vec::new();
    let mut authors = None;
    let mut transports = None;
    let mut surface = None;
    let mut skills = None;
    let mut commands = None;
    let mut activity_kinds = None;
    let mut settings = None;
    let mut settings_default = None;
    let mut settings_metadata = None;
    let mut settings_field = None;
    let mut plugin_tags = Vec::new();
    let mut service_imports = Vec::new();
    let mut export = None;
    let mut export_bind = None;
    let mut mcp_exposure = None;
    for meta in metas {
        match meta {
            Meta::NameValue(value) => {
                let Some(ident) = value.path.get_ident() else {
                    return Err(syn::Error::new_spanned(value.path, "expected identifier"));
                };
                match ident.to_string().as_str() {
                    "namespace" => namespace = Some(value.value),
                    "name" => name = Some(value.value),
                    "version" => version = Some(value.value),
                    "display_name" => display_name = Some(value.value),
                    "icon" => icon = Some(value.value),
                    "summary" => summary = Some(value.value),
                    "help" => help = Some(value.value),
                    "authors" => authors = Some(value.value),
                    "transports" => transports = Some(value.value),
                    "surface" => surface = Some(value.value),
                    "skills" => skills = Some(value.value),
                    "activity_kinds" => activity_kinds = Some(value.value),
                    "settings" => {
                        if settings.is_some() {
                            return Err(syn::Error::new_spanned(ident, "duplicate settings type"));
                        }
                        settings = Some(expr_as_type(value.value)?);
                    }
                    "settings_default" => settings_default = Some(value.value),
                    "settings_metadata" => {
                        if settings_metadata.is_some() {
                            return Err(syn::Error::new_spanned(
                                ident,
                                "duplicate settings metadata",
                            ));
                        }
                        settings_metadata = Some(value.value);
                    }
                    "settings_field" => {
                        settings_field = Some(expr_path_ident(value.value, "settings_field")?)
                    }
                    "commands" => commands = Some(value.value),
                    "tags" => {
                        return Err(syn::Error::new_spanned(
                            ident,
                            "plugin-level `tags(...)` is not supported; declare plugin metadata tags with `tags(ToolTag::...)` on the plugin attribute list",
                        ));
                    }
                    "hooks" => {
                        return Err(syn::Error::new_spanned(
                            ident,
                            "plugin-level `hooks = ...` was removed; define hooks with method-level #[hook(...)]",
                        ));
                    }
                    "export" => export = Some(expr_path_ident(value.value, "export")?),
                    "bind" => export_bind = Some(value.value),
                    "mcp_exposure" => {
                        if mcp_exposure.is_some() {
                            return Err(syn::Error::new_spanned(
                                ident,
                                "declare `mcp_exposure = ...` once",
                            ));
                        }
                        mcp_exposure = Some(
                            crate::plugin_tool_config::parse_mcp_exposure(&value.value)?,
                        );
                    }
                    other => {
                        return Err(syn::Error::new_spanned(
                            ident,
                            format!("unsupported plugin argument '{other}'"),
                        ));
                    }
                }
            }
            Meta::List(list) => {
                let Some(ident) = list.path.get_ident() else {
                    return Err(syn::Error::new_spanned(list.path, "expected identifier"));
                };
                match ident.to_string().as_str() {
                    "translations" => {
                        let mut translated = parse_localized_tool_docs(list.tokens)?;
                        for translation in &translated {
                            if translation.before_help.is_some() || translation.after_help.is_some()
                            {
                                return Err(syn::Error::new_spanned(
                                    &translation.locale,
                                    "plugin translations support only `summary` and `help`",
                                ));
                            }
                            if translations.iter().any(|existing: &LocalizedToolDocs| {
                                existing
                                    .locale
                                    .value()
                                    .eq_ignore_ascii_case(&translation.locale.value())
                            }) {
                                return Err(syn::Error::new_spanned(
                                    &translation.locale,
                                    "duplicate translation locale",
                                ));
                            }
                        }
                        translations.append(&mut translated);
                    }
                    "tags" => {
                        plugin_tags.extend(parse_expr_list(list.tokens)?);
                    }
                    "exports" => {
                        return Err(syn::Error::new_spanned(
                            ident,
                            "plugin-level `exports(...)` was removed; define provider methods with method-level `#[service(...)]` or `#[service(Endpoint)]`",
                        ));
                    }
                    "imports" => {
                        service_imports.extend(parse_expr_list(list.tokens)?);
                    }
                    other => {
                        return Err(syn::Error::new_spanned(
                            ident,
                            format!("unsupported plugin list '{other}'"),
                        ));
                    }
                }
            }
            Meta::Path(path) => {
                return Err(syn::Error::new_spanned(
                    path,
                    "unsupported bare plugin argument",
                ));
            }
        }
    }
    for (label, present) in [
        ("namespace", namespace.is_some()),
        ("name", name.is_some()),
        ("version", version.is_some()),
    ] {
        if !present {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                format!("#[agena_plugin(...)] requires `{label} = ...`"),
            ));
        }
    }
    if settings_field.is_some() && settings.is_none() {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[agena_plugin(..., settings_field = field)] requires `settings = Type`",
        ));
    }
    if settings_default.is_some() && settings.is_none() {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "`settings_default = ...` requires `settings = Type`",
        ));
    }
    if settings_metadata.is_some() && settings.is_none() {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "`settings_metadata = ...` requires `settings = Type`",
        ));
    }
    Ok(PluginImplConfig {
        namespace,
        name,
        version,
        display_name,
        icon,
        summary,
        help,
        translations,
        authors,
        transports,
        surface,
        skills,
        commands,
        activity_kinds,
        settings,
        settings_default,
        settings_metadata,
        settings_field,
        plugin_tags,
        mcp_exposure,
        service_imports,
        export,
        export_bind,
    })
}

pub fn parse_type_list(tokens: proc_macro2::TokenStream, label: &str) -> Result<Type> {
    syn::parse2::<Type>(tokens).map_err(|err| {
        syn::Error::new(
            err.span(),
            format!("{label} expects a single type, such as `{label}(Vec<Item>)`"),
        )
    })
}

pub fn plugin_self_type_label(ty: &Type) -> String {
    let raw = match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_else(|| "Plugin".to_string()),
        _ => "Plugin".to_string(),
    };
    sanitize_generated_ident_label(&raw)
}

pub fn sanitize_generated_ident_label(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "Plugin".to_string()
    } else if out.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        format!("_{out}")
    } else {
        out
    }
}

pub fn plugin_id_label(config: &PluginImplConfig) -> String {
    let literal = |expr: &Expr| match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Str(value),
            ..
        }) => Some(value.value()),
        _ => None,
    };
    match (
        config.namespace.as_ref().and_then(literal),
        config.name.as_ref().and_then(literal),
    ) {
        (Some(namespace), Some(name)) => format!("{namespace}.{name}"),
        _ => "plugin".to_string(),
    }
}

pub fn expr_is_ident(expr: &Expr, expected: &str) -> bool {
    let Expr::Path(path) = expr else {
        return false;
    };
    path.path.get_ident().is_some_and(|ident| ident == expected)
}

fn expr_as_type(expr: Expr) -> Result<Type> {
    match expr {
        Expr::Path(path) => {
            let path = path.path;
            Ok(parse_quote!(#path))
        }
        other => Err(syn::Error::new_spanned(
            other,
            "expected a type path, such as `MyType`",
        )),
    }
}

pub fn expr_path_ident(expr: Expr, label: &str) -> Result<Ident> {
    match expr {
        Expr::Path(path) => path.path.get_ident().cloned().ok_or_else(|| {
            syn::Error::new_spanned(path, format!("{label} must be a single identifier"))
        }),
        other => Err(syn::Error::new_spanned(
            other,
            format!("{label} must be a single identifier"),
        )),
    }
}
