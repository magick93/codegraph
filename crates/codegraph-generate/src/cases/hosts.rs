//! Case hosting (issue #873, rebased onto pherolang CM1 by epic #872 B1):
//! which deployment component runs a case's engine.
//!
//! A case is OWNED by one `.ddd` module (ADR 0014), so the host is the
//! component whose `.deploy` `design "<path>[#<Module>]"` binding hosts that
//! module: the binding's path resolves (against the `.deploy` file's
//! directory) to the owning design file, and its `#<Module>` — when written —
//! names the owning module. No `.deploy` binding ⇒ the monolith app is the
//! default host.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::CaseModelGraph;

/// The host resolution of one case: the hosting component's name and kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseHost {
    /// The hosting component name (as declared in `.deploy`).
    pub component: String,
    /// The hosting component kind keyword (`api` / `worker` / ...).
    pub kind: String,
    /// The application declaring the component (issue #878 — its
    /// deployments decide the target the engine is projected onto).
    pub application: String,
    /// The `.deploy` source file declaring the application.
    pub deploy_source: String,
}

/// Resolve the hosting component of every owned case against the graph's
/// `.deploy` applications, keyed by case name. A case no binding hosts is
/// absent (the monolith default).
pub async fn resolve_case_hosts(
    db: &dyn GraphQuerier,
    models: &[CaseModelGraph],
) -> Result<BTreeMap<String, CaseHost>, GraphError> {
    let deploys = db.get_deploy_models().await?;
    let mut hosts: BTreeMap<String, CaseHost> = BTreeMap::new();
    for model in models {
        let design = normalize_path(Path::new(&model.source_path));
        for deploy in &deploys {
            let deploy_dir = Path::new(&deploy.source_path)
                .parent()
                .unwrap_or_else(|| Path::new("."));
            for application in &deploy.applications {
                for component in &application.components {
                    for binding in &component.designs {
                        if normalize_path(&deploy_dir.join(&binding.source)) != design {
                            continue;
                        }
                        for case in &model.cases {
                            let hosts_module = binding
                                .module
                                .as_deref()
                                .is_none_or(|module| module == case.module);
                            if hosts_module {
                                hosts.entry(case.name.clone()).or_insert(CaseHost {
                                    component: component.name.clone(),
                                    kind: component.kind.clone(),
                                    application: application.name.clone(),
                                    deploy_source: deploy.source_path.clone(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(hosts)
}

/// Canonicalized where the file exists, lexically kept otherwise — the
/// `doctor_graph` path rule, shared by hosting resolution.
fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}
