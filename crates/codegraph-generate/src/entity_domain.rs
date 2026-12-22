//! The domain an entity title belongs to.
//!
//! A `.ddd` `module` is a grouping inside a design application, not a
//! codegraph domain: `leave.ddd` may declare `module requests` and
//! `module balances` over the classes of the `leave` package. Every plane
//! that needs an entity's domain asks this function, never the module name
//! (crewbase#101: the events producer keyed the `{Entity}Response` lookup on
//! the module and missed every entity whose module was not named after its
//! domain).

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

/// The domain key one entity title belongs to: the schema-declared domain
/// first, then the `domains.toml` `entities` scan (`title`, then
/// `title` + the type suffix).
pub async fn entity_domain(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    entity_title: &str,
) -> Option<String> {
    if let Ok(Some(schema)) = db.get_schema(entity_title).await
        && let Some(domain) = schema.domain
    {
        return Some(domain);
    }
    config
        .domains
        .iter()
        .find(|(_, entry)| {
            entry.entities.iter().any(|title| {
                codegraph_core::class_title::names_title(
                    entity_title,
                    &config.defaults.type_suffix,
                    title,
                )
            })
        })
        .map(|(name, _)| name.clone())
}
