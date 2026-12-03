//! A dedicated large-stack thread for pherolang compiles.
//!
//! The pinned pherolang compiler resolves the Rune (`.rosetta`) builtin
//! models on every domain lowering (`phero_rune_resolve::builtin_files` ->
//! `sigil_syntax::parse` -> `phero_syntax::rune`), and the Rune expression
//! parser recurses per nesting level. On a 2 MiB thread — the tokio worker
//! default, which is where the async driver and every consumer's
//! `#[tokio::main]` run the ingest — a model with `import sigil` overflows
//! the stack (pherolang's parser has no `stacker` growth; filed upstream).
//!
//! Every phero compile in codegraph therefore runs on this thread: one
//! scoped OS thread with a generous stack, so the recursion depth is bounded
//! by the platform's memory, not by whichever executor happens to be
//! running the ingest. The compile calls are pure and synchronous, so the
//! thread boundary is invisible to callers.
//!
//! Upstream follow-up: the Rune parser should grow its stack
//! (`stacker::maybe_grow`) or parse iteratively; this helper can then go.

/// The dedicated compiler thread's stack size.
///
/// 32 MiB clears the pinned compiler's Rune recursion on the builtin models
/// by a wide margin (the failing depth needs > 2 MiB; the compile gate's
/// fixture — the largest known consumer model — stays well below 32 MiB).
pub const COMPILER_STACK_BYTES: usize = 32 * 1024 * 1024;

/// Run `compile` on the dedicated compiler thread and return its result.
///
/// Panics on the compiler thread are propagated to the caller (the ingest
/// paths treat compiler failures as diagnostics, so a panic is a bug).
pub fn with_compiler_stack<T, F>(compile: F) -> T
where
    T: Send,
    F: FnOnce() -> T + Send,
{
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("phero-compiler".to_string())
            .stack_size(COMPILER_STACK_BYTES)
            .spawn_scoped(scope, compile)
            .expect("spawn the pherolang compiler thread")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

// ── Transparent entry-point wrappers ───────────────────────────────────────
//
// Same signatures and return types as the `phero_driver` entry points, so a
// call site switches by path only. Every domain-lowering compile goes
// through them.

/// [`phero_driver::project::gather_ddd_app_imports`] on the compiler
/// thread, reading every import from disk. The gather COMPILES the owned
/// cases' imported designs/actors/contracts/decisions (CM1), so it needs
/// the compiler's stack like any other compile.
pub fn gather_ddd_app_imports(path: &str, source: &str) -> phero_driver::project::DddAppImports {
    with_compiler_stack(|| {
        phero_driver::project::gather_ddd_app_imports(path, source, &mut |resolved| {
            std::fs::read_to_string(resolved).ok()
        })
    })
}

/// [`phero_driver::rune::compile_rune`] on the compiler thread — the Rune
/// (`.rosetta`) parse → lower → resolve front door that replaced the retired
/// yestechgroup/sigil crates.
pub fn compile_rune(
    named: &[&str],
    pool: &[(String, String)],
    selection: phero_driver::rune::RuneSelection,
) -> phero_driver::rune::RuneCompilation {
    with_compiler_stack(|| phero_driver::rune::compile_rune(named, pool, selection))
}

/// The outcome of compiling a `.rosetta` workspace through
/// [`compile_rune_workspace`]: the resolution (absent when any file failed
/// to parse) plus the error and warning lines, each `"{file}: {message}"`
/// (the message leads with the Rune registry code).
pub struct RuneWorkspace {
    pub resolution: Option<std::sync::Arc<phero_rune_resolve::Resolution>>,
    /// The versioned wire artifact rendered from `resolution` (`Some`
    /// exactly when it is) — the only serializable form of the model.
    pub model: Option<phero_ir::rune::RuneModel>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Compile every `(name, text)` source as ONE Rune workspace, exactly as
/// given (builtins automatic) — the shared path of the rosetta ingest,
/// `codegraph init --rosetta` verification and doctor `--rosetta-files`.
pub fn compile_rune_workspace(sources: &[(String, String)]) -> RuneWorkspace {
    let named: Vec<&str> = sources.iter().map(|(name, _)| name.as_str()).collect();
    let compilation = compile_rune(&named, sources, phero_driver::rune::RuneSelection::Exact);
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for (file, diagnostic) in &compilation.diagnostics {
        let line = format!("{file}: {}", diagnostic.message);
        if diagnostic.is_error() {
            errors.push(line);
        } else {
            warnings.push(line);
        }
    }
    if compilation.resolution.is_none() && errors.is_empty() {
        errors.push("rosetta workspace: parsing produced no syntax tree".to_string());
    }
    RuneWorkspace {
        resolution: compilation.resolution,
        model: compilation.model,
        errors,
        warnings,
    }
}

/// [`phero_driver::compile_files`] on the compiler thread.
pub fn compile_files(
    sources: &[(String, String)],
    imports: &phero_driver::DomainImports,
) -> phero_driver::MultiCompilation {
    with_compiler_stack(|| phero_driver::compile_files(sources, imports))
}

/// [`phero_driver::compile_ddd_str`] on the compiler thread.
pub fn compile_ddd_str(
    path: &str,
    source: &str,
    inputs: &phero_driver::CompileInputs,
) -> phero_driver::DddCompilation {
    with_compiler_stack(|| phero_driver::compile_ddd_str(path, source, inputs))
}

/// [`phero_driver::compile_evt_str`] on the compiler thread.
pub fn compile_evt_str(
    path: &str,
    source: &str,
    inputs: &phero_driver::CompileInputs,
) -> phero_driver::EventCompilation {
    with_compiler_stack(|| phero_driver::compile_evt_str(path, source, inputs))
}

/// [`phero_driver::compile_cmmn_str`] on the compiler thread.
pub fn compile_cmmn_str(
    path: &str,
    source: &str,
    inputs: &phero_driver::CompileInputs,
) -> phero_driver::CmmnCompilation {
    with_compiler_stack(|| phero_driver::compile_cmmn_str(path, source, inputs))
}

/// [`phero_driver::compile_dmn_str`] on the compiler thread.
pub fn compile_dmn_str(
    path: &str,
    source: &str,
    inputs: &phero_driver::CompileInputs,
) -> phero_driver::DmnCompilation {
    with_compiler_stack(|| phero_driver::compile_dmn_str(path, source, inputs))
}

/// [`phero_driver::compile_deploy_str`] on the compiler thread.
pub fn compile_deploy_str(
    path: &str,
    source: &str,
    inputs: &phero_driver::CompileInputs,
) -> phero_driver::DeployCompilation {
    with_compiler_stack(|| phero_driver::compile_deploy_str(path, source, inputs))
}

/// [`phero_driver::compile_actors_str`] on the compiler thread.
pub fn compile_actors_str(
    path: &str,
    source: &str,
    inputs: &phero_driver::CompileInputs,
) -> phero_driver::ActorCompilation {
    with_compiler_stack(|| phero_driver::compile_actors_str(path, source, inputs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_the_closure_and_returns_its_value() {
        assert_eq!(with_compiler_stack(|| 40 + 2), 42);
    }

    #[test]
    fn deep_recursion_succeeds_on_the_large_stack() {
        // ~64k frames of ~300 bytes would blow a 2 MiB stack; the compiler
        // thread must carry it.
        fn descend(depth: usize) -> usize {
            let padding = [0u8; 256];
            if depth == 0 {
                return std::hint::black_box(padding.len() - padding.len());
            }
            std::hint::black_box(descend(depth - 1)) + 1
        }
        let depth = with_compiler_stack(|| descend(60_000));
        assert_eq!(depth, 60_000);
    }
}
