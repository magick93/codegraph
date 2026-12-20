//! Doctor parity for aggregate child operations that get no route (issue
//! #1109).
//!
//! Whether a child operation routes depends on graph facts — the child's
//! entity verdict, a contained collection of the root, the config or
//! authored nesting — so doctor builds the same SCRATCH graph the lifecycle
//! and events checks build and runs the SAME function the run path's
//! `ValidationPass::check_child_op_routes` runs,
//! `codegraph_generate::ddd::service_ops::contained::child_op_route_gaps`.
//! The text cannot drift; each gap prints as `WARN child operation — …`.
//!
//! Presence-gated: silent unless a design declares a `children` block. An
//! analysis that cannot run prints one `INFO` line.

use std::path::PathBuf;

use codegraph_config::DomainConfig;

use crate::doctor_graph::UnionGather;

/// Whether some compiled design declares a `children` block.
fn declares_child_operations(cross: &UnionGather) -> bool {
    cross.designs.iter().any(|file| {
        file.model.modules.iter().any(|module| {
            module
                .designs
                .iter()
                .any(|design| !design.child_operations.is_empty())
        })
    })
}

/// The doctor child-operation lines (`WARN child operation — …`, or one
/// `INFO` line when the analysis cannot run).
pub(crate) fn child_op_lines(
    args: &crate::init::commands::DoctorArgs,
    config: Option<&DomainConfig>,
    cross: &UnionGather,
) -> Vec<String> {
    if !declares_child_operations(cross) {
        return Vec::new();
    }
    let Some(config) = config else {
        return vec![
            "INFO child operation — analysis skipped (domains.toml unparseable)".to_string(),
        ];
    };
    let mut mox_paths: Vec<PathBuf> = args.mox_files.clone();
    for path in &cross.mox_import_paths {
        if !mox_paths.contains(path) {
            mox_paths.push(path.clone());
        }
    }
    if mox_paths.is_empty() {
        return vec![
            "INFO child operation — analysis skipped (no .mox model; pass --mox-files)".to_string(),
        ];
    }
    let ddd = args.ddd_files.clone();
    let classifier = args.classifier.clone();
    let config = config.clone();
    std::thread::spawn(move || match analyze(mox_paths, ddd, config, classifier) {
        Ok(gaps) => gaps
            .into_iter()
            .map(|gap| format!("WARN child operation — {gap}"))
            .collect(),
        Err(reason) => vec![format!(
            "INFO child operation — analysis skipped ({reason})"
        )],
    })
    .join()
    .unwrap_or_else(|_| {
        vec!["INFO child operation — analysis skipped (worker thread panicked)".to_string()]
    })
}

fn analyze(
    mox_paths: Vec<PathBuf>,
    ddd: Vec<PathBuf>,
    config: DomainConfig,
    classifier: Option<PathBuf>,
) -> Result<Vec<String>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the doctor runtime: {e}"))?;
    runtime.block_on(async move {
        let backend =
            codegraph_backend::create_backend(&codegraph_backend::BackendConfig::default())
                .await
                .map_err(|e| e.to_string())?;
        crate::doctor_events::ingest_scratch_model(
            &backend,
            &mox_paths,
            &ddd,
            &config,
            classifier.as_deref(),
        )
        .await?;
        Ok(
            codegraph_generate::ddd::service_ops::contained::child_op_route_gaps(
                backend.querier(),
                &config,
            )
            .await,
        )
    })
}

/// Public helper for tests and embedders: the doctor child-operation lines
/// over the `--mox-files` / `--ddd-files` sources. `cmd_doctor` prints
/// exactly these.
#[must_use]
pub fn child_op_diagnostics(
    args: &crate::init::commands::DoctorArgs,
    config: &DomainConfig,
) -> Vec<String> {
    let (cross, _) = crate::doctor_graph::gather_cross_surface(&args.ddd_files, &[], &[], &[], &[]);
    child_op_lines(args, Some(config), &cross)
}

/// Print the child-operation lines and return how many are WARNs (doctor
/// soft warnings).
pub(crate) fn report(
    args: &crate::init::commands::DoctorArgs,
    config: Option<&DomainConfig>,
    cross: &UnionGather,
) -> usize {
    let lines = child_op_lines(args, config, cross);
    for line in &lines {
        println!("{line}");
    }
    lines.iter().filter(|line| line.starts_with("WARN")).count()
}
