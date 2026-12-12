//! The path generated code uses to name samavaya.

use syn::{Attribute, LitStr, Path, parse_quote};

/// The path to samavaya for a derive that takes no other `#[samavaya(..)]` options:
/// `#[samavaya(crate = "..")]`, or `::samavaya`.
pub(crate) fn crate_path(attrs: &[Attribute]) -> syn::Result<Path> {
    let mut krate: Path = parse_quote!(::samavaya);
    for attr in attrs.iter().filter(|a| a.path().is_ident("samavaya")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse::<LitStr>()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("expected `crate = \"..\"`"))
            }
        })?;
    }
    Ok(krate)
}
