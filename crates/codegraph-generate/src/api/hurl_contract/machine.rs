//! Machine-owned state contract legs (crewbase#134).
//!
//! An entity whose machine field is in a request DTO answers 422 when a
//! create names a non-initial state or a plain update moves the state
//! (`ddd::machine_field`). These legs pin both refusals with the contract's
//! own create/update bodies, the machine field rewritten to a state the
//! machine is not in.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use super::ContractSection;
use crate::ddd::machine_field::MachineField;

/// The contract's view of one entity's CRUD surface, for the machine legs.
pub(super) struct MachineLegInputs<'a> {
    pub entity_url: &'a str,
    pub capture_ref: &'a str,
    pub create_body: &'a str,
    pub update_body: &'a str,
    pub has_create: bool,
    pub has_update: bool,
}

/// The machine-field refusal legs. Empty for a machine-less entity, for one
/// whose machine field is in neither request DTO, and when no state other
/// than the initial one can be named.
pub(super) async fn machine_sections(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    inputs: &MachineLegInputs<'_>,
) -> Vec<ContractSection> {
    let Some(machine) = MachineField::resolve(db, config, domain, entity_title).await else {
        return Vec::new();
    };
    let Some(other) = other_state(db, config, domain, entity_title, &machine.initial).await else {
        return Vec::new();
    };
    let mut sections = Vec::new();
    if inputs.has_create && machine.create_optional.is_some() {
        let body = with_field(inputs.create_body, &machine.field, &other);
        sections.push(ContractSection {
            body: format!(
                "# CREATE in a non-initial state — 422: the machine owns `{field}` \
                 (crewbase#134)\n\
                 POST {url}\n\
                 Authorization: Bearer {{{{api_key}}}}\n\
                 {body}\n\
                 \n\
                 HTTP 422",
                field = machine.field,
                url = inputs.entity_url,
            ),
        });
    }
    if inputs.has_update && machine.in_update_dto {
        let body = with_field(inputs.update_body, &machine.field, &other);
        sections.push(ContractSection {
            body: format!(
                "# PUT moving the state — 422: only a transition operation moves \
                 `{field}` (crewbase#134)\n\
                 PUT {url}/{capture}\n\
                 Authorization: Bearer {{{{api_key}}}}\n\
                 {body}\n\
                 \n\
                 HTTP 422",
                field = machine.field,
                url = inputs.entity_url,
                capture = inputs.capture_ref,
            ),
        });
    }
    sections
}

/// A wire value of the machine field that is not the initial state: another
/// member of the bound codelist, or (a string field) another state name.
async fn other_state(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    initial: &str,
) -> Option<String> {
    let workflow_field = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(entity_title))
        .and_then(|ec| ec.workflow.as_ref())
        .map(|wf| wf.status_field.clone());
    let surface =
        crate::machines::machine_surface_for_entity(db, entity_title, workflow_field.as_deref())
            .await?;
    match surface.enum_name.as_deref() {
        Some(enum_name) => db
            .get_enum_values(enum_name)
            .await
            .ok()?
            .into_iter()
            .map(|v| v.value)
            .find(|value| value != initial && *value != surface.initial_state),
        None => surface
            .terminal_states
            .into_iter()
            .find(|state| state != initial)
            .or_else(|| Some(format!("Not{initial}"))),
    }
}

/// `body` (a rendered contract JSON object, one `"key": value` per line)
/// with `field` set to the string `value`: the field's line is rewritten,
/// or added when the body does not carry it.
fn with_field(body: &str, field: &str, value: &str) -> String {
    let key = format!("\"{field}\":");
    let line = format!(
        "  \"{field}\": {}",
        serde_json::Value::String(value.to_string())
    );
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    if let Some(existing) = lines.iter_mut().find(|l| l.trim_start().starts_with(&key)) {
        let trailing_comma = existing.trim_end().ends_with(',');
        *existing = if trailing_comma {
            format!("{line},")
        } else {
            line
        };
        return lines.join("\n");
    }
    match body.trim() {
        "{}" | "" => format!("{{\n{line}\n}}"),
        _ => {
            // Insert as the first member: every later line keeps its own
            // separator.
            let open = lines.iter().position(|l| l.trim() == "{").unwrap_or(0);
            lines.insert(open + 1, format!("{line},"));
            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::with_field;

    #[test]
    fn rewrites_the_field_line_in_place() {
        let body = "{\n  \"name\": \"contract-x\",\n  \"status\": \"Open\"\n}";
        assert_eq!(
            with_field(body, "status", "Approved"),
            "{\n  \"name\": \"contract-x\",\n  \"status\": \"Approved\"\n}"
        );
    }

    #[test]
    fn keeps_a_trailing_comma() {
        let body = "{\n  \"status\": \"Open\",\n  \"name\": \"x\"\n}";
        assert_eq!(
            with_field(body, "status", "Approved"),
            "{\n  \"status\": \"Approved\",\n  \"name\": \"x\"\n}"
        );
    }

    #[test]
    fn adds_a_missing_field() {
        assert_eq!(
            with_field("{}", "status", "Approved"),
            "{\n  \"status\": \"Approved\"\n}"
        );
        assert_eq!(
            with_field("{\n  \"name\": \"x\"\n}", "status", "Approved"),
            "{\n  \"status\": \"Approved\",\n  \"name\": \"x\"\n}"
        );
    }

    #[test]
    fn does_not_match_a_field_sharing_a_prefix() {
        let body = "{\n  \"status_note\": \"n\",\n  \"status\": \"Open\"\n}";
        assert_eq!(
            with_field(body, "status", "Approved"),
            "{\n  \"status_note\": \"n\",\n  \"status\": \"Approved\"\n}"
        );
    }
}
