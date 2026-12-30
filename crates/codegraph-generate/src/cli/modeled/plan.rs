//! The command tree, rebuilt from the manifest's flattened `commands[]`.
//!
//! The manifest lists every command by its invocation path, parents before
//! children, and carries each command's handlers as `ManifestEdge`s whose
//! source is `Command { path }`. The plan nests the commands again and
//! attaches the one `run` handler each runnable command declares. Order is
//! the manifest's, so the tree (and everything generated from it) is
//! deterministic.

use std::collections::BTreeMap;

use phero_ir::ifml::{
    CommandArgument, CommandOption, CommandOutput, CommandPrompt, EventType, Expression,
    render_expression,
};
use phero_ir::ifml_manifest::{
    IfmlManifest, ManifestCommand, ManifestEdge, ManifestEdgeKind, ManifestEdgeSource,
};

use super::rejection::{CommandRejection, RejectionReason};

/// A command's `on run -> action("X", { … })` handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEdge {
    /// The action id the handler invokes.
    pub action: String,
    /// The `{ name: value }` binding pairs, in source order.
    pub bindings: Vec<(String, Expression)>,
    /// The handler's `if` guard, rendered for help text. Documentation
    /// only: the API's permission layer and RLS enforce access.
    pub condition: Option<String>,
    /// The handler's `requires:` capabilities, for help text.
    pub requires: Vec<String>,
}

/// One command in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliCommandNode {
    /// The full invocation path (`["tickets", "show"]`).
    pub path: Vec<String>,
    pub description: Option<String>,
    pub arguments: Vec<CommandArgument>,
    pub options: Vec<CommandOption>,
    pub prompts: Vec<CommandPrompt>,
    /// What an argument, option or prompt is, by its name: its own
    /// `description:`, else the text of the record field it feeds. An input
    /// with neither is not listed.
    pub input_help: BTreeMap<String, String>,
    /// `requires:` on the command, for help text.
    pub requires: Vec<String>,
    /// The command's `if` guard, rendered for help text.
    pub condition: Option<String>,
    /// `output:` (never `Custom`: the plan refuses it).
    pub output: Option<CommandOutput>,
    /// The `on run` handler, when the command runs something.
    pub run: Option<RunEdge>,
    /// Subcommands, in manifest order.
    pub children: Vec<CliCommandNode>,
}

impl CliCommandNode {
    /// What the input `name` is, else its name.
    #[must_use]
    pub fn help_of<'a>(&'a self, name: &'a str) -> &'a str {
        self.input_help.get(name).map_or(name, String::as_str)
    }

    /// The last path segment: the name a user types.
    #[must_use]
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    /// `true` when the command only groups subcommands.
    #[must_use]
    pub fn is_group(&self) -> bool {
        self.run.is_none() && !self.children.is_empty()
    }
}

/// The modeled command tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliCommandPlan {
    /// Top-level commands, in manifest order.
    pub roots: Vec<CliCommandNode>,
}

fn is_run_trigger(trigger: &EventType) -> bool {
    matches!(trigger, EventType::Custom(t) if t == "run")
}

fn kind_name(kind: ManifestEdgeKind) -> &'static str {
    match kind {
        ManifestEdgeKind::Navigate => "navigate",
        ManifestEdgeKind::Refresh => "refresh",
        ManifestEdgeKind::Action => "action",
    }
}

fn run_edges_of<'m>(manifest: &'m IfmlManifest, path: &[String]) -> Vec<&'m ManifestEdge> {
    manifest
        .edges
        .iter()
        .filter(|e| matches!(&e.source, ManifestEdgeSource::Command { path: p } if p == path))
        .filter(|e| is_run_trigger(&e.trigger))
        .collect()
}

fn node_for(
    manifest: &IfmlManifest,
    command: &ManifestCommand,
    rejections: &mut Vec<CommandRejection>,
) -> CliCommandNode {
    let path = &command.path;
    let edges = run_edges_of(manifest, path);
    let run = match edges.as_slice() {
        [] => None,
        [edge] if edge.kind == ManifestEdgeKind::Action => Some(RunEdge {
            action: edge.target.clone(),
            bindings: edge.bindings.clone(),
            condition: edge.condition.as_ref().map(render_expression),
            requires: edge.requires.clone(),
        }),
        [edge] => {
            rejections.push(CommandRejection::new(
                path,
                RejectionReason::UnsupportedRunKind {
                    kind: kind_name(edge.kind).to_string(),
                },
            ));
            None
        }
        many => {
            rejections.push(CommandRejection::new(
                path,
                RejectionReason::DuplicateRun {
                    targets: many.iter().map(|e| e.target.clone()).collect(),
                },
            ));
            None
        }
    };
    let output = match &command.output {
        Some(CommandOutput::Custom(kind)) => {
            rejections.push(CommandRejection::new(
                path,
                RejectionReason::CustomOutput { kind: kind.clone() },
            ));
            None
        }
        other => other.clone(),
    };
    CliCommandNode {
        path: path.clone(),
        description: command.description.clone(),
        arguments: command.arguments.clone(),
        options: command.options.clone(),
        prompts: command.prompts.clone(),
        input_help: authored_help(command),
        requires: command.requires.clone(),
        condition: command.condition.as_ref().map(render_expression),
        output,
        run,
        children: Vec::new(),
    }
}

/// The `description:` of each input that has one, by input name.
fn authored_help(command: &ManifestCommand) -> BTreeMap<String, String> {
    let arguments = command.arguments.iter().map(|i| (&i.name, &i.description));
    let options = command.options.iter().map(|i| (&i.name, &i.description));
    let prompts = command.prompts.iter().map(|i| (&i.name, &i.description));
    arguments
        .chain(options)
        .chain(prompts)
        .filter_map(|(name, text)| {
            let text = text.as_deref()?.trim();
            (!text.is_empty()).then(|| (name.clone(), text.to_string()))
        })
        .collect()
}

/// The children list of the node at `parent_path`, if that node exists.
fn children_of<'a>(
    roots: &'a mut [CliCommandNode],
    parent_path: &[String],
) -> Option<&'a mut Vec<CliCommandNode>> {
    let (first, rest) = parent_path.split_first()?;
    let mut current = roots.iter_mut().find(|n| n.name() == first)?;
    for segment in rest {
        current = current.children.iter_mut().find(|n| n.name() == segment)?;
    }
    Some(&mut current.children)
}

/// Insert `node` under its parent. Returns the node back when the parent
/// path is not (yet) in the tree.
fn attach(roots: &mut [CliCommandNode], node: CliCommandNode) -> Option<CliCommandNode> {
    let parent_path = &node.path[..node.path.len() - 1];
    match children_of(roots, parent_path) {
        Some(children) => {
            children.push(node);
            None
        }
        None => Some(node),
    }
}

impl CliCommandNode {
    /// Drop every handler `keep` refuses, then the subcommands left with
    /// nothing to run. `false` when the command itself is one of them.
    fn retain_runs(&mut self, keep: &impl Fn(&[String]) -> bool) -> bool {
        self.children.retain_mut(|child| child.retain_runs(keep));
        if !keep(&self.path) {
            self.run = None;
        }
        self.run.is_some() || !self.children.is_empty()
    }

    fn for_each_mut(&mut self, visit: &mut impl FnMut(&mut Self)) {
        visit(self);
        for child in &mut self.children {
            child.for_each_mut(visit);
        }
    }
}

impl CliCommandPlan {
    /// Keep only the commands whose handler `keep` accepts, and the groups
    /// above them.
    pub(super) fn retain_runs(&mut self, keep: impl Fn(&[String]) -> bool) {
        self.roots.retain_mut(|root| root.retain_runs(&keep));
    }

    pub(super) fn for_each_mut(&mut self, mut visit: impl FnMut(&mut CliCommandNode)) {
        for root in &mut self.roots {
            root.for_each_mut(&mut visit);
        }
    }

    /// Rebuild the command tree from the manifest. Commands whose parent
    /// path is absent become roots (upstream always lists parents first, so
    /// this only happens for a hand-built manifest). Problems that the tree
    /// alone shows (several `run` handlers, a non-action handler, a
    /// `Custom` output, a leaf with nothing to run) are returned together.
    pub fn from_manifest(manifest: &IfmlManifest) -> (Self, Vec<CommandRejection>) {
        let mut rejections = Vec::new();
        let mut plan = Self::default();
        for command in &manifest.commands {
            if command.path.is_empty() {
                continue;
            }
            let node = node_for(manifest, command, &mut rejections);
            if node.path.len() == 1 {
                plan.roots.push(node);
            } else if let Some(orphan) = attach(&mut plan.roots, node) {
                plan.roots.push(orphan);
            }
        }
        for node in plan.iter() {
            if node.run.is_none()
                && node.children.is_empty()
                && !rejections.iter().any(|r| r.path == node.path)
            {
                rejections.push(CommandRejection::new(
                    &node.path,
                    RejectionReason::LeafWithoutRun,
                ));
            }
        }
        (plan, rejections)
    }

    /// Every command, depth first, parents before children, in manifest
    /// order.
    pub fn iter(&self) -> impl Iterator<Item = &CliCommandNode> {
        let mut stack: Vec<&CliCommandNode> = self.roots.iter().rev().collect();
        std::iter::from_fn(move || {
            let node = stack.pop()?;
            stack.extend(node.children.iter().rev());
            Some(node)
        })
    }
}
