//! The `.ddd` lifecycle's contract legs (issue #1049).
//!
//! * **Visibility** — under `IncludeByDefault` a default read serves a
//!   deleted row, and under `ExplicitOnly` a read without
//!   `?include_deleted=` answers 400. The contract's item and list reads
//!   therefore state `include_deleted=false` for those entities
//!   ([`LifecycleContract::read_query`]), which needs no gate and hides
//!   deleted rows on every visibility.
//! * **Restore/purge** — after the contract's DELETE the row is
//!   soft-deleted: restore it (204), read it back (200), restore it again
//!   (409, live); purge a live row (409), delete it again, purge it (204),
//!   purge it again (404). A Status marker's restore posts the create
//!   body's own value of the marker field (never the deleted literal).
//!   When the contract's API key cannot hold the capability (`api_key_mode
//!   = "agent"` without an agent grant) the leg pins the 403 instead.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::DddDeletedVisibility;

use super::ContractSection;
use crate::ProjectConfig;
use crate::error::Result;
use crate::lifecycle_ops::{CapabilityHolders, capability_holders, lifecycle_ops};

/// The lifecycle facts the entity contract renders.
#[derive(Default)]
pub(super) struct LifecycleContract {
    /// `?include_deleted=false` under a non-default visibility, else empty.
    pub read_query: String,
    /// The restore/purge legs (rendered after the contract's DELETE).
    pub sections: Vec<ContractSection>,
}

/// The inputs of [`lifecycle_contract`].
pub(super) struct LifecycleContractInputs<'a> {
    pub domain: &'a str,
    pub title: &'a str,
    pub entity_url: &'a str,
    pub capture_ref: &'a str,
    pub create_body: &'a str,
    /// The contract DELETEs its row (the restore/purge legs follow it).
    pub has_delete: bool,
    /// The entity is not nested (the lifecycle routes mount on roots only).
    pub is_root: bool,
}

pub(super) async fn lifecycle_contract(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    inputs: &LifecycleContractInputs<'_>,
) -> Result<LifecycleContract> {
    let lifecycle =
        crate::lifecycle::EntityLifecycle::resolve(db, config, inputs.domain, inputs.title).await?;
    let Some(marker) = lifecycle.soft_delete.as_ref() else {
        return Ok(LifecycleContract::default());
    };
    let read_query = if lifecycle.visibility == DddDeletedVisibility::ExcludeByDefault {
        String::new()
    } else {
        "?include_deleted=false".to_string()
    };
    let ops = lifecycle_ops(db, config, inputs.domain, inputs.title).await?;
    let mut sections = Vec::new();
    if inputs.has_delete && inputs.is_root && !ops.is_empty() {
        let item = format!("{}/{}", inputs.entity_url, inputs.capture_ref);
        if let Some(name) = ops.restore.clone() {
            let holders = capability_holders(db, config, project, name).await?;
            let body = match marker.deleted_literal() {
                Some(literal) => {
                    let wire = wire_key(&marker.column, project);
                    restore_value(inputs.create_body, &wire, literal)
                        .map(|value| Some(format!("{{\"{wire}\": {value}}}")))
                        .ok_or(wire)
                }
                None => Ok(None),
            };
            sections.push(ContractSection {
                body: restore_leg(&item, &read_query, &holders, body),
            });
        }
        if let Some(name) = ops.purge {
            let holders = capability_holders(db, config, project, name).await?;
            sections.push(ContractSection {
                body: purge_leg(&item, ops.restore.is_some(), &holders),
            });
        }
    }
    Ok(LifecycleContract {
        read_query,
        sections,
    })
}

/// Whether the contract's API key passes the capability gate.
fn key_holds(holders: &CapabilityHolders) -> bool {
    holders.key_bypass || holders.holder_roles.iter().any(|role| role == "api_key")
}

fn denied(item: &str, verb: &str, method: &str, holders: &CapabilityHolders) -> String {
    format!(
        "# {verb} — the contract's API key does not hold `{cap}`: 403.\n\
         {method} {item}/{verb}\n\
         Authorization: Bearer {{{{api_key}}}}\n\n\
         HTTP 403",
        cap = holders.name
    )
}

fn restore_leg(
    item: &str,
    read_query: &str,
    holders: &CapabilityHolders,
    body: std::result::Result<Option<String>, String>,
) -> String {
    if !key_holds(holders) {
        return denied(item, "restore", "POST", holders);
    }
    let body = match body {
        Ok(body) => body.map(|b| format!("{b}\n")).unwrap_or_default(),
        Err(wire) => {
            return format!(
                "# restore — no leg: the create body carries no `{wire}` value other than\n\
                 # the deleted literal to restore the row to."
            );
        }
    };
    format!(
        "# restore — the deleted row returns (issue #1049), then a live row refuses.\n\
         POST {item}/restore\n\
         Authorization: Bearer {{{{api_key}}}}\n\
         {body}\n\
         HTTP 204\n\n\
         GET {item}{read_query}\n\
         Authorization: Bearer {{{{api_key}}}}\n\n\
         HTTP 200\n\n\
         POST {item}/restore\n\
         Authorization: Bearer {{{{api_key}}}}\n\
         {body}\n\
         HTTP 409"
    )
}

fn purge_leg(item: &str, restored: bool, holders: &CapabilityHolders) -> String {
    if !key_holds(holders) {
        return denied(item, "purge", "DELETE", holders);
    }
    // After a restore the row is live: purging it is refused, then the
    // ordinary delete soft-deletes it again.
    let relive = if restored {
        format!(
            "DELETE {item}/purge\n\
             Authorization: Bearer {{{{api_key}}}}\n\n\
             HTTP 409\n\n\
             DELETE {item}\n\
             Authorization: Bearer {{{{api_key}}}}\n\n\
             HTTP 204\n\n"
        )
    } else {
        String::new()
    };
    format!(
        "# purge — the soft-deleted row is removed for good (issue #1049).\n\
         {relive}DELETE {item}/purge\n\
         Authorization: Bearer {{{{api_key}}}}\n\n\
         HTTP 204\n\n\
         DELETE {item}/purge\n\
         Authorization: Bearer {{{{api_key}}}}\n\n\
         HTTP 404"
    )
}

/// The create body's JSON value of `wire`, unless it is the deleted literal.
fn restore_value(create_body: &str, wire: &str, deleted: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(create_body).ok()?;
    let value = body.get(wire)?;
    (value.as_str() != Some(deleted)).then(|| value.to_string())
}

/// The DTO serde key of a column under the project's key casing.
fn wire_key(column: &str, project: &ProjectConfig) -> String {
    use heck::ToLowerCamelCase;
    let field = codegraph_naming::to_snake_case(column);
    match project.codegen.dto_key_casing {
        crate::project_config::DtoKeyCasing::Snake => field,
        crate::project_config::DtoKeyCasing::Camel => field.to_lower_camel_case(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holders(key_bypass: bool, roles: &[&str]) -> CapabilityHolders {
        CapabilityHolders {
            name: "RestoreOrder".into(),
            holder_roles: roles.iter().map(|r| r.to_string()).collect(),
            key_bypass,
        }
    }

    #[test]
    fn restore_and_purge_legs_follow_the_row_state() {
        let leg = restore_leg("{{base}}/order/{{id}}", "", &holders(true, &[]), Ok(None));
        assert!(leg.contains("POST {{base}}/order/{{id}}/restore"));
        assert!(leg.contains("HTTP 204"));
        assert!(leg.ends_with("HTTP 409"));
        let purge = purge_leg("{{base}}/order/{{id}}", true, &holders(true, &[]));
        assert_eq!(purge.matches("HTTP 409").count(), 1);
        assert!(purge.ends_with("HTTP 404"));
        // An agent-mode key without the grant pins the 403.
        let denied = purge_leg("x", false, &holders(false, &["owner"]));
        assert!(denied.ends_with("HTTP 403"));
        assert!(key_holds(&holders(false, &["api_key"])));
    }

    #[test]
    fn a_status_restore_posts_the_create_bodys_value() {
        let body = r#"{"invoice_no": "contract", "status": "Active"}"#;
        assert_eq!(
            restore_value(body, "status", "Archived").as_deref(),
            Some("\"Active\"")
        );
        assert_eq!(restore_value(body, "status", "Active"), None);
        let leg = restore_leg(
            "x",
            "?include_deleted=false",
            &holders(true, &[]),
            Err("status".into()),
        );
        assert!(leg.starts_with("# restore — no leg"));
    }
}
