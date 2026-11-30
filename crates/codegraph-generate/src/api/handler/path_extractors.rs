//! The handler's pre-rendered `Path(…)` bindings and the service-op
//! `{op}_exec` parameter strings (issues #778, #875).

/// Pre-rendered `axum::extract::Path` parameter bindings (issue #778 wave 1 /
/// T1.3).
///
/// Each string is the EXACT rendered bytes of the role/depth conditional block
/// it replaces — INCLUDING the blank lines those control-tag lines emitted —
/// so splicing it onto its own template line keeps the surrounding parameter
/// list byte-identical. A shape with no binding at all (a root collection
/// endpoint: `create`/`list`/`search`) is the empty string, so the template
/// splices nothing and the site keeps its single blank line.
///
/// The whitespace convention is therefore: non-root shapes render one blank
/// line per removed control-tag line before the binding (two, for a shape
/// nested inside an outer `role` + inner `depth` pair) plus the binding line
/// itself; an item shape binds at root too (one leading blank line), while a
/// collection shape never does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathExtractors {
    /// Item routes binding the record `id`: `get_by_id`, `update`, `delete`.
    pub item: String,
    /// Item routes binding the entity's own path parameter (the service-op
    /// handlers, `{Entity}` path params substituted).
    pub item_named: String,
    /// Collection routes binding the parent id: `create`, `list`.
    pub collection: String,
    /// Collection routes that ignore the parent id: `search`.
    pub collection_unused: String,
    /// Item routes whose parent id is unused: `tree`.
    pub item_unused_parent: String,
    /// The child-op `add` arm's collection extractor. It sits one nesting
    /// level deeper than [`Self::collection`] (inside the operation's
    /// payload/kind branch), whose own control tags already emit the leading
    /// blank line, so this segment carries exactly one fewer.
    pub child_op_add: String,
    /// The service-op `{op}_exec` parameter lines for the item-addressed
    /// shape (issue #875): the same names [`Self::item_named`] binds, one
    /// `    name: Uuid,` line each (empty for none).
    pub exec_item_params: String,
    /// The argument list the thin axum wrapper forwards to `{op}_exec` for
    /// the item-addressed shape: `, name` per binding (empty for none).
    pub exec_item_args: String,
    /// [`Self::exec_item_params`] for the child-op `add` (collection) shape.
    pub exec_add_params: String,
    /// [`Self::exec_item_args`] for the child-op `add` (collection) shape.
    pub exec_add_args: String,
}

/// Build the handler's pre-rendered `Path(…)` bindings for `role` (the config
/// topology role), `depth` (`ancestor_path_params`: 0 root, 1 child,
/// 2+ grandchild) and the entity's `param_name`.
pub fn path_extractors(role: &str, depth: usize, param_name: &str) -> PathExtractors {
    let child = role == "child";
    let grandchild = child && depth >= 2;

    // One binding line, 4-space indent + trailing newline.
    let line = |names: &str, ty: &str| format!("    Path({names}): Path<{ty}>,\n");

    let item_line = if grandchild {
        line("(_grandparent_id, parent_id, id)", "(Uuid, Uuid, Uuid)")
    } else if child {
        line("(parent_id, id)", "(Uuid, Uuid)")
    } else {
        line("id", "Uuid")
    };
    let named_line = if grandchild {
        line(
            &format!("(_grandparent_id, parent_id, {param_name})"),
            "(Uuid, Uuid, Uuid)",
        )
    } else if child {
        line(&format!("(parent_id, {param_name})"), "(Uuid, Uuid)")
    } else {
        line(param_name, "Uuid")
    };
    let collection_line = if grandchild {
        line("(_grandparent_id, parent_id)", "(Uuid, Uuid)")
    } else {
        line("parent_id", "Uuid")
    };
    let collection_unused_line = if grandchild {
        line("(_grandparent_id, _parent_id)", "(Uuid, Uuid)")
    } else {
        line("_parent_id", "Uuid")
    };
    let item_unused_parent_line = if grandchild {
        line("(_grandparent_id, _parent_id, id)", "(Uuid, Uuid, Uuid)")
    } else if child {
        line("(_parent_id, id)", "(Uuid, Uuid)")
    } else {
        line("id", "Uuid")
    };

    // A shape nested inside the outer `role` if AND the inner `depth` if
    // renders two leading blank lines (one per removed tag line) and the
    // inner `{% endif %}` line's trailing blank; a root item shape renders
    // one leading blank line only.
    let nested = |binding: String| format!("\n\n{binding}\n");
    let item_root = |binding: String| format!("\n{binding}");

    // The `{op}_exec` callable (issue #875) takes the SAME bindings as plain
    // `Uuid` parameters, so the extracted body reads exactly the names the
    // axum handler used to bind.
    let item_names: Vec<String> = if grandchild {
        vec![
            "_grandparent_id".to_string(),
            "parent_id".to_string(),
            param_name.to_string(),
        ]
    } else if child {
        vec!["parent_id".to_string(), param_name.to_string()]
    } else {
        vec![param_name.to_string()]
    };
    let add_names: Vec<String> = if grandchild {
        vec!["_grandparent_id".to_string(), "parent_id".to_string()]
    } else if child {
        vec!["parent_id".to_string()]
    } else {
        Vec::new()
    };
    let params = |names: &[String]| {
        names
            .iter()
            .map(|name| format!("    {name}: Uuid,\n"))
            .collect::<String>()
    };
    let args = |names: &[String]| {
        names
            .iter()
            .map(|name| format!(", {name}"))
            .collect::<String>()
    };

    PathExtractors {
        item: if child {
            nested(item_line)
        } else {
            item_root(item_line)
        },
        item_named: if child {
            nested(named_line)
        } else {
            item_root(named_line)
        },
        // Root collection endpoints have no parent binding at all.
        collection: if child {
            nested(collection_line.clone())
        } else {
            String::new()
        },
        collection_unused: if child {
            nested(collection_unused_line)
        } else {
            String::new()
        },
        item_unused_parent: if child {
            nested(item_unused_parent_line)
        } else {
            item_root(item_unused_parent_line)
        },
        // The child-op `add` arm's own control tags supply the outer blank
        // line; only the inner tag line's blank plus the binding remain.
        child_op_add: if child {
            item_root(collection_line)
        } else {
            String::new()
        },
        exec_item_params: params(&item_names),
        exec_item_args: args(&item_names),
        exec_add_params: params(&add_names),
        exec_add_args: args(&add_names),
    }
}
