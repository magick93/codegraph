# TDD — declared-id payloads bind their column; one datatype, one Rust type (issue #898)

Status: **LANDED** on `claude/optimistic-faraday-sbahdy`.

## 0. The defect, verified

The issue's own three files (`ev.mox`, `ev.evt`, `ev.ddd`, committed as
`crates/codegraph/tests/fixtures/events_producer_declared_id/`) compile
pherolang-clean in project mode, yet the events producer refused BOTH
lifecycle events at this pin:

```text
event `LeaveRequested` (operation `S.create`) payload field `leaveRequestId` is `serde_json::Value` but `LeaveRequestResponse.leave_request_id` is `uuid::Uuid` — v1 does not coerce the value types; align the model
event `AgreementSigned` (operation `S.sign`) payload field `agreementId` is `serde_json::Value` but `EmploymentAgreementResponse.agreement_id` is `uuid::Uuid` — v1 does not coerce the value types; align the model
```

The R9 ("no model source") the issue reports for `leaveRequestId` did NOT
reproduce on that fixture: both pairs refused R7. The two spellings behave
the same; the common cause is the payload TYPE.

### The mechanism

`events/model.rs::map_field` typed an `.evt` field through
`phero_type_to_rust` (primitives + the `Uuid`/`DateTime`/`Decimal`/`Date`
name family) and then against graph SCHEMAS. A `.mox` datatype
(`type Identifier wraps String`) is no schema, so the field fell to
`serde_json::Value`. The mox bridge, meanwhile, forces the sole `id`
feature's column to `UUID` (#522/#821) — so the same datatype lowered to two
Rust types.

The only remaining route to R9 for a bound entity was a failed
`{Entity}Response` surface build, swallowed silently in
`events/producer/collect.rs` — the likely cause of the consumer's R9.

## 1. The fix

- **Ingest records the lowering** (`ingest/evt_ingest.rs::DatatypeLowering`,
  from the event compile's own `domains_model`):
  `EvtEventField.datatype = EvtDatatypeNode { name, format, sole_identity,
  rust_type }`. `sole_identity` uses the bridge's counting rule over
  `ordered_bridge_features`; `sole_identity ⇒ uuid::Uuid`, else the bridge's
  own format mapping (`mox_ingest::datatype_pg_type`, extracted so both
  sides read ONE function).
- **`map_field`** uses it after the phero primitive family (so
  `Uuid`/`Instant`-style stdlib names are unchanged) and before schemas.
- **`GRAPH_FORMAT_VERSION` 19 → 20** (master took 18 → 19 for #875 first): a warm cache would read every field as
  `datatype: None` and keep refusing.
- **Silent R9 cause surfaced**: a failed surface build warns naming the
  entity and the error.
- The planner is unchanged: the record match binds the declared column for
  any spelling; W1 stays the no-column surrogate arm.

## 2. Pins

| Pin | What it proves |
|---|---|
| `events_producer_declared_id_tests::declared_id_payloads_bind_the_identity_column` | the issue fixture plans with zero refusals; both payloads are `uuid::Uuid` and bind `leave_request_id` / `agreement_id` |
| `…::doctor_reports_no_producer_refusal_for_declared_id_payloads` | doctor parity |
| `…::pherolang_bound_emissions_never_refuse_as_no_model_source` | cross-tool parity: every emission the compiler binds (contract present, error-free compile) never refuses R9 |
| `events::producer::tests::declared_entity_id_binds_the_identity_column` / `declared_id_with_a_non_entity_name_binds_the_identity_column` | planner KATs (a)/(b) from the issue |
| `artifact_kit_tests`, `artifact_tests`, in-crate `artifact::kit` | the format bump |

## 3. Teeth

Disabling the datatype branch in `map_field` fails the fixture test with
exactly the two R7 sentences above.
