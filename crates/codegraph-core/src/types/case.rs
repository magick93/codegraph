//! The graph-native mirror of one compiled pherolang `.cmmn` case artifact
//! (`phero_ir::cmmn::CmmnModel`, pherolang#436 / CM6) plus its lowered
//! cmmn-rs engine definition.
//!
//! codegraph-core takes no phero-* deps, so this module carries the case
//! plane in plain Rust: plan-item kinds cross as their authored keywords,
//! case-file item types as rendered type names, and the engine-ready
//! `CaseDefinition` JSON as the [ONE lowering](phero_backend_cmmn) the
//! compiler's own goldens also use (issue #873 — never a second copy).
//!
//! The artifact is file-scoped (the [`crate::types::DeployModelGraph`]
//! precedent): one [`CaseModelGraph`] per source path, everything as
//! authored, resolution a consumer computation.

use serde::{Deserialize, Serialize};

/// One compiled `.cmmn` case artifact: the design imports its `execute`
/// bindings resolve into plus the declared cases, in declaration order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseModelGraph {
    /// The `.cmmn` source file the model was compiled from. Groups the
    /// models on read: one `CaseModelGraph` per source path.
    pub source_path: String,
    /// `import "<path>" as <alias>` design bindings, in declaration order —
    /// the alias map the `execute <alias>.Service.op` qualified names
    /// resolve through (a `.deploy` `design "<path>#<Module>"` binding on
    /// the same path is what hosts the case, issue #873).
    #[serde(default)]
    pub design_imports: Vec<CaseDesignImportNode>,
    /// Declared cases, in declaration order.
    #[serde(default)]
    pub cases: Vec<CaseNode>,
}

/// One `import "<path>" as <alias>` line binding a compiled `.ddd` design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseDesignImportNode {
    /// The import path exactly as written.
    pub source: String,
    /// The `as <alias>` name, when the import carried one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

/// A declared case: roles, the typed case file, the flat plan-item graph,
/// and the engine-ready definition the runtime embeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseNode {
    /// Case name, unique within its artifact.
    pub name: String,
    /// Human-readable description from the declaration's doc comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The engine-ready `CaseDefinition` JSON, pretty-printed by the ONE
    /// reference lowering (`phero_backend_cmmn::generate`). Generation
    /// embeds these bytes verbatim; the definition version an instance
    /// records is [`Self::definition_hash`].
    pub definition_json: String,
    /// Content identity of [`Self::definition_json`] (FNV-1a 64-bit, hex) —
    /// the definition version stored on every case instance.
    pub definition_hash: String,
    /// Case roles, in declaration order.
    #[serde(default)]
    pub roles: Vec<CaseRoleNode>,
    /// Typed case-file items, in declaration order.
    #[serde(default)]
    pub case_file: Vec<CaseFileItemNode>,
    /// Plan items, in declaration order, as a flat graph.
    #[serde(default)]
    pub plan_items: Vec<CasePlanItemNode>,
    /// Declaration order within the artifact.
    pub ordinal: usize,
}

/// A case role with its optional `.actor` binding (authorization metadata).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseRoleNode {
    /// Role name, unique within its case.
    pub name: String,
    /// The bound `.actor` surface actor, when the case binds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

/// A typed case-file item: a named slot in the case file holding domain
/// data. The engine stores aggregates **by id** in the case file, so the
/// item type is the domain class the id addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseFileItemNode {
    /// Item name, unique within its case.
    pub name: String,
    /// The item's resolved type name: the primitive spelling (`int`,
    /// `string`, `date`, …) or the class name (last segment of the
    /// qualified reference).
    pub type_name: String,
    /// Inclusive lower cardinality bound (`0` or `1`).
    pub lower: u32,
    /// Inclusive upper cardinality bound; `None` is unbounded (`*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper: Option<u32>,
}

/// The authored plan-item kind keyword (the closed wire vocabulary).
pub const CASE_PLAN_ITEM_TASK: &str = "task";
/// A service plan item invoking a `.ddd` service operation.
pub const CASE_PLAN_ITEM_SERVICE: &str = "service";
/// A milestone goal.
pub const CASE_PLAN_ITEM_MILESTONE: &str = "milestone";
/// A stage grouping child plan items.
pub const CASE_PLAN_ITEM_STAGE: &str = "stage";

/// One plan item: the kind keyword plus the bindings each kind carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasePlanItemNode {
    /// Plan item name, unique within its case.
    pub name: String,
    /// The authored kind keyword: `"task" | "service" | "milestone" |
    /// "stage"` ([`CASE_PLAN_ITEM_TASK`] and friends).
    pub kind: String,
    /// The performing role for a human task, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performer: Option<String>,
    /// The invoked operation for a service task, as the resolved
    /// `alias.Service.operation` qualified name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execute: Option<String>,
    /// The invoked decision service for a decision task, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invokes: Option<String>,
    /// Child plan-item names for a stage, in declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<String>,
    /// `required;` on the plan item.
    pub required: bool,
}

impl CaseModelGraph {
    /// The case with the given name, if declared.
    pub fn case(&self, name: &str) -> Option<&CaseNode> {
        self.cases.iter().find(|case| case.name == name)
    }
}

/// FNV-1a 64-bit over the given bytes, lowercase hex — the stable content
/// identity of a lowered case definition (the workspace's in-crate checksum
/// convention; no hashing dependency enters codegraph-core).
pub fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}
