//! The machine-owned state field (crewbase#134).
//!
//! An entity whose `.ddd` design carries a `machine` keeps the machine's
//! status field in its plain CRUD request DTOs: the service-op transition
//! arms patch it through the update command, so the field cannot simply
//! leave the Update DTO. That leaves two client-reachable writes that
//! bypass every transition, its `when` guard and its capability:
//!
//! - a **create** naming a non-initial state (`POST` a Timecard straight
//!   into `Approved`);
//! - a plain **update** (`PUT`) naming a different state.
//!
//! This module closes both at the server:
//!
//! - the create command accepts only the machine's declared initial state.
//!   An optional field the client leaves out is filled with it, and any
//!   other value is refused with 422 before the transaction opens. The
//!   command is the one write path the CRUD create, the bulk create and the
//!   create-shaped service ops all share.
//! - the CRUD update handler accepts the field only when it repeats the
//!   record's current state (a form that resends the whole record), and
//!   refuses any move with 422. Transition ops reach the command directly,
//!   so they are unaffected: the machine kernel decides those moves.
//!
//! An entity whose status field is already excluded from a DTO (the
//! `domains.toml` workflow `status_field`, or a configured immutable field
//! on update) carries no guard for that DTO: the field is not there to
//! write.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use crate::ddd::dto::build_dto_context;

/// The machine field of one entity, as its request DTOs expose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineField {
    /// The Rust field name in the request and response DTOs.
    pub field: String,
    /// The wire value of the machine's declared initial state.
    pub initial: String,
    /// `Some(optional)` when the Create DTO carries the field: `true` when
    /// it is `Option<…>` there. `None` when the Create DTO excludes it.
    pub create_optional: Option<bool>,
    /// The Update DTO carries the field.
    pub in_update_dto: bool,
}

impl MachineField {
    /// Resolve the machine field of `entity_title`. `None` when the entity
    /// has no machine, the machine's initial state has no wire value, or
    /// the field is in neither request DTO.
    pub async fn resolve(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        domain: &str,
        entity_title: &str,
    ) -> Option<Self> {
        let (field, initial) =
            crate::ddd::boundary_map::machine_initial_wire(db, config, domain, entity_title)
                .await?;
        let ctx = build_dto_context(db, entity_title, domain, config)
            .await
            .ok()?;
        let dto_field = ctx
            .fields
            .iter()
            .find(|f| f.name == field && !f.is_entity_ref && !f.is_array)?;
        let excluded =
            ctx.workflow_excluded_fields.contains(&field) || ctx.derived_fields.contains(&field);
        let create_optional = (!excluded).then_some(!dto_field.is_required);
        let in_update_dto = !excluded && !ctx.immutable_fields.contains(&field);
        if create_optional.is_none() && !in_update_dto {
            return None;
        }
        Some(Self {
            field,
            initial,
            create_optional,
            in_update_dto,
        })
    }

    /// The create command's guard (`create_single_in_tx`, before the
    /// transaction), or `None` when the Create DTO excludes the field.
    /// `domain_error` is the domain's error enum (`TimeError`). The block
    /// rebinds `cmd`, so the parameter needs no `mut`.
    pub fn create_guard(&self, domain_error: &str, entity_name: &str) -> Option<String> {
        let optional = self.create_optional?;
        let field = &self.field;
        let initial = rust_str(&self.initial);
        let refusal = rust_str(&format!(
            "`{field}` is set by the state machine: a new {entity_name} starts in `{initial}`, \
             not {{}}; move it with a transition operation",
            field = brace_escape(field),
            entity_name = brace_escape(entity_name),
            initial = brace_escape(&self.initial),
        ));
        let internal = rust_str(&format!(
            "machine initial state of `{}`: {{}}",
            brace_escape(field)
        ));
        let mut block = format!(
            concat!(
                "        // The machine owns `{field}` (crewbase#134): a new {entity} starts in\n",
                "        // its machine's initial state, and only a transition operation moves it.\n",
                "        let initial_state = serde_json::Value::String({initial}.to_string());\n",
            ),
            field = field,
            entity = entity_name,
            initial = initial,
        );
        let compare = |value_expr: &str, indent: &str| {
            format!(
                concat!(
                    "{i}let requested_state = serde_json::to_value({value})\n",
                    "{i}    .map_err(|e| {err}::InternalError(format!({internal}, e)))?;\n",
                    "{i}if requested_state != initial_state {{\n",
                    "{i}    return Err({err}::Unprocessable(format!({refusal}, requested_state)));\n",
                    "{i}}}\n",
                ),
                i = indent,
                value = value_expr,
                err = domain_error,
                internal = internal,
                refusal = refusal,
            )
        };
        if optional {
            // Only this arm writes the request (it fills the absent state).
            block.push_str("        let mut cmd = cmd;\n");
            block.push_str(&format!("        match &cmd.{field} {{\n"));
            block.push_str("            None => {\n");
            block.push_str(&format!(
                concat!(
                    "                cmd.{field} = Some(serde_json::from_value(initial_state.clone())\n",
                    "                    .map_err(|e| {err}::InternalError(format!({internal}, e)))?);\n",
                ),
                field = field,
                err = domain_error,
                internal = internal,
            ));
            block.push_str("            }\n");
            block.push_str("            Some(requested) => {\n");
            block.push_str(&compare("requested", "                "));
            block.push_str("            }\n");
            block.push_str("        }\n");
        } else {
            block.push_str(&compare(&format!("&cmd.{field}"), "        "));
        }
        Some(block)
    }

    /// The CRUD update handler's guard, placed after request validation,
    /// or `None` when the Update DTO excludes the field. It loads the
    /// record only when the body names the field.
    pub fn update_guard(
        &self,
        domain: &str,
        module_name: &str,
        entity_name: &str,
        is_auditable: bool,
    ) -> Option<String> {
        if !self.in_update_dto {
            return None;
        }
        let field = &self.field;
        let domain_error = format!("{}Error", codegraph_naming::to_pascal_case(domain));
        let audit_arg = if is_auditable { ", false" } else { "" };
        let refusal = rust_str(&format!(
            "`{field}` is set by the state machine: an update cannot move it from {{}} to {{}}; \
             use a transition operation",
            field = brace_escape(field),
        ));
        let field_literal = rust_str(field);
        Some(format!(
            concat!(
                "    // The machine owns `{field}` (crewbase#134): an update may resend the\n",
                "    // record's current state, but only a transition operation moves it.\n",
                "    if let Some(requested_state) = &body.{field} {{\n",
                "        let existing_record = state.{domain}_{module}_queries.find_by_id(id{audit}, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await\n",
                "            .map_err(|e: {err}| {{\n",
                "                AppError::from_domain_error(e.http_status(), e.to_string(), \"Failed to find {entity}\")\n",
                "                    .with_correlation_id(correlation_id)\n",
                "            }})?\n",
                "            .ok_or_else(|| AppError::not_found(format!(\"{entity} {{id}} not found\"))\n",
                "                .with_correlation_id(correlation_id))?;\n",
                "        let requested_state = serde_json::to_value(requested_state)\n",
                "            .map_err(|e| AppError::internal(e.to_string()).with_correlation_id(correlation_id))?;\n",
                "        let current_state = serde_json::to_value(&existing_record.{field})\n",
                "            .map_err(|e| AppError::internal(e.to_string()).with_correlation_id(correlation_id))?;\n",
                "        if requested_state != current_state {{\n",
                "            let message = format!({refusal}, current_state, requested_state);\n",
                "            return Err(AppError::validation(message.clone(), vec![crate::error::FieldError {{\n",
                "                field: {field_literal}.to_string(),\n",
                "                message,\n",
                "            }}])\n",
                "            .with_correlation_id(correlation_id));\n",
                "        }}\n",
                "    }}",
            ),
            field = field,
            domain = domain,
            module = module_name,
            audit = audit_arg,
            err = domain_error,
            entity = entity_name,
            refusal = refusal,
            field_literal = field_literal,
        ))
    }
}

/// A Rust string literal for `value` (quoted and escaped).
fn rust_str(value: &str) -> String {
    format!("{value:?}")
}

/// Escape `{`/`}` so `value` survives as literal text in a `format!` string.
fn brace_escape(value: &str) -> String {
    value.replace('{', "{{").replace('}', "}}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(create_optional: Option<bool>, in_update_dto: bool) -> MachineField {
        MachineField {
            field: "timecard_status".to_string(),
            initial: "Open".to_string(),
            create_optional,
            in_update_dto,
        }
    }

    #[test]
    fn required_create_field_refuses_any_state_but_the_initial() {
        let block = field(Some(false), true)
            .create_guard("TimeError", "Timecard")
            .expect("the Create DTO carries the field");
        assert!(
            block.contains("let initial_state = serde_json::Value::String(\"Open\".to_string());")
        );
        assert!(block.contains("let requested_state = serde_json::to_value(&cmd.timecard_status)"));
        assert!(block.contains("if requested_state != initial_state {"));
        assert!(block.contains("return Err(TimeError::Unprocessable(format!("));
        assert!(block.contains("a new Timecard starts in `Open`, not {}"));
        assert!(
            !block.contains("None =>"),
            "a required field is never filled"
        );
    }

    #[test]
    fn optional_create_field_is_filled_with_the_initial_state() {
        let block = field(Some(true), true)
            .create_guard("TimeError", "Timecard")
            .expect("the Create DTO carries the field");
        assert!(block.contains("match &cmd.timecard_status {"));
        assert!(
            block.contains(
                "cmd.timecard_status = Some(serde_json::from_value(initial_state.clone())"
            )
        );
        assert!(block.contains("let requested_state = serde_json::to_value(requested)"));
    }

    #[test]
    fn no_create_guard_when_the_create_dto_excludes_the_field() {
        assert_eq!(
            field(None, true).create_guard("TimeError", "Timecard"),
            None
        );
    }

    #[test]
    fn update_guard_compares_against_the_loaded_record() {
        let block = field(Some(false), true)
            .update_guard("time", "timecard", "Timecard", true)
            .expect("the Update DTO carries the field");
        assert!(block.contains("if let Some(requested_state) = &body.timecard_status {"));
        assert!(
            block.contains(
                "state.time_timecard_queries.find_by_id(id, false, api_key_info.api_key_id"
            )
        );
        assert!(block.contains(
            "let current_state = serde_json::to_value(&existing_record.timecard_status)"
        ));
        assert!(block.contains("if requested_state != current_state {"));
        assert!(block.contains("AppError::validation(message.clone()"));
        assert!(block.contains("field: \"timecard_status\".to_string(),"));
        assert!(
            !block.ends_with('\n'),
            "the template supplies the line break"
        );
    }

    #[test]
    fn update_guard_omits_the_audit_arg_on_a_non_auditable_entity() {
        let block = field(Some(false), true)
            .update_guard("time", "timecard", "Timecard", false)
            .expect("the Update DTO carries the field");
        assert!(block.contains("find_by_id(id, api_key_info.api_key_id"));
    }

    #[test]
    fn no_update_guard_when_the_update_dto_excludes_the_field() {
        assert_eq!(
            field(Some(false), false).update_guard("time", "timecard", "Timecard", true),
            None
        );
    }

    #[test]
    fn braces_in_names_are_escaped_in_format_strings() {
        let guard = MachineField {
            field: "status".to_string(),
            initial: "a{b}".to_string(),
            create_optional: Some(false),
            in_update_dto: false,
        };
        let block = guard.create_guard("XError", "X").unwrap();
        assert!(block.contains("starts in `a{{b}}`, not {}"), "{block}");
        assert!(block.contains("serde_json::Value::String(\"a{b}\".to_string())"));
    }
}
