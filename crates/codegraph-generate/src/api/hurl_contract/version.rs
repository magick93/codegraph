//! Optimistic-locking contract legs (issue #1091).
//!
//! A versioned entity answers its GET/PUT with an `ETag` (the row's
//! `lock_version`) and refuses a PUT whose `If-Match` names a stale version
//! with 412 `PRECONDITION_FAILED`. The legs reuse the contract's own update
//! body, which the roundtrip above already proved lands (they are emitted
//! only when that roundtrip pins 200).

use super::ContractSection;

/// The contract's view of one entity, for the version legs.
pub(super) struct VersionLegInputs<'a> {
    pub entity_url: &'a str,
    pub capture_ref: &'a str,
    pub update_body: &'a str,
    pub read_query: &'a str,
}

/// The `If-Match` legs: a stale version (`"0"` — versions start at 1) is
/// refused 412 and changes nothing; the current `ETag` is accepted and the
/// next `ETag` differs.
pub(super) fn version_sections(inputs: &VersionLegInputs<'_>) -> Vec<ContractSection> {
    let capture = inputs
        .capture_ref
        .trim_start_matches("{{")
        .trim_end_matches("}}");
    let etag = format!("{capture}_etag");
    let url = format!("{}/{}", inputs.entity_url, inputs.capture_ref);
    vec![ContractSection {
        body: format!(
            "# PUT with a stale If-Match — 412: the row is past version 0 (issue #1091)\n\
             PUT {url}\n\
             Authorization: Bearer {{{{api_key}}}}\n\
             If-Match: \"0\"\n\
             {body}\n\
             \n\
             HTTP 412\n\
             [Asserts]\n\
             jsonpath \"$.error.code\" == \"PRECONDITION_FAILED\"\n\
             \n\
             # GET — the row's ETag is its lock_version\n\
             GET {url}{query}\n\
             Authorization: Bearer {{{{api_key}}}}\n\
             \n\
             HTTP 200\n\
             [Captures]\n\
             {etag}: header \"ETag\"\n\
             \n\
             # PUT with the current If-Match — 200, and the version moves on\n\
             PUT {url}\n\
             Authorization: Bearer {{{{api_key}}}}\n\
             If-Match: {{{{{etag}}}}}\n\
             {body}\n\
             \n\
             HTTP 200\n\
             [Asserts]\n\
             header \"ETag\" != \"{{{{{etag}}}}}\"",
            body = inputs.update_body,
            query = inputs.read_query,
        ),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_legs_pin_the_stale_412_and_the_current_200() {
        let sections = version_sections(&VersionLegInputs {
            entity_url: "{{base_url}}/api/v1/notes/note",
            capture_ref: "{{note_id}}",
            update_body: "{\n  \"title\": \"b\"\n}",
            read_query: "",
        });
        let body = &sections[0].body;
        assert!(body.contains("If-Match: \"0\""), "{body}");
        assert!(body.contains("HTTP 412"), "{body}");
        assert!(body.contains("\"PRECONDITION_FAILED\""), "{body}");
        assert!(body.contains("note_id_etag: header \"ETag\""), "{body}");
        assert!(body.contains("If-Match: {{note_id_etag}}"), "{body}");
        assert!(
            body.contains("header \"ETag\" != \"{{note_id_etag}}\""),
            "{body}"
        );
    }
}
