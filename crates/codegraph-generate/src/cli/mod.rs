pub mod command;
pub mod domain;
pub mod modeled;
pub mod scaffold;
pub mod surface;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Remove the generated modules under `cli/src/commands/{domain}/` that this
/// run did not emit, and the domain directories that leaves empty.
pub(crate) fn sweep_unemitted_commands(output_dir: &Path, emitted: &HashSet<PathBuf>) {
    let commands = output_dir.join("cli").join("src").join("commands");
    let entries = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect()
    };
    for domain in entries(&commands).into_iter().filter(|p| p.is_dir()) {
        for module in entries(&domain) {
            let generated = !emitted.contains(&module)
                && module.extension().is_some_and(|ext| ext == "rs")
                && std::fs::read_to_string(&module)
                    .is_ok_and(|text| text.lines().take(3).any(|l| l.contains("DO NOT EDIT.")));
            if generated {
                let _ = std::fs::remove_file(&module);
            }
        }
        if entries(&domain).is_empty() {
            let _ = std::fs::remove_dir(&domain);
        }
    }
}
