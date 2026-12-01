//! IFML svelte template generation tests: typed component specs (Table /
//! Form / Chart) plus the byte-identical regression gate for spec-less
//! models (hr-specs regenerates against these templates).

#[path = "fixtures/ifml_template_expected.rs"]
mod expected;

use std::path::Path;

const SPECLESS_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customer Management";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name, email, phone, status];

        on select(row) -> navigate("CustomerDetail", {
            customerId: row.id
        });
    }
}

view "CustomerDetail" {
    params { customerId: Uuid };

    component "info" {
        type: details;
        data: Customer;
        fields: [name, email, phone];
    }
}
"#;

const SPECFUL_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerTable" {
    label "Customers";

    component "grid" {
        type: table;
        data: Customer;
        pagination: true;

        column "Name"   -> field Customer.name;
        column "Status" -> lookup Customer.status via status_labels;
        column "Tenure" -> expr tenure_years(Customer.hire_date);
    }
}

view "CustomerEdit" {
    component "editor" {
        type: form;
        data: Customer;

        field name   -> input text   { required: true; validations: [len(name) > 2]; }
        field email  -> input email;
        field start  -> input datetime;
        field bio    -> input textarea;
        field active -> input toggle;
        field tier   -> input dropdown { values: ["gold", "silver"]; }
        field plan   -> input radio { values: [basic, pro]; }
    }
}

view "Dashboard" {
    component "revenue" {
        type: chart;
        chart bar { label: region; values: [revenue, cost]; }
    }
}
"#;

fn domains_toml_without_workflow() -> &'static str {
    r#"
[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = ["CustomerType"]
"#
}

fn domains_toml_with_workflow() -> &'static str {
    r#"
[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = ["CustomerType"]

[domains.sales.entity_config.CustomerType.workflow]
status_field = "status"
initial_state = "received"
states = ["received", "review", "done"]
terminal_states = ["done"]
"#
}

async fn generate_svelte(dir: &Path, ifml: &str) -> std::path::PathBuf {
    generate_svelte_with_mappings(dir, ifml, None).await
}

async fn generate_svelte_with_mappings(
    dir: &Path,
    ifml: &str,
    mappings: Option<&Path>,
) -> std::path::PathBuf {
    generate_svelte_with_domains(dir, ifml, domains_toml_without_workflow(), mappings).await
}

async fn generate_svelte_with_domains(
    dir: &Path,
    ifml: &str,
    domains_toml: &str,
    mappings: Option<&Path>,
) -> std::path::PathBuf {
    generate_svelte_with_pack(dir, ifml, domains_toml, mappings, None, &[]).await
}

async fn generate_svelte_with_pack(
    dir: &Path,
    ifml: &str,
    domains_toml: &str,
    mappings: Option<&Path>,
    design_system: Option<&str>,
    template_dirs: &[std::path::PathBuf],
) -> std::path::PathBuf {
    let ifml_path = dir.join("app.ifml");
    std::fs::write(&ifml_path, ifml).unwrap();
    let output = dir.join("out");
    let domains_toml_path = dir.join("domains.toml");
    std::fs::write(&domains_toml_path, domains_toml).unwrap();

    codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &domains_toml_path,
        output: &output,
        ifml_files: &[ifml_path],
        actor_files: &[],
        schemas: None,
        classifier: None,
        frameworks: &["svelte".to_string()],
        profiles_config_path: None,
        template_dir: template_dirs,
        ifml_components: mappings,
        ifml_design_system: design_system,
        ux_rules: None,
    })
    .await
    .unwrap();

    output.join("svelte")
}

fn read(svelte_dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(svelte_dir.join(rel)).unwrap()
}

#[tokio::test]
async fn specless_svelte_output_is_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECLESS_IFML).await;

    assert_eq!(
        read(&svelte, "src/routes/customerlist/+page.svelte"),
        expected::SPECLESS_CUSTOMERLIST_PAGE
    );
    assert_eq!(
        read(&svelte, "src/routes/customerlist/+page.ts"),
        expected::SPECLESS_CUSTOMERLIST_LOAD
    );
    assert_eq!(
        read(&svelte, "src/routes/customerdetail/+page.svelte"),
        expected::SPECLESS_CUSTOMERDETAIL_PAGE
    );
    assert_eq!(
        read(&svelte, "src/routes/customerdetail/+page.ts"),
        expected::SPECLESS_CUSTOMERDETAIL_LOAD
    );
    assert_eq!(
        read(&svelte, "src/lib/routes.ts"),
        expected::SPECLESS_ROUTES_TS
    );
    assert_eq!(
        read(&svelte, "src/lib/route-helpers.ts"),
        expected::SPECLESS_ROUTE_HELPERS
    );
}

#[tokio::test]
async fn table_spec_renders_typed_columns() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECFUL_IFML).await;
    let page = read(&svelte, "src/routes/customertable/+page.svelte");

    assert!(
        page.contains("<table data-testid=\"grid-table\" data-pagination=\"true\">"),
        "{page}"
    );
    assert!(page.contains("<tr data-testid=\"grid-row\">"), "{page}");
    assert!(page.contains("<th>Name</th>"), "{page}");
    assert!(page.contains("<th>Status</th>"), "{page}");
    assert!(page.contains("<th>Tenure</th>"), "{page}");
    assert!(page.contains("<td>{item.name}</td>"), "{page}");
    assert!(page.contains("<td>{item.status}</td>"), "{page}");
    assert!(
        page.contains("<td>{item.tenure_years(Customer.hire_date)}</td>"),
        "{page}"
    );
    assert!(
        !page.contains("<th>name</th>"),
        "legacy field header leaked"
    );
}

#[tokio::test]
async fn form_spec_renders_typed_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECFUL_IFML).await;
    let page = read(&svelte, "src/routes/customeredit/+page.svelte");

    assert!(
        page.contains("<form data-testid=\"editor-form\" onsubmit={submit_editor}>"),
        "{page}"
    );
    assert!(
        page.contains(
            "<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>Submit</button>"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "<input name=\"name\" type=\"text\" value={editor_form_state.name} required data-validate=\"len(name) > 2\" />"
        ),
        "{page}"
    );
    assert!(
        page.contains("<input name=\"email\" type=\"email\" value={editor_form_state.email} />"),
        "{page}"
    );
    assert!(
        page.contains(
            "<input name=\"start\" type=\"datetime-local\" value={editor_form_state.start} />"
        ),
        "{page}"
    );
    assert!(
        page.contains("<textarea name=\"bio\" value={editor_form_state.bio}></textarea>"),
        "{page}"
    );
    assert!(
        page.contains(
            "<input name=\"active\" type=\"checkbox\" checked={editor_form_state.active === true} />"
        ),
        "{page}"
    );
    assert!(
        page.contains("<select name=\"tier\" value={editor_form_state.tier}>"),
        "{page}"
    );
    assert!(
        page.contains("<option value=\"gold\">gold</option>"),
        "{page}"
    );
    assert!(
        page.contains("<option value=\"silver\">silver</option>"),
        "{page}"
    );
    assert!(page.contains("<legend>plan</legend>"), "{page}");
    assert!(
        page.contains("<input type=\"radio\" name=\"plan\" value=\"basic\" />"),
        "{page}"
    );
    assert!(
        page.contains("<input type=\"radio\" name=\"plan\" value=\"pro\" />"),
        "{page}"
    );
}

#[tokio::test]
async fn chart_spec_renders_placeholder_block() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECFUL_IFML).await;
    let page = read(&svelte, "src/routes/dashboard/+page.svelte");

    assert!(
        page.contains(
            "<div class=\"chart\" data-chart-kind=\"bar\" data-label-field=\"region\" data-value-fields=\"revenue,cost\"></div>"
        ),
        "{page}"
    );
}

#[tokio::test]
async fn mapped_component_renders_invocation_instead_of_inline_markup() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
kind = "table"
path = "$lib/components/DataTable.svelte"
export = "DataTable"
testids = { root = "data-table", row = "data-row" }

[[component]]
name = "editor"
path = "$lib/components/CustomerForm.svelte"
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), SPECFUL_IFML, Some(&mappings)).await;

    let page = read(&svelte, "src/routes/customertable/+page.svelte");
    assert!(
        page.contains("import DataTable from '$lib/components/DataTable.svelte';"),
        "{page}"
    );
    assert!(page.contains("<h1>Customers</h1>"), "{page}");
    let heading = page.find("<h1>").unwrap();
    let invocation = page.find("<DataTable").unwrap();
    assert!(
        heading < invocation,
        "heading renders above the mapped component: {page}"
    );
    assert!(page.contains("<DataTable"), "{page}");
    assert!(page.contains("data={data.items}"), "{page}");
    assert!(page.contains("fields={['name', 'status']}"), "{page}");
    assert!(page.contains("testid=\"data-table\""), "{page}");
    assert!(page.contains("rowTestid=\"data-row\""), "{page}");
    assert!(
        !page.contains("<table data-pagination"),
        "mapped table must not render inline markup: {page}"
    );

    let form_page = read(&svelte, "src/routes/customeredit/+page.svelte");
    assert!(
        form_page.contains("import CustomerForm from '$lib/components/CustomerForm.svelte';"),
        "{form_page}"
    );
    assert!(form_page.contains("item={data.formData}"), "{form_page}");
    assert!(
        form_page.contains("data-validate=\"len(name) > 2\""),
        "{form_page}"
    );
    assert!(
        form_page.contains("onsubmit={submit_editor}"),
        "{form_page}"
    );
    assert!(
        !form_page.contains("<form"),
        "mapped form must not render inline markup: {form_page}"
    );

    // Unmapped components keep the built-in template fallback.
    let dashboard = read(&svelte, "src/routes/dashboard/+page.svelte");
    assert!(dashboard.contains("data-chart-kind=\"bar\""), "{dashboard}");
}

#[tokio::test]
async fn form_view_submit_handler_posts_to_resolved_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let ifml = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}

view "CustomerEdit" {
    params { customerId: Uuid };

    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerList", {});
    }
}
"#;
    let svelte = generate_svelte(dir.path(), ifml).await;
    let page = read(&svelte, "src/routes/customeredit/+page.svelte");

    assert!(
        page.contains("import { goto } from '$app/navigation';"),
        "{page}"
    );
    assert!(
        page.contains(
            "const viewParams = $derived((data.params ?? {}) as Record<string, string>);"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "response = await fetch(`${API_BASE}` + `/api/v1/sales/customer/${viewParams.customerId}`, {"
        ) && page.contains("if (isEdit) {"),
        // Issue #557: submit URLs concatenate the PUBLIC_API_URL origin.
        "edit submits must read the id from the query-param viewParams: {page}"
    );
    assert!(page.contains("method: 'PUT'"), "{page}");
    assert!(page.contains("goto(\"/customerlist\")"), "{page}");
    assert!(
        !page.contains("checkValidity"),
        "no-message forms must keep the plain submit handler: {page}"
    );
    assert!(page.contains("onsubmit={submit_editor}"), "{page}");
    assert!(
        page.contains("<span class=\"error\" data-testid=\"editor-error\">{formError}</span>"),
        "{page}"
    );
    assert!(
        page.contains(
            "<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>"
        ),
        "{page}"
    );

    let load = read(&svelte, "src/routes/customeredit/+page.ts");
    assert!(
        load.contains("const customerId = viewParams['customerId'];"),
        "load resolves params from the query string only: {load}"
    );
    // Issue #557: load fetches resolve the PUBLIC_API_URL origin.
    assert!(
        load.contains("`${API_BASE}/api/v1/sales/customer/${ customerId }`"),
        "{load}"
    );
}

#[tokio::test]
async fn mapped_table_with_select_event_emits_svelte5_onselect_prop() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
kind = "list"
path = "$lib/components/DataTable.svelte"
export = "DataTable"
testids = { root = "data-table", row = "data-row" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), SPECLESS_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/customerlist/+page.svelte");

    assert!(
        page.contains("onselect={comp_grid_select}"),
        "row-select handlers must ride the Svelte 5 event-property form so components receive them: {page}"
    );
    assert!(
        !page.contains("on:select"),
        "on:select directives are dropped on components: {page}"
    );
}

#[tokio::test]
async fn form_payload_coerces_typed_values_from_dsl_input_types() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECFUL_IFML).await;
    let page = read(&svelte, "src/routes/customeredit/+page.svelte");
    assert!(
        page.contains("payload.active = formData.active === 'on';"),
        "checkbox inputs coerce to booleans: {page}"
    );
    assert!(
        page.contains(
            "payload.start = formData.start === '' ? null : new Date(String(formData.start)).toISOString();"
        ),
        "datetime inputs coerce to ISO strings: {page}"
    );
    assert!(
        page.contains("body: JSON.stringify(payload)"),
        "the submit body uses the coerced payload: {page}"
    );
}

#[tokio::test]
async fn specless_pages_expose_stable_test_selectors() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECLESS_IFML).await;
    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        list.contains("<table data-testid=\"grid-table\">"),
        "{list}"
    );
    assert!(
        list.contains("<tr data-testid=\"grid-row\" onclick={() => comp_grid_select(item)}>"),
        "{list}"
    );

    let details = read(&svelte, "src/routes/customerdetail/+page.svelte");
    assert!(
        details.contains("<dl data-testid=\"info-details\">"),
        "{details}"
    );
}

#[tokio::test]
async fn validation_message_renders_with_data_validate() {
    let dir = tempfile::tempdir().unwrap();
    let ifml = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}

view "CustomerEdit" {
    params { customerId: Uuid };

    component "editor" {
        type: form;
        data: Customer;

        field title -> input text {
            required: true;
            validations: [len(title) > 2];
            messages: ["Title too short"];
        }

        on save -> navigate("CustomerList", {});
    }
}
"#;
    let svelte = generate_svelte(dir.path(), ifml).await;
    let page = read(&svelte, "src/routes/customeredit/+page.svelte");

    assert!(
        page.contains(
            "<input name=\"title\" type=\"text\" value={editor_form_state.title} required data-validate=\"len(title) > 2\" data-validate-message=\"Title too short\" />"
        ),
        "{page}"
    );
    assert!(page.contains("if (!form.checkValidity()) {"), "{page}");
    assert!(
        page.contains(
            "formError = invalid?.getAttribute('data-validate-message') ?? 'Please review the highlighted fields';"
        ),
        "{page}"
    );
    assert!(page.contains("data-testid=\"editor-error\""), "{page}");
    assert!(page.contains("data-testid=\"editor-submit\""), "{page}");
}

#[tokio::test]
async fn specless_form_fallback_renders_submit_and_error_testids() {
    let dir = tempfile::tempdir().unwrap();
    let ifml = r#"
domain "sales" {
    schema "sales";
}

view "CustomerForm" {
    component "editor" {
        type: form;
        data: Customer;
        fields: [name, email];
    }
}
"#;
    let svelte = generate_svelte(dir.path(), ifml).await;
    let page = read(&svelte, "src/routes/customerform/+page.svelte");

    assert!(
        page.contains("<form data-testid=\"editor-form\" onsubmit={submit_editor}>"),
        "{page}"
    );
    assert!(
        page.contains("<input name=\"name\" value={editor_form_state.name} />"),
        "form inputs pre-fill from the loaded entity: {page}"
    );
    assert!(
        page.contains("<input name=\"email\" value={editor_form_state.email} />"),
        "{page}"
    );
    assert!(
        page.contains("<span class=\"error\" data-testid=\"editor-error\">{formError}</span>"),
        "{page}"
    );
    assert!(
        page.contains(
            "<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>Submit</button>"
        ),
        "{page}"
    );
}

const EDIT_SAVE_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];

        on select(row) -> navigate("CustomerEdit", { customerId: row.id });
    }
}

view "CustomerEdit" {
    params { customerId: Uuid };

    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerList", {});
    }
}
"#;

#[tokio::test]
async fn mapped_action_control_renders_button_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "action-control"
path = "$lib/components/Button.svelte"
export = "Button"
testids = { root = "ui-button" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), EDIT_SAVE_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/customeredit/+page.svelte");

    assert!(
        page.contains("import Button from '$lib/components/Button.svelte';"),
        "{page}"
    );
    assert!(
        page.contains(
            "<Button onclick={submit_editor} disabled={submitting} testid=\"ui-button\">Save</Button>"
        ),
        "{page}"
    );
    assert!(
        !page.contains("<button type=\"submit\""),
        "mapped button must replace the hardcoded fallback: {page}"
    );
}

const MODAL_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];

        on select(row) -> navigate("CustomerDialog", { customerId: row.id });
    }
}

view "CustomerDialog" {
    params { customerId: Uuid };
    modal: true;

    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerList", {});
    }
}
"#;

#[tokio::test]
async fn modal_view_renders_dialog_wrapper_and_nav_passes_dialog_param() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "modal-view"
path = "$lib/components/Dialog.svelte"
export = "Dialog"
testids = { root = "customer-modal" }

[[component]]
role = "action-control"
path = "$lib/components/Button.svelte"
export = "Button"
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), MODAL_IFML, Some(&mappings)).await;

    let dialog = read(&svelte, "src/routes/customerdialog/+page.svelte");
    assert!(
        dialog.contains("import Dialog from '$lib/components/Dialog.svelte';"),
        "{dialog}"
    );
    assert!(
        dialog.contains("<Dialog bind:open={dialog_open} testid=\"customer-modal\">"),
        "{dialog}"
    );
    assert!(dialog.contains("</Dialog>"), "{dialog}");
    assert!(
        dialog.contains("let dialog_open = $state(true);"),
        "{dialog}"
    );
    assert!(
        dialog.contains(
            "data-testid=\"customerdialog-modal-close\" onclick={close_dialog}>Close</button>"
        ),
        "{dialog}"
    );
    assert!(
        dialog.contains(
            "<Button onclick={submit_editor} disabled={submitting} testid=\"editor-submit\">Save</Button>"
        ),
        "{dialog}"
    );

    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        list.contains("goto(`/customerdialog?customerId=${row.id}&dialog=open`)"),
        "{list}"
    );
}

#[tokio::test]
async fn modal_view_without_mappings_renders_as_plain_page() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), MODAL_IFML).await;

    let dialog = read(&svelte, "src/routes/customerdialog/+page.svelte");
    assert!(
        !dialog.contains("dialog_open"),
        "no-pack modal views must not gain dialog state: {dialog}"
    );
    assert!(!dialog.contains("class=\"modal\""), "{dialog}");
    assert!(
        dialog.contains("<form data-testid=\"editor-form\""),
        "{dialog}"
    );
    assert!(
        dialog.contains(
            "<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>Submit</button>"
        ),
        "{dialog}"
    );

    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        list.contains("goto(`/customerdialog?customerId=${row.id}`)"),
        "{list}"
    );
    assert!(
        !list.contains("dialog=open"),
        "no-pack navigation must keep byte-identical URLs: {list}"
    );
}

const XOR_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "Checkout" {
    label "Checkout";
    xor: true;

    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerList", {});
    }
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}
"#;

#[tokio::test]
async fn xor_container_renders_mapped_card_wrapper_around_children() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "presentation-container"
path = "$lib/components/Card.svelte"
export = "Card"
testids = { root = "card" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), XOR_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/checkout/+page.svelte");

    assert!(
        page.contains("import Card from '$lib/components/Card.svelte';"),
        "{page}"
    );
    assert!(page.contains("<Card testid=\"card\">"), "{page}");
    assert!(page.contains("</Card>"), "{page}");
    assert!(
        page.contains("<form data-testid=\"editor-form\""),
        "children must render inside the wrapper: {page}"
    );
    let open = page.find("<Card testid=\"card\">").unwrap();
    let child = page.find("<form").unwrap();
    let close = page.rfind("</Card>").unwrap();
    assert!(open < child && child < close, "{page}");
}

#[tokio::test]
async fn xor_container_renders_section_fallback_when_pack_present() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "action-control"
path = "$lib/components/Button.svelte"
export = "Button"
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), XOR_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/checkout/+page.svelte");

    assert!(
        page.contains("<section data-testid=\"checkout-container\">"),
        "{page}"
    );
    assert!(page.contains("</section>"), "{page}");
    assert!(!page.contains("<Card"), "{page}");
}

#[tokio::test]
async fn xor_container_without_pack_renders_plain_page() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), XOR_IFML).await;
    let page = read(&svelte, "src/routes/checkout/+page.svelte");

    assert!(!page.contains("<section"), "{page}");
    assert!(!page.contains("<Card"), "{page}");
    assert!(
        page.contains("<form data-testid=\"editor-form\""),
        "no-pack xor views must render exactly as before: {page}"
    );

    // Landmark page is equally untouched without a pack.
    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        list.contains("<table data-testid=\"grid-table\">"),
        "{list}"
    );
}

#[tokio::test]
async fn xor_container_wrapper_renders_container_label_heading() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "presentation-container"
path = "$lib/components/Card.svelte"
export = "Card"
testids = { root = "card" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), XOR_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/checkout/+page.svelte");

    assert!(
        page.contains(
            "<h2 class=\"container-label\" data-testid=\"checkout-container-label\">Checkout</h2>"
        ),
        "mapped container wrappers must render the container label as a heading \
         with a stable testid: {page}"
    );
    let open = page.find("<Card testid=\"card\">").unwrap();
    let heading = page.find("container-label").unwrap();
    let close = page.rfind("</Card>").unwrap();
    assert!(open < heading && heading < close, "{page}");
}

#[tokio::test]
async fn xor_container_section_fallback_renders_container_label_heading() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "action-control"
path = "$lib/components/Button.svelte"
export = "Button"
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), XOR_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/checkout/+page.svelte");

    assert!(
        page.contains(
            "<h2 class=\"container-label\" data-testid=\"checkout-container-label\">Checkout</h2>"
        ),
        "fallback container wrappers must render the container label as a heading \
         with a stable testid: {page}"
    );
    let open = page
        .find("<section data-testid=\"checkout-container\">")
        .unwrap();
    let heading = page.find("container-label").unwrap();
    let close = page.rfind("</section>").unwrap();
    assert!(open < heading && heading < close, "{page}");
}

const SIBLING_XOR_GROUPS_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "Checkout" {
    label "Checkout";

    container "Shipping" {
        label "Shipping";
        xor: true;

        component "shipping_form" {
            type: form;
            data: Customer;

            field name -> input text;
        }
    }

    container "Payment" {
        label "Payment";
        xor: true;

        component "payment_form" {
            type: form;
            data: Customer;

            field name -> input text;
        }
    }
}
"#;

#[tokio::test]
async fn sibling_xor_containers_render_one_tabs_group_with_labels() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "presentation-container"
path = "$lib/components/ui/tabs/tabs.svelte"
export = "Tabs"
testids = { root = "tabs" }
"#,
    )
    .unwrap();
    let svelte =
        generate_svelte_with_mappings(dir.path(), SIBLING_XOR_GROUPS_IFML, Some(&mappings)).await;
    let page = read(&svelte, "src/routes/checkout/+page.svelte");

    assert!(
        page.contains("import Tabs from '$lib/components/ui/tabs/tabs.svelte';"),
        "{page}"
    );
    assert_eq!(
        page.matches("<Tabs testid=\"tabs\">").count(),
        1,
        "sibling xor containers must share ONE mapped presentation-container wrapper: {page}"
    );
    assert!(
        page.contains("data-testid=\"shipping-label\">Shipping<"),
        "each group renders its container label with a stable testid: {page}"
    );
    assert!(
        page.contains("data-testid=\"payment-label\">Payment<"),
        "{page}"
    );
    assert!(
        page.contains("data-testid=\"shipping_form-form\""),
        "{page}"
    );
    assert!(page.contains("data-testid=\"payment_form-form\""), "{page}");
    let open = page.find("<Tabs testid=\"tabs\">").unwrap();
    let shipping = page.find("data-testid=\"shipping-label\"").unwrap();
    let payment = page.find("data-testid=\"payment-label\"").unwrap();
    let close = page.rfind("</Tabs>").unwrap();
    assert!(
        open < shipping && shipping < payment && payment < close,
        "both groups render inside the wrapper in container order: {page}"
    );

    assert!(
        !svelte.join("src/routes/shipping/+page.svelte").exists(),
        "nested containers must not be generated as standalone pages"
    );
    assert!(
        !svelte.join("src/routes/payment/+page.svelte").exists(),
        "nested containers must not be generated as standalone pages"
    );
}

#[tokio::test]
async fn details_fallback_reads_fields_through_the_item_payload() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECLESS_IFML).await;
    let details = read(&svelte, "src/routes/customerdetail/+page.svelte");
    assert!(
        details.contains("<dd>{data.item.name}</dd>"),
        "details values must read the envelope-unwrapped item payload: {details}"
    );
    assert!(details.contains("<dd>{data.item.email}</dd>"), "{details}");
}

#[tokio::test]
async fn create_mode_submit_posts_to_collection_and_edit_puts_to_item() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), EDIT_SAVE_IFML).await;
    let page = read(&svelte, "src/routes/customeredit/+page.svelte");
    assert!(
        page.contains("method: 'POST'"),
        "opening the id-param form view without ?id (create mode) must POST the \
         collection URL: {page}"
    );
    assert!(
        page.contains("\"/api/v1/sales/customer\"") || page.contains("`/api/v1/sales/customer`"),
        "create mode must target the collection URL literal (no trailing empty \
         item id): {page}"
    );
    assert!(
        page.contains("method: 'PUT'"),
        "edit mode (?id present) must keep the item PUT: {page}"
    );
}

#[tokio::test]
async fn create_view_submit_targets_the_collection_url_literal() {
    let dir = tempfile::tempdir().unwrap();
    let ifml = r#"
domain "sales" {
    schema "sales";
}

view "CustomerForm" {
    label "New Customer";

    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerForm");
    }
}
"#;
    let svelte = generate_svelte(dir.path(), ifml).await;
    let page = read(&svelte, "src/routes/customerform/+page.svelte");
    assert!(page.contains("method: 'POST'"), "{page}");
    assert!(!page.contains("method: 'PUT'"), "{page}");
    assert!(
        page.contains("\"/api/v1/sales/customer\"") || page.contains("`/api/v1/sales/customer`"),
        "create submit must target the collection URL literal: {page}"
    );
    assert!(
        !page.contains("${viewParams"),
        "a view without id params must not interpolate viewParams into the \
         submit URL: {page}"
    );
}

const ROLES_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "AdminConsole" {
    label "Admin Console";
    roles: [admin, manager];

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}
"#;

#[tokio::test]
async fn role_guarded_view_emits_load_guard_and_roles_helper() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), ROLES_IFML).await;

    let load = read(&svelte, "src/routes/adminconsole/+page.ts");
    assert!(
        load.contains("import { currentRoles } from '$lib/roles';"),
        "{load}"
    );
    assert!(
        load.contains("import { redirect } from '@sveltejs/kit';"),
        "{load}"
    );
    assert!(
        load.contains("const viewRoles = ['admin', 'manager'];"),
        "{load}"
    );
    assert!(load.contains("const roles = currentRoles();"), "{load}");
    assert!(
        load.contains(
            "if (browser && viewRoles.length && !roles.some((r) => viewRoles.includes(r))) {"
        ),
        "{load}"
    );
    assert!(
        load.contains("throw redirect(303, '/customerlist');"),
        "denial redirects to the first unguarded view: {load}"
    );
    assert!(!load.contains("can("), "{load}");
    let load_start = load.find("export const load").unwrap();
    let guard_start = load.find("const roles = currentRoles();").unwrap();
    assert!(
        load_start < guard_start,
        "guard must sit inside load: {load}"
    );

    let helper = read(&svelte, "src/lib/roles.ts");
    assert!(
        helper.contains("export function currentRoles(): string[] {"),
        "{helper}"
    );
    assert!(
        helper.contains("(globalThis as any).__USER_ROLES__ ?? []"),
        "{helper}"
    );
    assert!(
        !helper.contains("can("),
        "roles-only runs without policy keep the legacy helper shape: {helper}"
    );

    let unguarded = read(&svelte, "src/routes/customerlist/+page.ts");
    assert!(
        !unguarded.contains("currentRoles"),
        "views without roles must stay guard-free: {unguarded}"
    );
}

const REQUIRES_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "RefundConsole" {
    label "Refund Console";
    requires: [manage_refunds];

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}
"#;

#[tokio::test]
async fn requires_guarded_view_emits_can_checks_and_capability_roles_helper() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), REQUIRES_IFML).await;

    let load = read(&svelte, "src/routes/refundconsole/+page.ts");
    assert!(
        load.contains("import { redirect } from '@sveltejs/kit';"),
        "{load}"
    );
    assert!(load.contains("import { can } from '$lib/roles';"), "{load}");
    assert!(
        !load.contains("currentRoles"),
        "capability-only views need no roles import: {load}"
    );
    assert!(
        load.contains("const viewRequires = ['manage_refunds'];"),
        "{load}"
    );
    assert!(
        load.contains("if (browser && viewRequires.length && !viewRequires.some((c) => can(c))) {"),
        "{load}"
    );
    assert!(
        load.contains("throw redirect(303, '/customerlist');"),
        "denial redirects to the first unguarded view: {load}"
    );

    let helper = read(&svelte, "src/lib/roles.ts");
    assert!(
        helper.contains("export function can(capability: string): boolean {"),
        "{helper}"
    );
    assert!(
        helper.contains("(globalThis as any).__USER_CAPABILITIES__ ?? []"),
        "{helper}"
    );
    assert!(
        !helper.contains("ROLE_CAPABILITIES"),
        "no ingested policy must mean no embedded capability map: {helper}"
    );
    assert!(
        helper.contains("export function currentRoles(): string[] {"),
        "{helper}"
    );

    let unguarded = read(&svelte, "src/routes/customerlist/+page.ts");
    assert!(
        !unguarded.contains("can("),
        "views without requires must stay guard-free: {unguarded}"
    );
}

const GUARDED_FORM_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];
    }
}

view "RefundEdit" {
    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerList", {});
    }
}
"#;

fn guarded_form_ifml(guard: &str) -> String {
    GUARDED_FORM_IFML.replace(
        "view \"RefundEdit\" {",
        &format!("view \"RefundEdit\" {{\n    {}", guard),
    )
}

#[tokio::test]
async fn requires_view_gates_submit_and_emits_can_import() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(
        dir.path(),
        &guarded_form_ifml("requires: [manage_refunds];"),
    )
    .await;

    let page = read(&svelte, "src/routes/refundedit/+page.svelte");
    assert!(page.contains("import { can } from '$lib/roles';"), "{page}");
    assert!(
        !page.contains("currentRoles"),
        "capability-only views need no roles import: {page}"
    );
    assert!(
        page.contains("const viewRequires = ['manage_refunds'];"),
        "{page}"
    );
    assert!(
        page.contains(
            "{#if viewRequires.some((c) => can(c))}<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>Submit</button>{/if}"
        ),
        "{page}"
    );

    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        !list.contains("$lib/roles"),
        "unguarded pages must not import the roles helper: {list}"
    );
    assert!(
        !list.contains("can(") && !list.contains("{#if view"),
        "unguarded pages must stay gate-free: {list}"
    );
}

#[tokio::test]
async fn roles_view_gates_submit_and_emits_current_roles_import() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), &guarded_form_ifml("roles: [admin, manager];")).await;

    let page = read(&svelte, "src/routes/refundedit/+page.svelte");
    assert!(
        page.contains("import { currentRoles } from '$lib/roles';"),
        "{page}"
    );
    assert!(
        !page.contains("can("),
        "role-only views need no capability import: {page}"
    );
    assert!(
        page.contains("const viewRoles = ['admin', 'manager'];"),
        "{page}"
    );
    assert!(page.contains("const roles = currentRoles();"), "{page}");
    assert!(
        page.contains(
            "{#if roles.some((r) => viewRoles.includes(r))}<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>Submit</button>{/if}"
        ),
        "{page}"
    );
}

#[tokio::test]
async fn combined_guarded_view_gates_submit_with_and_of_checks() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(
        dir.path(),
        &guarded_form_ifml("roles: [admin];\n    requires: [manage_refunds];"),
    )
    .await;

    let page = read(&svelte, "src/routes/refundedit/+page.svelte");
    assert!(
        page.contains("import { currentRoles } from '$lib/roles';"),
        "{page}"
    );
    assert!(page.contains("import { can } from '$lib/roles';"), "{page}");
    assert!(
        page.contains(
            "{#if viewRequires.some((c) => can(c)) && roles.some((r) => viewRoles.includes(r))}<button type=\"submit\" data-testid=\"editor-submit\" disabled={submitting}>Submit</button>{/if}"
        ),
        "markup must match the load guard's requires-AND-roles semantics: {page}"
    );
}

#[tokio::test]
async fn mapped_action_control_button_gated_for_requires_view() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "action-control"
path = "$lib/components/Button.svelte"
export = "Button"
testids = { root = "ui-button" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(
        dir.path(),
        &guarded_form_ifml("requires: [manage_refunds];"),
        Some(&mappings),
    )
    .await;

    let page = read(&svelte, "src/routes/refundedit/+page.svelte");
    assert!(
        page.contains(
            "{#if viewRequires.some((c) => can(c))}<Button onclick={submit_editor} disabled={submitting} testid=\"ui-button\">Save</Button>{/if}"
        ),
        "{page}"
    );
    assert!(
        !page.contains("<button type=\"submit\""),
        "mapped button must replace the fallback: {page}"
    );
}

const SHELL_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";
    landmark: true;

    component "grid" {
        type: list;
        data: Customer;
        fields: [name];

        on select(row) -> navigate("CustomerDetail", {
            customerId: row.id
        });
    }
}

view "CustomerDetail" {
    params { customerId: Uuid };
    label "Customer Detail";

    component "info" {
        type: details;
        data: Customer;
        fields: [name];
    }
}
"#;

#[tokio::test]
async fn landmark_shell_emits_layout_with_nav_items() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
role = "shell"
path = "$lib/components/Nav.svelte"
export = "Nav"
testids = { root = "side-nav" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_mappings(dir.path(), SHELL_IFML, Some(&mappings)).await;
    let layout = read(&svelte, "src/routes/+layout.svelte");

    assert!(
        layout.contains("import Nav from '$lib/components/Nav.svelte';"),
        "{layout}"
    );
    assert!(
        layout.contains("let { children }: { children: import('svelte').Snippet } = $props();"),
        "{layout}"
    );
    assert!(layout.contains("<Nav testid=\"side-nav\">"), "{layout}");
    // Issue #200: bindings rooted in event params (row) are out of layout
    // scope — the nav link is a plain route link instead of a dead reference.
    assert!(
        layout.contains("<a href={\"/customerdetail\"}>Customer Detail</a>"),
        "{layout}"
    );
    assert!(layout.contains("</Nav>"), "{layout}");
    assert!(layout.contains("{@render children()}"), "{layout}");

    // Pages need no changes for the SvelteKit layout convention.
    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        list.contains("<table data-testid=\"grid-table\">"),
        "{list}"
    );
}

/// No shell mapping ⇒ the ROUTE generator emits no shell layout. The
/// skeleton's hydration-marker layout (issue #809) is still written — it
/// carries no shell markup, and the page classes' action drive waits for the
/// marker it sets.
#[tokio::test]
async fn no_shell_mapping_emits_no_shell_layout() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SHELL_IFML).await;
    let layout = read(&svelte, "src/routes/+layout.svelte");
    assert!(
        layout.contains("document.body.classList.add('hydrated')"),
        "the skeleton layout carries only the hydration marker:\n{layout}"
    );
    assert!(
        !layout.contains("<Nav") && !layout.contains("shell.import"),
        "no shell mapping must mean no shell markup:\n{layout}"
    );
}

/// A built-in design-system pack can ship template overrides: selecting
/// `shadcn-svelte` merges its templates into the registry after the built-ins
/// (pack template > built-in), and the overridden layout renders instead of
/// the built-in one.
#[tokio::test]
async fn design_system_pack_templates_override_builtin_templates() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte_with_pack(
        dir.path(),
        SHELL_IFML,
        domains_toml_without_workflow(),
        None,
        Some("shadcn-svelte"),
        &[],
    )
    .await;
    let layout = read(&svelte, "src/routes/+layout.svelte");

    assert!(
        layout.contains("data-slot=\"navigation-menu\""),
        "pack template override must apply: {layout}"
    );
    assert!(
        layout
            .contains("import NavigationMenu from '$lib/components/ui/navigation-menu/navigation-menu.svelte';"),
        "pack component mappings still resolve: {layout}"
    );
}

/// Precedence: project `--template-dir` overrides shadow pack templates,
/// which shadow built-ins. The project layout wins over the pack's.
#[tokio::test]
async fn project_template_dir_beats_pack_templates() {
    let dir = tempfile::tempdir().unwrap();
    let override_dir = dir.path().join("tpl-overrides");
    std::fs::create_dir_all(override_dir.join("ifml/svelte")).unwrap();
    std::fs::write(
        override_dir.join("ifml/svelte/layout.tera"),
        "<!-- PROJECT OVERRIDE -->\n{{ shell.import.export_name }}",
    )
    .unwrap();

    let svelte = generate_svelte_with_pack(
        dir.path(),
        SHELL_IFML,
        domains_toml_without_workflow(),
        None,
        Some("shadcn-svelte"),
        &[override_dir],
    )
    .await;
    let layout = read(&svelte, "src/routes/+layout.svelte");

    assert!(layout.contains("<!-- PROJECT OVERRIDE -->"), "{layout}");
    assert!(
        !layout.contains("data-slot="),
        "pack template must not leak past the project override: {layout}"
    );
}

/// No pack selected → no pack template content in any output (pack templates
/// must not load without the flag).
#[tokio::test]
async fn without_design_system_no_pack_template_content_is_emitted() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte_with_pack(
        dir.path(),
        SHELL_IFML,
        domains_toml_without_workflow(),
        None,
        None,
        &[],
    )
    .await;
    // The skeleton's hydration layout (issue #809) is the ONE layout a
    // pack-less run emits; it must not carry pack content (checked below).
    for entry in walkdir::WalkDir::new(&svelte)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
    {
        let content = std::fs::read_to_string(entry.path()).unwrap_or_default();
        assert!(
            !content.contains("data-slot=\"navigation-menu\""),
            "pack template content leaked into pack-less run: {}",
            entry.path().display()
        );
    }
}

const WORKFLOW_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";

    component "grid" {
        type: list;
        data: Customer;
        fields: [name, status];
    }
}

view "CustomerDetail" {
    params { customerId: Uuid };

    component "info" {
        type: details;
        data: Customer;
        fields: [name];
    }
}

view "CustomerEdit" {
    params { customerId: Uuid };

    component "editor" {
        type: form;
        data: Customer;

        field name -> input text { required: true; }

        on save -> navigate("CustomerList", {});
    }
}
"#;

#[tokio::test]
async fn workflow_view_renders_state_badges() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte_with_domains(
        dir.path(),
        WORKFLOW_IFML,
        domains_toml_with_workflow(),
        None,
    )
    .await;

    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        list.contains(
            "<td><span class=\"workflow-state\" data-testid=\"grid-state\" data-workflow-state={item.status} data-workflow-terminal={['done'].includes(item.status as string) ? \"true\" : \"false\"}>{item.status}</span></td>"
        ),
        "list rows must carry a per-row state badge: {list}"
    );

    let details = read(&svelte, "src/routes/customerdetail/+page.svelte");
    assert!(
        details.contains(
            "<span class=\"workflow-state\" data-testid=\"info-state\" data-workflow-state={data.item?.workflow_state?.current_state} data-workflow-terminal={['done'].includes(data.item?.workflow_state?.current_state as string) ? \"true\" : \"false\"}>{data.item?.workflow_state?.current_state}</span>"
        ),
        "details badges read the merged workflow state: {details}"
    );

    let form = read(&svelte, "src/routes/customeredit/+page.svelte");
    assert!(
        form.contains(
            "<span class=\"workflow-state\" data-testid=\"editor-state\" data-workflow-state={editor_form_state.workflow_state?.current_state} data-workflow-terminal={['done'].includes(editor_form_state.workflow_state?.current_state as string) ? \"true\" : \"false\"}>{editor_form_state.workflow_state?.current_state}</span>"
        ),
        "form badges read the typed form state's merged workflow state: {form}"
    );
    assert!(
        form.contains(
            "const editor_form_state = $derived((data.formData ?? {}) as Record<string, any>);"
        ),
        "the form state const must be typed so property access typechecks: {form}"
    );
}

#[tokio::test]
async fn no_workflow_config_renders_no_badges() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), WORKFLOW_IFML).await;

    for route in [
        "src/routes/customerlist/+page.svelte",
        "src/routes/customerdetail/+page.svelte",
        "src/routes/customeredit/+page.svelte",
    ] {
        let page = read(&svelte, route);
        assert!(
            !page.contains("workflow-state") && !page.contains("data-workflow"),
            "no-workflow runs must stay badge-free: {route}: {page}"
        );
    }
}

// ── Transition buttons (issue #198 workflow UI v2, RED) ─────────────

fn domains_toml_with_transitions() -> &'static str {
    r#"
[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = ["CustomerType"]

[domains.sales.entity_config.CustomerType.workflow]
status_field = "status"
initial_state = "draft"
states = ["draft", "submitted", "approved", "rejected"]
terminal_states = ["approved", "rejected"]
generate_action_endpoints = true

[domains.sales.entity_config.CustomerType.workflow.transitions]
draft = ["submitted"]
submitted = ["approved", "rejected"]
"#
}

/// Details/form components bound to a workflow entity WITH transitions must
/// render one transition button per valid (from → to) edge: humanized target
/// label, `{component}-transition-{target}` testid, `data-transition-from` /
/// `data-transition-to` hooks, a client-side disabled binding on the
/// current state, and a handler POSTing `{ target_state }` to the generated
/// transition endpoint before refreshing the load data.
#[tokio::test]
async fn transition_buttons_render_with_state_gating() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte_with_domains(
        dir.path(),
        WORKFLOW_IFML,
        domains_toml_with_transitions(),
        None,
    )
    .await;

    let details = read(&svelte, "src/routes/customerdetail/+page.svelte");
    assert!(
        details.contains("data-testid=\"info-transition-submitted\""),
        "details pages render one button per valid target state: {details}"
    );
    assert!(
        details.contains("data-transition-from=\"draft\"")
            && details.contains("data-transition-to=\"submitted\""),
        "buttons expose from/to states for e2e hooks: {details}"
    );
    assert!(
        details.contains(">Submitted</button>"),
        "buttons are labeled by the humanized target state: {details}"
    );
    assert!(
        details.contains("disabled={(data.item?.workflow_state?.current_state"),
        "the button is disabled client-side unless the current state matches the from-state: {details}"
    );
    assert!(
        details.contains("async function transition_info("),
        "clicking invokes a per-component transition handler: {details}"
    );
    assert!(
        details.contains("'/actions/transition'") || details.contains("/actions/transition"),
        "the handler posts to the generated transition endpoint: {details}"
    );
    assert!(
        details.contains("target_state"),
        "the payload carries the target state (workflow_action contract): {details}"
    );
    assert!(
        details.contains("invalidateAll()"),
        "the handler refreshes the load data so the badge shows the new state: {details}"
    );

    let form = read(&svelte, "src/routes/customeredit/+page.svelte");
    assert!(
        form.contains("data-testid=\"editor-transition-submitted\""),
        "form components carry transition buttons too: {form}"
    );

    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(
        !list.contains("-transition-"),
        "list rows carry state badges only, no transition buttons: {list}"
    );
}

/// With schemas resolved, the transition handler must target the REAL
/// generated endpoint (workflow_action.tera contract):
/// `POST /api/{version}/{domain}/{path_segment}/{id}/actions/transition`.
#[tokio::test]
async fn transition_handler_posts_to_the_resolved_transition_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let schemas_dir = dir.path().join("schemas").join("sales").join("json");
    std::fs::create_dir_all(&schemas_dir).unwrap();
    std::fs::write(
        schemas_dir.join("CustomerType.json"),
        r#"{
  "$id": "CustomerType.json",
  "title": "CustomerType",
  "description": "A customer",
  "type": "object",
  "properties": {
    "id": { "type": "string", "format": "uuid", "description": "Unique identifier" },
    "name": { "type": "string", "description": "Customer name" },
    "status": { "type": "string", "enum": ["draft", "submitted"], "description": "Workflow status" }
  }
}"#,
    )
    .unwrap();
    let classifier_path = dir.path().join("classifier.toml");
    std::fs::write(&classifier_path, "# minimal classifier config\n").unwrap();

    let ifml_path = dir.path().join("app.ifml");
    std::fs::write(&ifml_path, WORKFLOW_IFML).unwrap();
    let output = dir.path().join("out");
    let domains_toml_path = dir.path().join("domains.toml");
    std::fs::write(&domains_toml_path, domains_toml_with_transitions()).unwrap();
    let schemas = dir.path().join("schemas");

    codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &domains_toml_path,
        output: &output,
        ifml_files: &[ifml_path],
        actor_files: &[],
        schemas: Some(&schemas),
        classifier: Some(&classifier_path),
        frameworks: &["svelte".to_string()],
        profiles_config_path: None,
        template_dir: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
    })
    .await
    .unwrap();

    let details = read(
        &output.join("svelte"),
        "src/routes/customerdetail/+page.svelte",
    );
    assert!(
        details.contains("`/api/v1/sales/customer/${viewParams.customerId}/actions/transition`"),
        "the transition handler must target the workflow_action route:\n{details}"
    );
}

// ── Mapped-component badge parity (issue #198, RED) ─────────────────

/// A mapped component must still surface the workflow badge: the badge
/// renders as a sibling element next to the mapped invocation with the same
/// `{component}-state` testid/attrs contract as fallback markup.
#[tokio::test]
async fn mapped_component_renders_workflow_badge_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let mappings = dir.path().join("ifml-components.toml");
    std::fs::write(
        &mappings,
        r#"
[[component]]
kind = "list"
path = "$lib/components/DataTable.svelte"
export = "DataTable"
testids = { root = "data-table", row = "data-row" }
"#,
    )
    .unwrap();
    let svelte = generate_svelte_with_domains(
        dir.path(),
        WORKFLOW_IFML,
        domains_toml_with_workflow(),
        Some(&mappings),
    )
    .await;

    let list = read(&svelte, "src/routes/customerlist/+page.svelte");
    let invocation = list
        .find("<DataTable")
        .expect("mapped invocation must render");
    assert!(
        list[invocation..].contains("<span class=\"workflow-state\" data-testid=\"grid-state\""),
        "the workflow badge renders as a sibling after the mapped invocation: {list}"
    );
    assert!(
        list[invocation..].contains("data-workflow-state={item.status}"),
        "the sibling badge keeps the same attrs contract as fallback markup: {list}"
    );
}

// ── ux-rules fallback tables (issue #300) ────────────────────────────

/// Schema with one property per dimension the fallback tables format:
/// uuid id (Identifier), enum status (StatusCategory), numeric money name
/// (Money), integer quantity (Quantity), datetime (TimePoint), text name.
const UX_CUSTOMER_SCHEMA: &str = r#"{
  "$id": "CustomerType.json",
  "title": "CustomerType",
  "description": "A customer",
  "type": "object",
  "properties": {
    "id": { "type": "string", "format": "uuid", "description": "Unique identifier" },
    "name": { "type": "string", "description": "Customer name" },
    "status": { "type": "string", "enum": ["draft", "active"], "description": "Status" },
    "total_amount": { "type": "number", "description": "Total billed" },
    "quantity": { "type": "integer", "description": "Units ordered" },
    "created_at": { "type": "string", "format": "date-time", "description": "Created" }
  }
}"#;

/// Typed table covering the lookup gap plus every formatting dimension.
const UX_TABLE_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerTable" {
    label "Customers";

    component "grid" {
        type: table;
        data: Customer;
        pagination: true;

        column "Name"    -> field Customer.name;
        column "Status"  -> lookup Customer.status via status_labels;
        column "Total"   -> field Customer.total_amount;
        column "Count"   -> field Customer.quantity;
        column "Created" -> field Customer.created_at;
        column "Id"      -> field Customer.id;
    }
}
"#;

/// A project ux file that only pins [format]: rules merge ahead of the
/// built-in pack, so the pack's per-dimension defaults still apply.
fn write_ux_rules_file(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("ux-rules.toml");
    std::fs::write(&path, "[format]\nlocale = \"en-NZ\"\ncurrency = \"NZD\"\n").unwrap();
    path
}

#[tokio::test]
async fn ux_on_fallback_table_renders_chips_alignment_and_formatting() {
    let dir = tempfile::tempdir().unwrap();
    let schemas_dir = dir.path().join("schemas");
    std::fs::create_dir_all(&schemas_dir).unwrap();
    std::fs::write(schemas_dir.join("CustomerType.json"), UX_CUSTOMER_SCHEMA).unwrap();
    let classifier_path = dir.path().join("classifier.toml");
    std::fs::write(&classifier_path, "# minimal classifier config\n").unwrap();

    let ifml_path = dir.path().join("app.ifml");
    std::fs::write(&ifml_path, UX_TABLE_IFML).unwrap();
    let output = dir.path().join("out");
    let domains_toml_path = dir.path().join("domains.toml");
    std::fs::write(&domains_toml_path, domains_toml_without_workflow()).unwrap();
    let ux_rules_path = write_ux_rules_file(dir.path());
    let schemas = dir.path().join("schemas");

    codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &domains_toml_path,
        output: &output,
        ifml_files: &[ifml_path],
        actor_files: &[],
        schemas: Some(&schemas),
        classifier: Some(&classifier_path),
        frameworks: &["svelte".to_string()],
        profiles_config_path: None,
        template_dir: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: Some(&ux_rules_path),
    })
    .await
    .unwrap();

    let page = read(
        &output.join("svelte"),
        "src/routes/customertable/+page.svelte",
    );

    // Lookup column: chip with tone lookup (the #300 lookup gap, closed).
    assert!(
        page.contains(
            "<span class=\"chip\" data-chip={item.status} data-chip-variant={toneFor('grid.status', item.status)} data-testid=\"grid-chip\">{item.status}</span>"
        ),
        "lookup column must render as a tone-mapped chip:\n{page}"
    );

    // Money: right-aligned tabular figures + currency formatting.
    assert!(
        page.contains(
            "<td class=\"text-right tabular-nums\">{formatMoney(item.total_amount)}</td>"
        ),
        "money column must be right-aligned currency:\n{page}"
    );
    assert!(
        page.contains("<th class=\"text-right\">Total</th>"),
        "headers align with cells:\n{page}"
    );
    assert!(
        page.contains("currency: 'NZD'"),
        "the money formatter carries the configured currency:\n{page}"
    );

    // Quantity: right-aligned, plain number formatting.
    assert!(
        page.contains("<td class=\"text-right tabular-nums\">{formatNumber(item.quantity)}</td>"),
        "quantity column must be right-aligned number:\n{page}"
    );

    // Time point: localized date formatting.
    assert!(
        page.contains("{formatDate(item.created_at)}"),
        "datetime column must render localized:\n{page}"
    );

    // Identifier: copy-chip button.
    assert!(
        page.contains(
            "<td><button type=\"button\" class=\"chip chip-copy\" data-testid=\"grid-copy\" onclick={(e) => copyChip(e, item.id)}>{item.id}</button></td>"
        ),
        "identifier column must render a copy chip:\n{page}"
    );

    // Plain text column stays raw.
    assert!(page.contains("<td>{item.name}</td>"), "{page}");
    assert!(page.contains("<th>Name</th>"), "{page}");

    // The tone map for the chip column is in the script (BTreeMap order).
    assert!(
        page.contains("'grid.status': { active: 'default', approved: 'default', draft: 'secondary', pending: 'secondary', }"),
        "the toneFor map mirrors the pack tone table:\n{page}"
    );
}

#[tokio::test]
async fn ux_on_lookup_chip_survives_schemaless_runs() {
    // Without schemas there are no graph props — the lookup tier still
    // pins StatusCategory + chip (that is the point of tier 0), while
    // unresolvable fields stay raw.
    let dir = tempfile::tempdir().unwrap();
    let ux_rules_path = write_ux_rules_file(dir.path());
    let ifml_path = dir.path().join("app.ifml");
    std::fs::write(&ifml_path, UX_TABLE_IFML).unwrap();
    let output = dir.path().join("out");
    let domains_toml_path = dir.path().join("domains.toml");
    std::fs::write(&domains_toml_path, domains_toml_without_workflow()).unwrap();

    codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &domains_toml_path,
        output: &output,
        ifml_files: &[ifml_path],
        actor_files: &[],
        schemas: None,
        classifier: None,
        frameworks: &["svelte".to_string()],
        profiles_config_path: None,
        template_dir: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: Some(&ux_rules_path),
    })
    .await
    .unwrap();

    let page = read(
        &output.join("svelte"),
        "src/routes/customertable/+page.svelte",
    );
    assert!(
        page.contains("data-testid=\"grid-chip\""),
        "lookup chip must not depend on graph props:\n{page}"
    );
    assert!(
        page.contains("<td>{item.name}</td>"),
        "signal-less fields stay raw:\n{page}"
    );
    assert!(
        !page.contains("text-right tabular-nums"),
        "no money inference without a pg type:\n{page}"
    );
}

// ── Timeline layout + event tiering + diagnostics (issue #301) ───────

/// Typed table over the Customer fixture carrying THREE navigate events.
/// Navigation flows resolve only to views that exist in the model, and
/// the graph returns events in `evt.name` order — so the inline event is
/// named `click` (sorts first), with `delete` and `select` disclosing.
const UX_TIMELINE_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerTable" {
    label "Customers";

    component "grid" {
        type: table;
        data: Customer;

        column "Name"    -> field Customer.name;
        column "Created" -> field Customer.created_at;

        on click(row) -> navigate("CustomerDetail", {
            customerId: row.id
        });
        on delete(row) -> navigate("CustomerTrash");
        on select(row) -> navigate("CustomerCard");
    }
}

view "CustomerDetail" {
    params { customerId: Uuid };

    component "info" {
        type: details;
        data: Customer;
        fields: [name];
    }
}

view "CustomerTrash" {
    component "trash" {
        type: list;
        data: Customer;
        fields: [name];
    }
}

view "CustomerCard" {
    component "card" {
        type: details;
        data: Customer;
        fields: [name];
    }
}
"#;

/// Spec-less list with two events (click inline, delete disclosed) and NO
/// timeline rule: the table stays.
const UX_MENU_LIST_IFML: &str = r#"
domain "sales" {
    schema "sales";
}

view "CustomerList" {
    label "Customers";

    component "grid" {
        type: list;
        data: Customer;
        fields: [name, status];

        on click(row) -> navigate("CustomerDetail", {
            customerId: row.id
        });
        on delete(row) -> navigate("CustomerTrash");
    }
}

view "CustomerDetail" {
    params { customerId: Uuid };

    component "info" {
        type: details;
        data: Customer;
        fields: [name];
    }
}

view "CustomerTrash" {
    component "trash" {
        type: list;
        data: Customer;
        fields: [name];
    }
}
"#;

/// Timeline rule + format baseline merged over the built-in pack.
const TIMELINE_UX_RULES: &str = r#"
[format]
locale = "en-NZ"
currency = "NZD"

[[collection]]
entity_pattern = "Customer*"
display = "timeline"
order_by = "created_at"
title_field = "name"
preview = ["status", "total_amount"]
"#;

const MENU_UX_RULES: &str = "[format]\nlocale = \"en-NZ\"\ncurrency = \"NZD\"\n";

/// Driver run with schemas + a ux rules file (the #300 ux-on shape).
async fn generate_svelte_with_ux(
    dir: &Path,
    ifml: &str,
    ux_rules_toml: &str,
) -> std::path::PathBuf {
    let schemas_dir = dir.join("schemas");
    std::fs::create_dir_all(&schemas_dir).unwrap();
    std::fs::write(schemas_dir.join("CustomerType.json"), UX_CUSTOMER_SCHEMA).unwrap();
    let classifier_path = dir.join("classifier.toml");
    std::fs::write(&classifier_path, "# minimal classifier config\n").unwrap();
    let ifml_path = dir.join("app.ifml");
    std::fs::write(&ifml_path, ifml).unwrap();
    let output = dir.join("out");
    let domains_toml_path = dir.join("domains.toml");
    std::fs::write(&domains_toml_path, domains_toml_without_workflow()).unwrap();
    let ux_rules_path = dir.join("ux-rules.toml");
    std::fs::write(&ux_rules_path, ux_rules_toml).unwrap();
    let schemas = dir.join("schemas");

    codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &domains_toml_path,
        output: &output,
        ifml_files: &[ifml_path],
        actor_files: &[],
        schemas: Some(&schemas),
        classifier: Some(&classifier_path),
        frameworks: &["svelte".to_string()],
        profiles_config_path: None,
        template_dir: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: Some(&ux_rules_path),
    })
    .await
    .unwrap();

    output.join("svelte")
}

#[tokio::test]
async fn ux_on_timeline_rule_replaces_the_table_block() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte_with_ux(dir.path(), UX_TIMELINE_IFML, TIMELINE_UX_RULES).await;
    let page = read(&svelte, "src/routes/customertable/+page.svelte");

    // Timeline markup with the pinned testids.
    assert!(
        page.contains("<ol class=\"timeline\" data-testid=\"grid-timeline\">"),
        "{page}"
    );
    assert!(
        page.contains("data-testid=\"grid-timeline-item\""),
        "{page}"
    );

    // Newest-first sort on the order binding, `<time>` + the shared
    // date-only Intl helper.
    assert!(
        page.contains("{#each grid_timeline_items as item}"),
        "{page}"
    );
    assert!(
        page.contains("timeOf(b['created_at']) - timeOf(a['created_at'])"),
        "{page}"
    );
    assert!(
        page.contains(
            "<time class=\"timeline-time\" datetime={item.created_at}>{formatDate(item.created_at)}</time>"
        ),
        "{page}"
    );

    // The row onclick fires from the item body; the title carries the
    // row-handler target convention.
    assert!(
        page.contains(
            "<li class=\"timeline-item\" data-testid=\"grid-timeline-item\" onclick={() => comp_grid_click(item)}>"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "<button type=\"button\" class=\"timeline-title\" data-testid=\"grid-timeline-title\" onclick={() => comp_grid_click(item)}>{item.name}</button>"
        ),
        "{page}"
    );

    // Preview fields render through the shared #300 formatters: chip
    // testid present, money through Intl.
    assert!(
        page.contains(
            "<span class=\"timeline-meta\" data-testid=\"grid-timeline-meta\"><span class=\"chip\" data-chip={item.status} data-chip-variant={toneFor('grid.status', item.status)} data-testid=\"grid-chip\">{item.status}</span></span>"
        ),
        "{page}"
    );
    assert!(page.contains("{formatMoney(item.total_amount)}"), "{page}");
    assert!(
        page.contains("'grid.status': {"),
        "preview chips join the page tone map:\n{page}"
    );

    // The table block is replaced, not duplicated.
    assert!(
        !page.contains("<table data-testid=\"grid-table\""),
        "{page}"
    );

    // Event tiering: the first (graph-order) event stays inline on the
    // item, the secondary events land in the actions menu with the SAME
    // handler bodies (one function definition each, referenced from the
    // menu).
    assert!(page.contains("data-testid=\"grid-actions\""), "{page}");
    assert!(page.contains("data-testid=\"grid-actions-menu\""), "{page}");
    assert!(
        page.contains(
            "onclick={(e) => { e.stopPropagation(); comp_grid_delete(item); }}>Delete</button>"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "onclick={(e) => { e.stopPropagation(); comp_grid_select(item); }}>Select</button>"
        ),
        "{page}"
    );
    assert_eq!(
        page.matches("function comp_grid_delete(row: Record<string, unknown>) {")
            .count(),
        1,
        "each secondary handler body is emitted exactly once:\n{page}"
    );
    assert!(page.contains("goto(\"/customertrash\");"), "{page}");
    assert!(page.contains("goto(\"/customercard\");"), "{page}");
}

#[tokio::test]
async fn ux_on_secondary_events_menu_renders_on_plain_lists() {
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte_with_ux(dir.path(), UX_MENU_LIST_IFML, MENU_UX_RULES).await;
    let page = read(&svelte, "src/routes/customerlist/+page.svelte");

    // No timeline rule ⇒ the table stays.
    assert!(
        page.contains("<table data-testid=\"grid-table\">"),
        "{page}"
    );
    assert!(!page.contains("grid-timeline"), "{page}");

    // The FIRST (graph-order) navigate event stays inline byte-equal.
    assert!(
        page.contains("<tr data-testid=\"grid-row\" onclick={() => comp_grid_click(item)}>"),
        "{page}"
    );

    // The secondary event discloses into the per-row menu.
    assert!(page.contains("data-testid=\"grid-actions\""), "{page}");
    assert!(page.contains("data-testid=\"grid-actions-menu\""), "{page}");
    assert!(
        page.contains(
            "onclick={(e) => { e.stopPropagation(); comp_grid_delete(item); }}>Delete</button>"
        ),
        "{page}"
    );
    assert!(
        page.contains("let grid_actions_open = $state(false);"),
        "{page}"
    );

    // Handler parity: one definition, called from the inline row handler
    // and from the menu item.
    assert_eq!(
        page.matches("function comp_grid_click(row: Record<string, unknown>) {")
            .count(),
        1,
        "{page}"
    );
    assert_eq!(
        page.matches("function comp_grid_delete(row: Record<string, unknown>) {")
            .count(),
        1,
        "{page}"
    );
}

#[tokio::test]
async fn ux_off_renders_no_menu_and_no_timeline() {
    // Flag OFF: the same list with two events renders exactly as before —
    // no actions testid, no menu (the committed specless fixture pins the
    // full byte-identical page).
    let dir = tempfile::tempdir().unwrap();
    let svelte = generate_svelte(dir.path(), SPECLESS_IFML).await;
    let page = read(&svelte, "src/routes/customerlist/+page.svelte");
    assert!(!page.contains("grid-actions"), "{page}");
    assert!(!page.contains("actions_open"), "{page}");
    assert!(!page.contains("timeline"), "{page}");
    assert!(
        page.contains("<tr data-testid=\"grid-row\" onclick={() => comp_grid_select(item)}>"),
        "{page}"
    );
}

#[tokio::test]
async fn timeline_rule_with_unresolvable_order_by_fails_generation_naming_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let schemas_dir = dir.path().join("schemas");
    std::fs::create_dir_all(&schemas_dir).unwrap();
    std::fs::write(schemas_dir.join("CustomerType.json"), UX_CUSTOMER_SCHEMA).unwrap();
    let classifier_path = dir.path().join("classifier.toml");
    std::fs::write(&classifier_path, "# minimal classifier config\n").unwrap();
    let ifml_path = dir.path().join("app.ifml");
    std::fs::write(&ifml_path, UX_TIMELINE_IFML).unwrap();
    let output = dir.path().join("out");
    let domains_toml_path = dir.path().join("domains.toml");
    std::fs::write(&domains_toml_path, domains_toml_without_workflow()).unwrap();
    let ux_rules_path = dir.path().join("ux-rules.toml");
    std::fs::write(
        &ux_rules_path,
        "[[collection]]\nentity_pattern = \"Customer*\"\ndisplay = \"timeline\"\norder_by = \"deleted_at\"\n",
    )
    .unwrap();
    let schemas = dir.path().join("schemas");

    let err = codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &domains_toml_path,
        output: &output,
        ifml_files: &[ifml_path],
        actor_files: &[],
        schemas: Some(&schemas),
        classifier: Some(&classifier_path),
        frameworks: &["svelte".to_string()],
        profiles_config_path: None,
        template_dir: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: Some(&ux_rules_path),
    })
    .await
    .expect_err("an unresolvable order_by must fail generation");

    let message = err.to_string();
    assert!(message.contains("deleted_at"), "{message}");
    assert!(message.contains("Customer"), "{message}");
    assert!(
        message.contains("created_at"),
        "the error names the candidate time-point fields: {message}"
    );
}
