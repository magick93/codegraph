//! Tests of the workers scaffold, by what they render.

use super::*;
use crate::render_template_with_project;
use crate::scaffold::generator::{ScaffoldDomain, ScaffoldEntity};
use codegraph_config::config::parse_domain_config_str;

use crate::profile::{DeploymentTopology, PersistenceProvider};
use crate::project_config::{DatabaseConfig, DeploymentConfig, IdentityConfig};

mod crate_files;
mod db_client;
mod deploy;
mod domains;
mod gateway;
mod wrangler;

fn test_config() -> DomainConfig {
    parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
worker_name = "hr-payroll-worker"
custom_domain = "payroll.example.com/*"
hyperdrive_binding = "PAYROLL_DB"
cron_triggers = ["0 0 * * *"]
depends_on = ["common"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
depends_on = ["payroll"]
service_bindings = ["timecard"]
"#,
    )
    .unwrap()
}

fn scaffold_domain(name: &str) -> ScaffoldDomain {
    ScaffoldDomain {
        name: name.to_string(),
        label: format!("{name} label"),
        postgres_schema: name.to_string(),
        entities: vec![ScaffoldEntity {
            name: "PayRun".to_string(),
            module_name: "pay_run".to_string(),
            domain: name.to_string(),
            table_name: "pay_run".to_string(),
            has_commands: true,
            append_only: false,
            has_query_hooks: true,
        }],
        has_custom_routes: false,
        has_manual_functions: false,
        has_external_functions: false,
        media: None,
    }
}
