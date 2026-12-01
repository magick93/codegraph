//! Doctor check: a profile listing a RETIRED generator (issue #897).
//!
//! A retired generator still parses — old profiles keep loading — but never
//! runs (`codegraph_generate::profile::RETIRED_GENERATORS`). The plan drops it
//! silently from the generated tree's point of view, so doctor names it: a
//! consumer whose profile still lists `ui-shell` learns why its pages moved
//! and what to remove. Topology-independent, unlike the workers-only
//! support matrix.

use crate::profile::{ResolvedProfile, retired_generator_reason};

/// One retired generator a profile section still lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredGenerator {
    pub section: String,
    pub generator: String,
    pub reason: &'static str,
}

/// Every retired generator the resolved profile lists, sorted by section then
/// declaration order (deterministic output).
pub fn retired_generators(profile: &ResolvedProfile) -> Vec<RetiredGenerator> {
    let mut sections: Vec<&String> = profile.sections.keys().collect();
    sections.sort();
    let mut found = Vec::new();
    for section in sections {
        for generator in &profile.sections[section].generators {
            if let Some(reason) = retired_generator_reason(generator) {
                found.push(RetiredGenerator {
                    section: section.clone(),
                    generator: generator.clone(),
                    reason,
                });
            }
        }
    }
    found
}

/// Print one WARN (+ hint) per finding; returns the soft-warning count.
pub fn report_retired_generators(profile: &ResolvedProfile) -> usize {
    let found = retired_generators(profile);
    for finding in &found {
        println!(
            "WARN retired generator — {} in [{}] does not run: {}",
            finding.generator, finding.section, finding.reason
        );
        println!(
            "     hint: remove \"{}\" from the [{}] generators list",
            finding.generator, finding.section
        );
    }
    found.len()
}
