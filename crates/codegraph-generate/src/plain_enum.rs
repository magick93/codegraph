//! Enums with no fields of their own (issue #1138).
//!
//! `enum Gender { Female = 0 Male = 1 }` is a type, not a record. Its values
//! are the generated Rust enum and the seeded `common.gender`, which foreign
//! keys point at. The graph still gives it a schema with a table name, so the
//! generation order lists it and its domain gets a table of its own, holding
//! only the platform columns.
//!
//! That table stays: databases have it. No API is generated over it, and so
//! nothing that calls one (UI pages, CLI commands, gRPC, tests). There is no
//! read route either: the OpenAPI document lists the values wherever the enum
//! is used, and every row of the table is blank.
//!
//! The rule applies whatever the entity's `operations` say. It does not apply
//! to a codelist that carries fields, nor to one of the `common` domain: that
//! domain's table is the seeded one.
//!
//! The pipeline skips the API's entity generators for these titles
//! ([`EntityGeneratorKind::is_api`](crate::traits::EntityGeneratorKind::is_api)).
//! A generator that walks a list of entities for the API's sake filters it
//! with [`with_api`] or [`titles_with_api`].

use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{SchemaNode, inject_codelist_properties};

use crate::error::Result;
use crate::project_config::GenerationEntry;

/// Whether `schema`, generated in `domain`, is an enum with no fields.
pub async fn is_plain_enum(
    db: &dyn GraphQuerier,
    domain: &str,
    schema: &SchemaNode,
) -> Result<bool> {
    if !schema.is_codelist {
        return Ok(false);
    }
    let mut fields = db.get_properties_in_domain(&schema.title, domain).await?;
    inject_codelist_properties(&mut fields, schema.is_codelist, domain);
    Ok(fields.is_empty())
}

async fn has_api(db: &dyn GraphQuerier, domain: &str, title: &str) -> Result<bool> {
    Ok(match db.get_schema_in_domain(title, domain).await? {
        Some(schema) => !is_plain_enum(db, domain, &schema).await?,
        None => true,
    })
}

/// The entries an API is generated for.
pub async fn with_api(
    db: &dyn GraphQuerier,
    entries: &[GenerationEntry],
) -> Result<Vec<GenerationEntry>> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if has_api(db, &entry.domain, &entry.schema_title).await? {
            out.push(entry.clone());
        }
    }
    Ok(out)
}

/// The titles of one domain an API is generated for.
pub async fn titles_with_api(
    db: &dyn GraphQuerier,
    domain: &str,
    titles: &[String],
) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(titles.len());
    for title in titles {
        if has_api(db, domain, title).await? {
            out.push(title.clone());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::mock::MockEngine;

    #[tokio::test]
    async fn only_a_codelist_without_fields_outside_common_is_a_plain_enum() {
        let codelist = |title: &str, domain: &str| {
            let mut schema = crate::ifml::api_paths::tests::schema(title, domain, false);
            schema.is_codelist = true;
            schema
        };
        let mut fields = Vec::new();
        inject_codelist_properties(&mut fields, true, "common");
        let db = MockEngine::builder()
            .with_schema(codelist("Gender", "people"))
            .with_schema(codelist("Grade", "people"))
            .with_properties("Grade", vec![fields.swap_remove(0)])
            .with_schema(codelist("Colour", "common"))
            .with_schema(crate::ifml::api_paths::tests::schema(
                "Address", "people", false,
            ))
            .build();
        for (title, domain, plain) in [
            ("Gender", "people", true),
            // It carries a field of its own.
            ("Grade", "people", false),
            // Its table is the seeded one.
            ("Colour", "common", false),
            // Not an enum: a contained class that happens to be empty.
            ("Address", "people", false),
        ] {
            let schema = db.get_schema_in_domain(title, domain).await.unwrap();
            let found = is_plain_enum(&db, domain, &schema.unwrap()).await.unwrap();
            assert_eq!(found, plain, "{title}");
        }
        let titles = ["Gender", "Grade"].map(str::to_string);
        assert_eq!(
            titles_with_api(&db, "people", &titles).await.unwrap(),
            ["Grade"]
        );
    }
}
