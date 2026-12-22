//! Phase 0 red pin for the `hurl_contract` domain generator (issue #463).
//!
//! Pins — byte for byte — the hurl contract suite every generated app must
//! ship so the ops api suite (`testkit api`) exercises real HTTP contracts
//! with zero hand-written test files:
//!
//! - one per-entity contract file per entity, `20_{domain}_{entity}.hurl`
//!   (a constant prefix — issue #899: never positional) —
//!   LIST envelope, CREATE 201 + id capture, required-FK parents created
//!   first via preceding POSTs with their own captures, GET-by-id field
//!   echo, zero-uuid 404, PUT roundtrip + GET verify, DELETE 204 + GET 404,
//!   `Authorization: Bearer {{api_key}}` on every request;
//! - the four authn/authz files, emitted once per run against the first
//!   tenant-scoped entity: `01_auth.hurl` (missing/garbage key → 401),
//!   `03_scope_denial_403.hurl` (read-only key: read 200, write 403
//!   INSUFFICIENT_SCOPE), `04_cross_tenant_404.hurl` (org-B GET of an
//!   org-A row → 404), and `08_rls_isolation.hurl` (the ops api-suite
//!   stage-8 convention file: org-B list never contains the org-A row).
//!
//! Plus the generator↔harness contract: the ops generator's
//! `codegraph-ops.toml` must carry the `[hurl]` section (dir, skip naming
//! the stage-8 file, org ids, `limited_key = true`) so the harness
//! provisions exactly the keys the generated files reference.
//!
//! Node-free and DB-free: runs the full pipeline over a small mox fixture
//! (2 entities — one FK-linked pair — one codelist field) and byte-compares
//! the emitted files. RED at HEAD: the generator does not exist.
//!
//! ```text
//! cargo test -p codegraph --test hurl_contract_tests
//! ```

use std::fs;
use std::path::{Path, PathBuf};

const INVENTORY_MOX: &str = r#"package inventory

/// Part lifecycle status.
enum PartStatus {
    Active as "Active" = 0
    Retired as "Retired" = 1
}

/// A replaceable part.
class WidgetPartType {
    /// Part label.
    String label
    /// Lifecycle status.
    PartStatus status
}

/// An assembled widget.
class WidgetType {
    /// Widget name.
    String name
    /// The part this widget is built from.
    refers WidgetPartType [1] part
}
"#;

/// A `.ddd` design binding a machine to `WidgetPartType.status` whose
/// initial state (`Retired`) is NOT the codelist's first declared value
/// (`Active`). Issue #752: the create body must seed `Retired`, not
/// `values[0]`.
const INVENTORY_DDD: &str = r#"import "inventory.mox";

application Inventory {
    base inventory

    module inventory {
        entity WidgetPartType scaffold repository WidgetPartRepository {
            findById;
            findAll;
            save;
            delete;
        }

        machine status: PartStatus {
            initial Retired;
            Retired -> Active via Reactivate;
            terminal Active;
        }
    }
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[domains.inventory]
label = "Inventory"
schema_dir = "inventory"
postgres_schema = "inventory"
"#;

struct Fixture {
    root: tempfile::TempDir,
    config: PathBuf,
    mox: PathBuf,
    ddd: Option<PathBuf>,
}

fn write_fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    fs::write(root.path().join("model/inventory.mox"), INVENTORY_MOX).unwrap();
    Fixture {
        config: root.path().join("domains.toml"),
        mox: root.path().join("model/inventory.mox"),
        ddd: None,
        root,
    }
}

/// The same fixture plus a `.ddd` machine whose initial state is not the
/// codelist's first value (issue #752).
fn write_machine_fixture() -> Fixture {
    let mut fixture = write_fixture();
    let ddd = fixture.root.path().join("model/inventory.ddd");
    fs::write(&ddd, INVENTORY_DDD).unwrap();
    fixture.ddd = Some(ddd);
    fixture
}

fn run_args<'a>(fixture: &'a Fixture, output: &'a Path) -> codegraph::driver::RunArgs<'a> {
    codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: fixture.ddd.as_slice(),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // The workspace profiles.toml: pins that `hurl_contract` is ON in
            // the default profile (the "default/fullstack ON" decision), not
            // merely registered.
            profiles_config_path: Some(PathBuf::from("../../profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    }
}

/// Generate the fixture and return the emitted hurl directory.
async fn generate_fixture() -> (Fixture, PathBuf) {
    let fixture = write_fixture();
    let output = fixture.root.path().join("generated");
    codegraph::driver::run(run_args(&fixture, &output))
        .await
        .expect("pipeline run must succeed");
    (fixture, output.join("hurl"))
}

/// The exact hurl file set and bodies the generator must emit.
///
/// Titles sort `WidgetPartType` < `WidgetType`, so the first entity — and
/// therefore the authn/authz suite's routes — is `widget_part`. Entity
/// contract files carry the constant `20_` prefix; slots 01/03/04/08 are the fixed
/// authn/authz convention (08 = the ops api-suite stage-8 file, named in
/// `[hurl].skip` so the main loop never runs it).
#[expect(clippy::too_many_lines, reason = "a fixture written out as data")]
fn expected_hurl_files() -> Vec<(&'static str, String)> {
    let widget_part: String =
        r#"# hurl_contract: inventory.widget_part — API contract (generated; do not edit).
# Regenerate with the codegraph pipeline. Vars: base_url, api_key.

# LIST — envelope shape
GET {{base_url}}/api/v1/inventory/widget-part?page=0&page_size=10
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data" exists
jsonpath "$.meta" exists

# CREATE — 201, capture the id
POST {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer {{api_key}}
{
  "label": "contract-widget_part",
  "status": "Active"
}

HTTP 201
[Captures]
widget_part_id: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.id" exists

# GET by id — field echo
GET {{base_url}}/api/v1/inventory/widget-part/{{widget_part_id}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.label" == "contract-widget_part"
jsonpath "$.data.status" == "Active"

# GET zero-uuid — 404
GET {{base_url}}/api/v1/inventory/widget-part/00000000-0000-0000-0000-000000000000
Authorization: Bearer {{api_key}}

HTTP 404

# ?include_deleted=true — the soft-delete read toggle (issue #792). The role
# gate: JWT callers need a `manager`-or-better role; API-key sessions pass
# (their scopes enforce at the DB tier).
POST {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer {{api_key}}
{
  "label": "contract-widget_part",
  "status": "Active"
}

HTTP 201
[Captures]
widget_part_deleted_id: jsonpath "$.data.id"

DELETE {{base_url}}/api/v1/inventory/widget-part/{{widget_part_deleted_id}}
Authorization: Bearer {{api_key}}

HTTP 204

GET {{base_url}}/api/v1/inventory/widget-part/{{widget_part_deleted_id}}?include_deleted=true
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.id" == "{{widget_part_deleted_id}}"

GET {{base_url}}/api/v1/inventory/widget-part/{{widget_part_deleted_id}}
Authorization: Bearer {{api_key}}

HTTP 404

# PUT roundtrip
PUT {{base_url}}/api/v1/inventory/widget-part/{{widget_part_id}}
Authorization: Bearer {{api_key}}
{
  "label": "contract-widget_part-v2",
  "status": "Retired"
}

HTTP 200

# GET — the update landed
GET {{base_url}}/api/v1/inventory/widget-part/{{widget_part_id}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.label" == "contract-widget_part-v2"
jsonpath "$.data.status" == "Retired"

# DELETE — 204
DELETE {{base_url}}/api/v1/inventory/widget-part/{{widget_part_id}}
Authorization: Bearer {{api_key}}

HTTP 204

# GET — gone
GET {{base_url}}/api/v1/inventory/widget-part/{{widget_part_id}}
Authorization: Bearer {{api_key}}

HTTP 404
"#
        .to_string();

    let widget: String =
        r#"# hurl_contract: inventory.widget — API contract (generated; do not edit).
# Regenerate with the codegraph pipeline. Vars: base_url, api_key.

# LIST — envelope shape
GET {{base_url}}/api/v1/inventory/widget?page=0&page_size=10
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data" exists
jsonpath "$.meta" exists

# Required FK parent widget_part — created first, id captured
POST {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer {{api_key}}
{
  "label": "contract-widget_part",
  "status": "Active"
}

HTTP 201
[Captures]
parent_part_id: jsonpath "$.data.id"

# CREATE — 201, capture the id
POST {{base_url}}/api/v1/inventory/widget
Authorization: Bearer {{api_key}}
{
  "name": "contract-widget",
  "part_id": "{{parent_part_id}}"
}

HTTP 201
[Captures]
widget_id: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.id" exists

# GET by id — field echo
GET {{base_url}}/api/v1/inventory/widget/{{widget_id}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.name" == "contract-widget"
jsonpath "$.data.part_id" == "{{parent_part_id}}"

# GET zero-uuid — 404
GET {{base_url}}/api/v1/inventory/widget/00000000-0000-0000-0000-000000000000
Authorization: Bearer {{api_key}}

HTTP 404

# ?include_deleted=true — the soft-delete read toggle (issue #792). The role
# gate: JWT callers need a `manager`-or-better role; API-key sessions pass
# (their scopes enforce at the DB tier).
POST {{base_url}}/api/v1/inventory/widget
Authorization: Bearer {{api_key}}
{
  "name": "contract-widget",
  "part_id": "{{parent_part_id}}"
}

HTTP 201
[Captures]
widget_deleted_id: jsonpath "$.data.id"

DELETE {{base_url}}/api/v1/inventory/widget/{{widget_deleted_id}}
Authorization: Bearer {{api_key}}

HTTP 204

GET {{base_url}}/api/v1/inventory/widget/{{widget_deleted_id}}?include_deleted=true
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.id" == "{{widget_deleted_id}}"

GET {{base_url}}/api/v1/inventory/widget/{{widget_deleted_id}}
Authorization: Bearer {{api_key}}

HTTP 404

# PUT roundtrip
PUT {{base_url}}/api/v1/inventory/widget/{{widget_id}}
Authorization: Bearer {{api_key}}
{
  "name": "contract-widget-v2",
  "part_id": "{{parent_part_id}}"
}

HTTP 200

# GET — the update landed
GET {{base_url}}/api/v1/inventory/widget/{{widget_id}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.name" == "contract-widget-v2"
jsonpath "$.data.part_id" == "{{parent_part_id}}"

# DELETE — 204
DELETE {{base_url}}/api/v1/inventory/widget/{{widget_id}}
Authorization: Bearer {{api_key}}

HTTP 204

# GET — gone
GET {{base_url}}/api/v1/inventory/widget/{{widget_id}}
Authorization: Bearer {{api_key}}

HTTP 404
"#
        .to_string();

    let auth: String = r#"# hurl_contract: authn — missing and garbage API keys are rejected (401).
# Generated once per run against the first tenant-scoped entity.

GET {{base_url}}/api/v1/inventory/widget-part

HTTP 401
[Asserts]
jsonpath "$.error.code" == "UNAUTHORIZED"

GET {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer not-a-real-key

HTTP 401
[Asserts]
jsonpath "$.error.code" == "UNAUTHORIZED"
"#
    .to_string();

    let scope_denial: String =
        r#"# hurl_contract: authz scope — the read-only key (api_key_limited) may read
# but every write is denied with 403 INSUFFICIENT_SCOPE. Generated once per
# run against the first tenant-scoped entity.

GET {{base_url}}/api/v1/inventory/widget-part?page=0&page_size=10
Authorization: Bearer {{api_key_limited}}

HTTP 200

POST {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer {{api_key_limited}}
{
  "label": "scope-denial-widget_part",
  "status": "Active"
}

HTTP 403
[Asserts]
jsonpath "$.error.code" == "FORBIDDEN"
jsonpath "$.error.message" contains "INSUFFICIENT_SCOPE"
"#
        .to_string();

    let cross_tenant: String =
        r#"# hurl_contract: tenant isolation — a cross-tenant read is a silent RLS
# filter (404), never a 403. Generated once per run against the first
# tenant-scoped entity.

POST {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer {{api_key_a}}
{
  "label": "org-a-widget_part",
  "status": "Active"
}

HTTP 201
[Captures]
cross_tenant_widget_part_id: jsonpath "$.data.id"

GET {{base_url}}/api/v1/inventory/widget-part/{{cross_tenant_widget_part_id}}
Authorization: Bearer {{api_key_b}}

HTTP 404
"#
        .to_string();

    let rls_isolation: String =
        r#"# hurl_contract: RLS isolation — ops api-suite stage 8 convention file.
# Runs with api_key_a / api_key_b only; the manifest [hurl].skip list keeps
# it out of the main hurl loop.

POST {{base_url}}/api/v1/inventory/widget-part
Authorization: Bearer {{api_key_a}}
{
  "label": "rls-isolation-widget_part",
  "status": "Active"
}

HTTP 201
[Captures]
rls_widget_part_id: jsonpath "$.data.id"

GET {{base_url}}/api/v1/inventory/widget-part?page=0&page_size=100
Authorization: Bearer {{api_key_b}}

HTTP 200
[Asserts]
jsonpath "$.data[*].id" not contains "{{rls_widget_part_id}}"

GET {{base_url}}/api/v1/inventory/widget-part/{{rls_widget_part_id}}
Authorization: Bearer {{api_key_a}}

HTTP 200
"#
        .to_string();

    let api_keys: String =
        r#"# hurl_contract: identity + API-key administration (issue #993). The run's
# wildcard key reads its own identity, mints a narrow key, the narrow key is
# refused a broader one (403) but mints within its scopes, and a revoked key
# answers 401. The active-organization selector (issue #1092) and the
# memberships list ride the same file. Generated once per run.

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.auth_mode" == "api_key"
jsonpath "$.data.organization_id" exists
jsonpath "$.data.api_key.prefix" exists
[Captures]
own_organization_id: jsonpath "$.data.organization_id"

# The active-organization selector (issue #1092): a key may name its own
# organization, a header naming another is refused 403 (never honoured),
# and a header that is not a UUID is a 400.
GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{api_key}}
X-Organization-Id: {{own_organization_id}}

HTTP 200
[Asserts]
jsonpath "$.data.organization_id" == "{{own_organization_id}}"

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{api_key}}
X-Organization-Id: 00000000-0000-0000-0000-000000000000

HTTP 403
[Asserts]
jsonpath "$.error.code" == "FORBIDDEN"

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{api_key}}
X-Organization-Id: not-a-uuid

HTTP 400
[Asserts]
jsonpath "$.error.code" == "BAD_REQUEST"

GET {{base_url}}/api/v1/auth/memberships
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data" isCollection

GET {{base_url}}/api/v1/api-keys
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data" isCollection
jsonpath "$.data[0].key_prefix" exists
jsonpath "$.data[0].key_hash" not exists
jsonpath "$.data[0].key" not exists

POST {{base_url}}/api/v1/api-keys
Authorization: Bearer {{api_key}}
{"name": "hurl-contract-narrow", "scopes": ["platform.api_keys.*"]}

HTTP 201
[Captures]
narrow_key: jsonpath "$.data.key"
narrow_key_id: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.key" startsWith "sk_"

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{narrow_key}}

HTTP 200
[Asserts]
jsonpath "$.data.api_key.id" == "{{narrow_key_id}}"

POST {{base_url}}/api/v1/api-keys
Authorization: Bearer {{narrow_key}}
{"name": "hurl-contract-broader", "scopes": ["*"]}

HTTP 403
[Asserts]
jsonpath "$.error.code" == "FORBIDDEN"
jsonpath "$.error.message" contains "INSUFFICIENT_SCOPE"

POST {{base_url}}/api/v1/api-keys
Authorization: Bearer {{narrow_key}}
{"name": "hurl-contract-subset", "scopes": ["platform.api_keys.read"]}

HTTP 201
[Captures]
subset_key_id: jsonpath "$.data.id"

DELETE {{base_url}}/api/v1/api-keys/{{narrow_key_id}}
Authorization: Bearer {{api_key}}

HTTP 204

GET {{base_url}}/api/v1/auth/whoami
Authorization: Bearer {{narrow_key}}

HTTP 401

DELETE {{base_url}}/api/v1/api-keys/{{subset_key_id}}
Authorization: Bearer {{api_key}}

HTTP 204

DELETE {{base_url}}/api/v1/api-keys/00000000-0000-0000-0000-000000000000
Authorization: Bearer {{api_key}}

HTTP 404
"#
        .to_string();

    vec![
        ("01_auth.hurl", auth),
        ("03_scope_denial_403.hurl", scope_denial),
        ("04_cross_tenant_404.hurl", cross_tenant),
        ("05_api_keys.hurl", api_keys),
        // Issue #1080: the webhook administration contract.
        (
            "06_webhooks.hurl",
            include_str!("fixtures/hurl_contract/06_webhooks.hurl").to_string(),
        ),
        ("08_rls_isolation.hurl", rls_isolation),
        ("20_inventory_widget.hurl", widget),
        ("20_inventory_widget_part.hurl", widget_part),
    ]
}

/// The core red pin: the pipeline emits exactly the expected hurl file set,
/// byte for byte.
#[tokio::test]
async fn hurl_contract_generator_emits_the_full_contract_suite() {
    let (_fixture, hurl_dir) = generate_fixture().await;

    let mut actual: Vec<String> = fs::read_dir(&hurl_dir)
        .unwrap_or_else(|e| panic!("hurl dir must exist at {}: {e}", hurl_dir.display()))
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "hurl"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    actual.sort();

    let expected_names: Vec<&str> = expected_hurl_files().iter().map(|(n, _)| *n).collect();
    assert_eq!(
        actual, expected_names,
        "the emitted hurl file set must match the contract exactly"
    );

    for (name, expected) in expected_hurl_files() {
        let actual =
            fs::read_to_string(hurl_dir.join(name)).unwrap_or_else(|e| panic!("read {name}: {e}"));
        if std::env::var_os("HURL_CONTRACT_BLESS").is_some() && name == "06_webhooks.hurl" {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/hurl_contract")
                .join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &actual).unwrap();
            continue;
        }
        assert_eq!(actual, expected, "byte mismatch in {name}");
    }
}

/// The generator↔harness contract: the ops generator's emitted
/// `codegraph-ops.toml` must parse with a `[hurl]` section aligned with the
/// generated files — dir, the stage-8 skip, org ids, and limited-key
/// provisioning (the `{{api_key_limited}}` the 03 file asserts with).
#[tokio::test]
async fn ops_manifest_carries_the_generated_hurl_section() {
    let (fixture, _) = generate_fixture().await;
    let manifest = fixture
        .root
        .path()
        .join("generated")
        .join("codegraph-ops.toml");

    let config = codegraph_ops::OpsConfig::load(&manifest)
        .unwrap_or_else(|e| panic!("emitted manifest must parse: {e}"));
    let hurl = config
        .manifest
        .hurl
        .as_ref()
        .expect("emitted manifest must carry the [hurl] section");

    assert_eq!(hurl.dir, PathBuf::from("hurl"));
    assert_eq!(
        hurl.skip,
        vec!["08_rls_isolation.hurl".to_string()],
        "the stage-8 convention file must be skipped in the main hurl loop"
    );
    assert!(
        hurl.limited_key,
        "limited-key provisioning must be on: 03_scope_denial_403.hurl asserts with \
         {{{{api_key_limited}}}}"
    );
    assert_eq!(
        hurl.org_id_a.as_deref(),
        Some("00000000-0000-0000-0000-000000000001")
    );
    assert_eq!(
        hurl.org_id_b.as_deref(),
        Some("00000000-0000-0000-0000-000000000002")
    );
}

/// Issue #752: a machine whose declared initial is not the codelist's first
/// value seeds the CREATE body (and the PUT) with the DECLARED initial. The
/// action simulation (`state_aware_legs`) starts from the same graph value,
/// so the two now agree.
#[tokio::test]
async fn machine_initial_seeds_the_create_body_not_the_first_enum_value() {
    let fixture = write_machine_fixture();
    let output = fixture.root.path().join("generated");
    codegraph::driver::run(run_args(&fixture, &output))
        .await
        .expect("pipeline run with a .ddd machine must succeed");
    let hurl_dir = output.join("hurl");
    let entries: Vec<String> = fs::read_dir(&hurl_dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let widget_part = entries
        .iter()
        .find(|n| n.ends_with("_widget_part.hurl"))
        .unwrap_or_else(|| panic!("expected a widget_part contract, got {entries:?}"));
    let body = fs::read_to_string(hurl_dir.join(widget_part)).unwrap();

    assert!(
        body.contains(r#""status": "Retired""#),
        "the create body must seed the machine's declared initial (Retired), \
         not the codelist's first value (Active):\n{body}"
    );
    assert!(
        body.contains(r#"jsonpath "$.data.status" == "Retired""#),
        "the echo must assert the declared initial:\n{body}"
    );
    // The 201 create is the section up to its `HTTP 201`; the machine
    // refusal legs below (crewbase#134) name `Active` on purpose.
    let create_201 = body
        .split("# CREATE — 201")
        .nth(1)
        .and_then(|rest| rest.split("HTTP 201").next())
        .unwrap_or_else(|| panic!("expected a 201 create section:\n{body}"));
    assert!(
        !create_201.contains(r#""status": "Active""#),
        "the codelist's first value must not be seeded:\n{body}"
    );
}

/// crewbase#134: the machine owns its status field. The contract pins both
/// client writes that would bypass a transition: a create in a non-initial
/// state and a plain PUT moving the state, each 422.
#[tokio::test]
async fn machine_field_writes_outside_a_transition_are_refused() {
    let fixture = write_machine_fixture();
    let output = fixture.root.path().join("generated");
    codegraph::driver::run(run_args(&fixture, &output))
        .await
        .expect("pipeline run with a .ddd machine must succeed");
    let hurl_dir = output.join("hurl");
    let widget_part = fs::read_dir(&hurl_dir)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .find(|n| n.ends_with("_widget_part.hurl"))
        .expect("expected a widget_part contract");
    let body = fs::read_to_string(hurl_dir.join(widget_part)).unwrap();

    let create_leg = body
        .split("# CREATE in a non-initial state — 422")
        .nth(1)
        .and_then(|rest| rest.split("\n# ").next())
        .unwrap_or_else(|| panic!("expected the non-initial create leg:\n{body}"));
    assert!(create_leg.contains("POST {{base_url}}/api/v1/inventory/widget-part\n"));
    assert!(create_leg.contains(r#""status": "Active""#), "{create_leg}");
    assert!(create_leg.contains("HTTP 422"), "{create_leg}");

    let put_leg = body
        .split("# PUT moving the state — 422")
        .nth(1)
        .and_then(|rest| rest.split("\n# ").next())
        .unwrap_or_else(|| panic!("expected the state-moving PUT leg:\n{body}"));
    assert!(put_leg.contains("PUT {{base_url}}/api/v1/inventory/widget-part/{{widget_part_id}}"));
    assert!(put_leg.contains(r#""status": "Active""#), "{put_leg}");
    assert!(put_leg.contains("HTTP 422"), "{put_leg}");

    // Both refusals run before the DELETE, while the row is in its initial
    // state.
    let delete_at = body.find("# DELETE — 204").expect("a delete leg");
    assert!(body.find("# PUT moving the state").unwrap() < delete_at);

    // The generated server enforces what the contract pins.
    let handler = fs::read_to_string(
        output
            .join("src")
            .join("api")
            .join("inventory")
            .join("widget_part_handler.rs"),
    )
    .expect("the widget_part handler");
    assert!(
        handler.contains("if let Some(requested_state) = &body.status {"),
        "the update handler must guard the machine field"
    );
    let command = fs::read_to_string(
        output
            .join("src")
            .join("domain")
            .join("inventory")
            .join("widget_part")
            .join("command.rs"),
    )
    .expect("the widget_part command");
    assert!(
        command
            .contains(r#"let initial_state = serde_json::Value::String("Retired".to_string());"#),
        "the create command must hold new rows to the machine's initial state"
    );
}

/// Issue #899: adding an entity — in a domain that sorts FIRST, and in the
/// same domain ahead of the existing titles — must not rename any existing
/// contract. Positional numbering shifted every later file and silently
/// re-targeted `[hurl].skip` entries.
#[tokio::test]
async fn adding_an_entity_never_renames_an_existing_contract() {
    let names = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".hurl"))
            .collect();
        names.sort();
        names
    };
    let (_before_fixture, before_dir) = generate_fixture().await;
    let before = names(&before_dir);

    let fixture = write_fixture();
    // A new domain whose name sorts before `inventory`, and a new
    // inventory entity whose title sorts before both existing ones.
    fs::write(
        &fixture.config,
        format!(
            "{DOMAINS_TOML}\n[domains.alpha]\nlabel = \"Alpha\"\nschema_dir = \"alpha\"\npostgres_schema = \"alpha\"\n"
        ),
    )
    .unwrap();
    fs::write(
        &fixture.mox,
        format!("{INVENTORY_MOX}\n/// Added later.\nclass AardvarkType {{\n    String tag\n}}\n"),
    )
    .unwrap();
    let alpha = fixture.root.path().join("model/alpha.mox");
    fs::write(
        &alpha,
        "package alpha\n\nclass GadgetType {\n    String name\n}\n",
    )
    .unwrap();
    let mox_files = vec![fixture.mox.clone(), alpha];
    let output = fixture.root.path().join("generated");
    let mut args = run_args(&fixture, &output);
    args.sources.mox_files = &mox_files;
    codegraph::driver::run(args)
        .await
        .expect("pipeline run must succeed");
    let after = names(&output.join("hurl"));

    for name in &before {
        assert!(
            after.contains(name),
            "existing contract {name} was renamed after adding entities: {after:?}"
        );
    }
    assert!(
        after.iter().any(|n| n.contains("alpha_gadget")),
        "{after:?}"
    );
    assert!(
        after.iter().any(|n| n.contains("inventory_aardvark")),
        "{after:?}"
    );
}
