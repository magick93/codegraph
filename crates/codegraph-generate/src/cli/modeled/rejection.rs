//! The one error shape of the modeled CLI plane: a [`CommandRejection`]
//! names the command, the action and entity it was bound to, what the
//! resolver tried, and why it gave up.

use std::fmt;

/// Why a command cannot be generated. Exhaustive: a new reason is a new
/// variant with its own message, never a free-form string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RejectionReason {
    /// A command with no subcommands and no `on run` handler does nothing.
    LeafWithoutRun,
    /// A command carries more than one `on run` handler.
    DuplicateRun { targets: Vec<String> },
    /// A command's `on run` handler is not an `action(...)`.
    UnsupportedRunKind { kind: String },
    /// `output:` names a kind codegraph does not render.
    CustomOutput { kind: String },
    /// The `run` edge names an action the manifest does not declare.
    UnknownAction,
    /// The action declares no `target:` entity (or the target did not
    /// resolve in the domain union) and no HTTP-exposed function carries
    /// its name.
    ActionWithoutTarget,
    /// The target entity has no generated API surface.
    EntityNotGenerated,
    /// No operation of the entity matches the action's name.
    NoOperation,
    /// More than one operation matches the action's name.
    AmbiguousOperation { candidates: Vec<String> },
    /// The matching operation is `protected`: it has no public route.
    ProtectedOperation { operation: String },
    /// The matching operation is mounted under a parent's record (an
    /// aggregate child operation, or an operation of a nested entity); a
    /// command cannot address it.
    NestedOperation { operation: String },
    /// The route is item-addressed and nothing supplies the record id.
    MissingId { route: String },
    /// Several command arguments could supply the record id.
    AmbiguousId { arguments: Vec<String> },
    /// A command input feeds no operation input.
    UnboundInput { input: String },
    /// A required operation input has no command input to come from.
    MissingInput { input: String },
    /// An explicit binding names no operation input.
    UnknownBindingTarget { name: String },
    /// A binding value is neither a command input nor a literal.
    UnsupportedBinding { name: String, expression: String },
    /// A binding names a command input that does not exist.
    UnknownBindingSource { name: String, source: String },
    /// A command input's type has no command-line value type.
    UnsupportedType { input: String, type_ref: String },
    /// A modeled root command shadows a built-in or domain subcommand.
    Collision { name: String, with: String },
}

/// One command the modeled CLI plane refused, with everything needed to fix
/// the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRejection {
    /// The command's invocation path (`["tickets", "claim"]`).
    pub path: Vec<String>,
    /// The action the command's `run` edge names, when there is one.
    pub action: Option<String>,
    /// The entity the action targets, when it resolved.
    pub entity: Option<String>,
    /// The operations the resolver considered, in a stable order.
    pub tried: Vec<String>,
    /// Why the command was refused.
    pub reason: RejectionReason,
}

impl CommandRejection {
    pub(crate) fn new(path: &[String], reason: RejectionReason) -> Self {
        Self {
            path: path.to_vec(),
            action: None,
            entity: None,
            tried: Vec::new(),
            reason,
        }
    }

    pub(crate) fn with_action(mut self, action: &str) -> Self {
        self.action = Some(action.to_string());
        self
    }

    pub(crate) fn with_entity(mut self, entity: &str) -> Self {
        self.entity = Some(entity.to_string());
        self
    }

    pub(crate) fn with_tried(mut self, tried: Vec<String>) -> Self {
        self.tried = tried;
        self
    }
}

fn list(items: &[String]) -> String {
    items
        .iter()
        .map(|i| format!("`{i}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LeafWithoutRun => write!(
                f,
                "the command has no subcommands and no `on run -> action(...)` handler"
            ),
            Self::DuplicateRun { targets } => write!(
                f,
                "the command has {} `on run` handlers ({}); declare exactly one",
                targets.len(),
                list(targets)
            ),
            Self::UnsupportedRunKind { kind } => {
                write!(f, "`on run` must invoke `action(...)`, not `{kind}(...)`")
            }
            Self::CustomOutput { kind } => write!(
                f,
                "`output: {kind}` is not a supported output kind (table, details, json, none)"
            ),
            Self::UnknownAction => write!(f, "the action is not declared in the IFML model"),
            Self::ActionWithoutTarget => write!(
                f,
                "the action declares no resolvable `target:` entity and no HTTP-exposed function \
                 is named like it, so no API route can be chosen"
            ),
            Self::EntityNotGenerated => {
                write!(f, "the target entity has no generated API surface")
            }
            Self::NoOperation => write!(
                f,
                "no service operation, mox operation or HTTP function of the entity is named like the action"
            ),
            Self::AmbiguousOperation { candidates } => write!(
                f,
                "the action name matches several operations ({}); rename one",
                list(candidates)
            ),
            Self::ProtectedOperation { operation } => write!(
                f,
                "operation `{operation}` is `protected` and has no public route"
            ),
            Self::NestedOperation { operation } => write!(
                f,
                "operation `{operation}` is mounted under its parent's record (an aggregate child operation or an operation of a nested entity); bind the command to an operation of the root instead"
            ),
            Self::MissingId { route } => write!(
                f,
                "route `{route}` addresses one record, but no argument is typed as the entity and no binding supplies `id`"
            ),
            Self::AmbiguousId { arguments } => write!(
                f,
                "several arguments are typed as the entity ({}); bind one explicitly as `id`",
                list(arguments)
            ),
            Self::UnboundInput { input } => write!(
                f,
                "command input `{input}` feeds no operation input; remove it or bind it"
            ),
            Self::MissingInput { input } => write!(
                f,
                "required operation input `{input}` has no same-named command input and no binding"
            ),
            Self::UnknownBindingTarget { name } => {
                write!(f, "binding `{name}` names no input of the operation")
            }
            Self::UnsupportedBinding { name, expression } => write!(
                f,
                "binding `{name}: {expression}` must be a command input or a literal"
            ),
            Self::UnknownBindingSource { name, source } => write!(
                f,
                "binding `{name}: {source}` names no argument, option or prompt of the command"
            ),
            Self::UnsupportedType { input, type_ref } => write!(
                f,
                "input `{input}` has type `{type_ref}`, which has no command-line value type (use a builtin, a domain enum or an entity)"
            ),
            Self::Collision { name, with } => write!(
                f,
                "root command `{name}` collides with the {with} subcommand of the same name"
            ),
        }
    }
}

impl fmt::Display for CommandRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "command `{}`", self.path.join(" "))?;
        match (&self.action, &self.entity) {
            (Some(a), Some(e)) => write!(f, " (action `{a}`, entity `{e}`)")?,
            (Some(a), None) => write!(f, " (action `{a}`)")?,
            (None, _) => {}
        }
        write!(f, ": {}", self.reason)?;
        if !self.tried.is_empty() {
            write!(f, "; tried {}", list(&self.tried))?;
        }
        Ok(())
    }
}

impl std::error::Error for CommandRejection {}
