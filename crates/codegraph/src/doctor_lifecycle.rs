//! Doctor parity for the `.ddd` lifecycle propagation refusals (issue
//! #1067).
//!
//! The run path's `ValidationPass::check_entity_lifecycle` refuses a
//! `propagation SoftCascade` over a contained entity that deletes hard.
//! Which records an entity contains is a fact of the repository tree (the
//! refers-wins back-ref children), so doctor builds the same SCRATCH graph
//! the events-producer check builds — the `.mox` model plus the `.ddd`
//! designs — and runs the SAME function,
//! `codegraph_generate::lifecycle_propagation::propagation_refusals`. The
//! text cannot drift; each refusal prints as `FAIL ddd lifecycle — …`.
//!
//! Presence-gated: silent unless a design declares `propagation
//! SoftCascade` (the only propagation that can be refused). An analysis
//! that cannot run prints one `INFO` line and never fails.

use std::path::PathBuf;

use codegraph_config::DomainConfig;
use phero_ir::ddd::DeletionPropagation;

use crate::doctor_graph::UnionGather;

/// Whether some compiled design declares `propagation SoftCascade`.
fn declares_soft_cascade(cross: &UnionGather) -> bool {
    cross.designs.iter().any(|file| {
        file.model.modules.iter().any(|module| {
            module.designs.iter().any(|design| {
                design
                    .lifecycle
                    .as_ref()
                    .is_some_and(|l| l.propagation == DeletionPropagation::SoftCascade)
            })
        })
    })
}

/// The doctor lifecycle lines (`FAIL ddd lifecycle — …`, or one `INFO`
/// line when the analysis cannot run).
pub(crate) fn lifecycle_lines(
    args: &crate::init::commands::DoctorArgs,
    config: Option<&DomainConfig>,
    cross: &UnionGather,
) -> Vec<String> {
    if !declares_soft_cascade(cross) {
        return Vec::new();
    }
    let Some(config) = config else {
        return vec![
            "INFO ddd lifecycle — analysis skipped (domains.toml unparseable)".to_string(),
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
            "INFO ddd lifecycle — analysis skipped (no .mox model; pass --mox-files)".to_string(),
        ];
    }
    let ddd = args.ddd_files.clone();
    let classifier = args.classifier.clone();
    let config = config.clone();
    std::thread::spawn(move || match analyze(mox_paths, ddd, config, classifier) {
        Ok(refusals) => refusals
            .into_iter()
            .map(|refusal| format!("FAIL ddd lifecycle — {refusal}"))
            .collect(),
        Err(reason) => vec![format!("INFO ddd lifecycle — analysis skipped ({reason})")],
    })
    .join()
    .unwrap_or_else(|_| {
        vec!["INFO ddd lifecycle — analysis skipped (worker thread panicked)".to_string()]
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
        codegraph_generate::lifecycle_propagation::propagation_refusals(backend.querier(), &config)
            .await
            .map_err(|e| e.to_string())
    })
}

/// Public helper for tests and embedders: the doctor lifecycle lines over
/// the `--mox-files` / `--ddd-files` sources. `cmd_doctor` prints exactly
/// these.
#[must_use]
pub fn lifecycle_diagnostics(
    args: &crate::init::commands::DoctorArgs,
    config: &DomainConfig,
) -> Vec<String> {
    let (cross, _) = crate::doctor_graph::gather_cross_surface(&args.ddd_files, &[], &[], &[], &[]);
    lifecycle_lines(args, Some(config), &cross)
}

/// Print the lifecycle lines and return how many are FAILs (doctor hard
/// failures).
pub(crate) fn report(
    args: &crate::init::commands::DoctorArgs,
    config: Option<&DomainConfig>,
    cross: &UnionGather,
) -> usize {
    let lines = lifecycle_lines(args, config, cross);
    for line in &lines {
        println!("{line}");
    }
    lines.iter().filter(|line| line.starts_with("FAIL")).count()
}
