use std::path::{Path, PathBuf};

use codegraph_config::built_in_pack_names;
use tera::Tera;

use crate::error::{Error, Result};

include!(concat!(env!("OUT_DIR"), "/embedded_templates.rs"));

/// Content hash (FNV-1a, 16 hex) of the built-in `templates/project/`
/// category at build time (issue #348) — the single source of truth for
/// "which templates rendered this scaffold". Stamped into every
/// `codegraph init` wrapper (`CODEGRAPH_TEMPLATE_REV` const); doctor
/// compares it against the live value to flag wrappers rendered by
/// different templates.
pub fn project_template_rev() -> &'static str {
    env!("CODEGRAPH_TEMPLATE_REV")
}

/// Registers codegraph's custom Tera filters. Public so hand-assembled
/// test `Tera` instances can render templates that use them.
pub fn register_filters(tera: &mut Tera) {
    tera.register_filter("snake_case", snake_case_filter);
    tera.register_filter("upper_camel", upper_camel_filter);
    tera.register_filter("lower_camel", lower_camel_filter);
    tera.register_filter("pascal_case", pascal_case_filter);
    tera.register_filter("kebab_case", kebab_case_filter);
    tera.register_filter("pluralize", pluralize_filter);
    tera.register_filter("truncate_pg", truncate_pg_filter);
    tera.register_filter("dollar_quote", dollar_quote_filter);
    tera.register_filter("strip_pg_quotes", strip_pg_quotes_filter);
    tera.register_filter("quote_pg", quote_pg_filter);
    tera.register_filter("js_template_literal", js_template_literal_filter);
    tera.register_filter("rust_doc", rust_doc_filter);
    tera.register_filter("rust_str", rust_str_filter);
    tera.register_filter("garde_attr", garde_attr_filter);
}

/// Initialize the Tera template engine with embedded templates.
pub fn create_tera(_template_dir: &Path) -> Result<Tera> {
    let mut tera = Tera::default();
    // tera 2 validates filter references when templates are added
    // (finalize_templates at add_raw_template time), so filters must be
    // registered before any template is added.
    register_filters(&mut tera);
    add_embedded_templates(&mut tera).map_err(|e| Error::Template(e.to_string()))?;
    Ok(tera)
}

/// Create a Tera instance with codegraph's built-in embedded templates,
/// plus zero or more override directories that shadow templates by name.
/// Later directories take precedence over earlier ones.
pub fn create_tera_with_overrides(override_dirs: &[&Path]) -> Result<Tera> {
    let mut tera = Tera::default();
    // Filters first: tera 2 validates filter references at add_raw_template time.
    register_filters(&mut tera);
    add_embedded_templates(&mut tera).map_err(|e| Error::Template(e.to_string()))?;
    for dir in override_dirs {
        if dir.exists() {
            merge_tera_dir(&mut tera, dir)?;
        }
    }
    Ok(tera)
}

/// Walk a directory and add every `.tera` file to the Tera engine,
/// shadowing any existing template with the same name.
fn merge_tera_dir(tera: &mut Tera, dir: &Path) -> Result<()> {
    for entry in walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("tera") {
            continue;
        }
        let relative = path
            .strip_prefix(dir)
            .expect("walkdir path must be under base dir");
        let name = relative.to_string_lossy().replace('\\', "/");
        let content = std::fs::read_to_string(path)
            .map_err(|e| Error::Template(format!("read override {name}: {e}")))?;
        tera.add_raw_template(&name, &content)
            .map_err(|e| Error::Template(format!("add override {name}: {e}")))?;
    }
    Ok(())
}

/// Root of the per-pack template override subtrees
/// (`templates/ifml/packs/<pack-name>/...`). Names inside a pack mirror the
/// built-in template names (e.g. `ifml/svelte/layout.tera`).
fn pack_template_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("templates")
        .join("ifml")
        .join("packs")
}

/// Template override directory shipped for built-in design-system pack
/// `name`, if the pack ships any.
///
/// `Ok(None)` means the pack is known but only carries component mappings;
/// `Err` rejects unknown pack names so callers surface typos instead of
/// silently running unpackaged.
pub fn built_in_pack_template_dir(name: &str) -> Result<Option<PathBuf>> {
    if !built_in_pack_names().any(|known| known == name) {
        return Err(Error::Config(format!(
            "unknown IFML design system pack \"{name}\"; known packs: {}",
            built_in_pack_names().collect::<Vec<_>>().join(", ")
        )));
    }
    let dir = pack_template_root().join(name);
    Ok(dir.is_dir().then_some(dir))
}

/// Create the Tera engine for a generation run: embedded built-ins first,
/// then the selected design-system pack's template overrides, then the
/// project's template override dirs. Later layers shadow earlier ones, so
/// precedence is project template-dir > pack templates > built-ins.
pub fn create_tera_for_run(design_system: Option<&str>, override_dirs: &[&Path]) -> Result<Tera> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(name) = design_system.filter(|name| !name.is_empty())
        && let Some(dir) = built_in_pack_template_dir(name)?
    {
        dirs.push(dir);
    }
    dirs.extend(override_dirs.iter().map(|p| p.to_path_buf()));
    let refs: Vec<&Path> = dirs.iter().map(|p| p.as_path()).collect();
    create_tera_with_overrides(&refs)
}

fn snake_case_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("snake_case filter expects a string"))?;
    Ok(tera::Value::from(codegraph_naming::to_snake_case(s)))
}

fn upper_camel_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("upper_camel filter expects a string"))?;
    let stripped = codegraph_naming::strip_suffix(s, "Type");
    Ok(tera::Value::from(codegraph_naming::to_pascal_case(
        &stripped,
    )))
}

/// snake_case → lowerCamelCase, matching serde's `rename_all = "camelCase"`
/// semantics. Used for request-DTO serde aliases under camel key casing
/// (issue #554).
fn lower_camel_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("lower_camel filter expects a string"))?;
    let pascal: String = s
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect();
    let mut chars = pascal.chars();
    let camel = match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => pascal,
    };
    Ok(tera::Value::from(camel))
}

fn pascal_case_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("pascal_case filter expects a string"))?;
    Ok(tera::Value::from(codegraph_naming::to_pascal_case(s)))
}

fn kebab_case_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("kebab_case filter expects a string"))?;
    Ok(tera::Value::from(codegraph_naming::to_kebab_case(s)))
}

fn truncate_pg_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("truncate_pg filter expects a string"))?;
    Ok(tera::Value::from(codegraph_naming::truncate_pg_identifier(
        s,
    )))
}

fn pluralize_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("pluralize filter expects a string"))?;
    // Simple pluralization: add 's' unless already ends with 's'
    let plural = if s.ends_with('s') {
        format!("{}es", s)
    } else if s.ends_with('y') && !s.ends_with("ey") && !s.ends_with("ay") && !s.ends_with("oy") {
        format!("{}ies", &s[..s.len() - 1])
    } else {
        format!("{}s", s)
    };
    Ok(tera::Value::from(plural))
}

/// Strip surrounding double-quotes from a PostgreSQL identifier.
/// Used in constraint names where quoted column names (e.g. `"language"`)
/// must appear without quotes (e.g. `fk_table_language` not `fk_table_"language"`).
fn strip_pg_quotes_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("strip_pg_quotes filter expects a string"))?;
    let stripped = s.replace('"', "");
    Ok(tera::Value::from(stripped))
}

/// Double-quote a PostgreSQL identifier if it is a reserved word.
/// E.g. `order` → `"order"`, `candidate` → `candidate`.
fn quote_pg_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("quote_pg filter expects a string"))?;
    Ok(tera::Value::from(codegraph_naming::quote_pg_column(s)))
}

fn dollar_quote_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("dollar_quote filter expects a string"))?;
    // Use single-quote escaping instead of dollar-quoting.
    // Supabase CLI's migration runner mishandles $$$$ (empty dollar-quoted strings),
    // causing INSERT statements in codelist migrations to silently fail.
    let escaped = s.replace('\'', "''");
    Ok(tera::Value::from(format!("'{}'", escaped)))
}

/// Escape prose for interpolation into a JS/TS **template literal** (issue
/// #560): backslashes double first, then backticks and `${` sequences — the
/// unescaped forms are a js_parse_error (backtick) or an unintended
/// interpolation (`${`). Doc comments and other model prose reaching
/// `` `{{ x | js_template_literal }}` `` sites must go through this.
fn js_template_literal_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let s = value
        .as_str()
        .ok_or_else(|| tera::Error::message("js_template_literal filter expects a string"))?;
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            '$' if chars.peek() == Some(&'{') => {
                out.push_str("\\${");
                chars.next();
            }
            _ => out.push(ch),
        }
    }
    Ok(tera::Value::from(out))
}

/// Keeps model-authored prose inside a comment when it spans lines (issue
/// #604): `/// {{ x.description | rust_doc(prefix="/// ") }}`. The
/// template's literal text before the expression is the FIRST line's
/// prefix; `prefix` is written before every continuation line (an empty
/// continuation line gets `prefix` with its trailing whitespace trimmed;
/// trailing `'\r'` is trimmed). Single-line and non-string values pass
/// through unchanged, so existing output is byte-identical. Works for any
/// line-comment syntax (`///`, `//!`, `//` in Rust, proto, TS).
fn rust_doc_filter(
    value: &tera::Value,
    kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let prefix: &str = kwargs.must_get("prefix")?;
    // Non-strings (an absent `Option` renders as null) and single-line
    // strings pass through untouched — rendering is exactly as before.
    let Some(s) = value.as_str() else {
        return Ok(value.clone());
    };
    if !s.contains('\n') {
        return Ok(value.clone());
    }
    let mut lines = s.split('\n');
    let first = lines.next().unwrap_or_default();
    let first = first.strip_suffix('\r').unwrap_or(first);
    let rest = crate::code_writer::doc_comment_lines(prefix, &lines.collect::<Vec<_>>().join("\n"));
    Ok(tera::Value::from(format!("{first}\n{rest}")))
}

/// `{{ text | rust_str }}`: a Rust string literal, quotes included.
fn rust_str_filter(
    value: &tera::Value,
    _kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let text = value
        .as_str()
        .ok_or_else(|| tera::Error::message("rust_str takes a string"))?;
    Ok(tera::Value::from(format!("{text:?}")))
}

/// `{{ field | garde_attr(optional=true) }}`: the request-DTO field's
/// `#[garde(...)]` attribute carrying every declared constraint (issue
/// #1044, `validation::garde`). `optional` says the field renders as
/// `Option<..>`. A pattern the generated service could not compile fails the
/// render, naming the field.
fn garde_attr_filter(
    value: &tera::Value,
    kwargs: tera::Kwargs,
    _state: &tera::State,
) -> tera::TeraResult<tera::Value> {
    let optional: bool = kwargs.get("optional")?.unwrap_or(false);
    let json = serde_json::to_value(value)
        .map_err(|e| tera::Error::message(format!("garde_attr: {e}")))?;
    let field: crate::validation::garde::GardeField = serde_json::from_value(json)
        .map_err(|e| tera::Error::message(format!("garde_attr: {e}")))?;
    crate::validation::garde::garde_attribute(&field, optional)
        .map(tera::Value::from)
        .map_err(tera::Error::message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #718: the templates the build script actually embeds, as
    /// repo-relative paths — the same walk `build.rs` performs, restricted to
    /// `.tera` files and EXCLUDING `templates/ifml/packs/` (design-system
    /// packs are resolved from disk on demand, never embedded).
    fn template_files_on_disk() -> Vec<String> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let packs = std::path::Path::new("ifml").join("packs");
        let mut out: Vec<String> = walkdir::WalkDir::new(&root)
            .follow_links(true)
            .into_iter()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_file())
            .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("tera"))
            .filter_map(|entry| {
                entry
                    .path()
                    .strip_prefix(&root)
                    .ok()
                    .map(std::path::Path::to_path_buf)
            })
            .filter(|relative| !relative.starts_with(&packs))
            .map(|relative| {
                format!(
                    "templates/{}",
                    relative.to_string_lossy().replace('\\', "/")
                )
            })
            .collect();
        out.sort();
        out
    }

    /// The #718 acceptance pin: cargo is told to re-run the embed for every
    /// template FILE, so an in-place content edit of an existing `.tera`
    /// invalidates the crate. Before the fix the build script watched only
    /// `templates/`, which on some filesystems does not move when a file's
    /// CONTENT changes (the parent directory's mtime is untouched by an
    /// in-place rewrite) — and a stale embed turns every local mutation
    /// experiment into a false green.
    ///
    /// This pin fails without the fix: the build script emits no manifest, so
    /// `CODEGRAPH_TEMPLATE_WATCH` is absent. It also fails if a template is
    /// added to the tree without being watched.
    #[test]
    fn every_embedded_template_is_watched_for_content_changes() {
        let raw = option_env!("CODEGRAPH_TEMPLATE_WATCH").unwrap_or_else(|| {
            panic!(
                "the build script must emit a per-file `cargo:rerun-if-changed` manifest \
                 (issue #718): without it an in-place `.tera` content edit can leave the \
                 embedded template bytes stale on a local run. On a pre-#718 checkout, \
                 `touch crates/codegraph-generate/build.rs` forces the re-embed."
            )
        });
        let watched: Vec<&str> = raw.split(',').filter(|path| !path.is_empty()).collect();

        let mut duplicates: Vec<&str> = Vec::new();
        for (index, path) in watched.iter().enumerate() {
            if watched[..index].contains(path) {
                duplicates.push(path);
            }
        }
        assert!(
            duplicates.is_empty(),
            "the rerun-if-changed manifest repeats {duplicates:?}"
        );

        for path in &watched {
            assert!(
                path.starts_with("templates/"),
                "every directive is package-relative (`build.rs` cwd is the crate root): {path}"
            );
            let absolute = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
            assert!(
                absolute.is_file(),
                "the manifest names a template that is not on disk: {path}"
            );
            assert!(
                !path.starts_with("templates/ifml/packs/"),
                "design-system packs resolve from disk and must not be watched as embeds: {path}"
            );
        }

        let disk = template_files_on_disk();
        let watched: Vec<String> = watched.into_iter().map(str::to_string).collect();
        let missing: Vec<&String> = disk.iter().filter(|p| !watched.contains(p)).collect();
        let extra: Vec<&String> = watched.iter().filter(|p| !disk.contains(p)).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "every `.tera` on disk must be watched for content changes (issue #718) — \
             a template missing here can be embedded stale; an extra entry names a \
             file the embed does not carry.\n\
             unwatched templates: {missing:?}\n\
             watch entries with no file: {extra:?}"
        );
        assert!(
            !disk.is_empty(),
            "the walk found no templates — the pin would be vacuous"
        );
    }

    /// Companion pin for the one link the coverage test cannot see: the
    /// manifest is *built* from the walked set, so deleting the
    /// `cargo:rerun-if-changed` loop while keeping the manifest would still
    /// pass [`every_embedded_template_is_watched_for_content_changes`]. Cargo
    /// gives a build script no way to be asked what it printed, so this check
    /// is source-level: the per-file directive must still be emitted from the
    /// list the manifest publishes. Deleting either the loop or the manifest
    /// line fails here; changing the directive spelling fails at the coverage
    /// test above.
    #[test]
    fn the_build_script_emits_the_watch_manifest_it_publishes() {
        let build_rs = include_str!("../build.rs");
        assert!(
            build_rs.contains("for path in &watched"),
            "build.rs must emit one directive per watched path (issue #718) — the \
             manifest alone does not tell cargo anything"
        );
        assert!(
            build_rs.contains("cargo:rerun-if-changed={path}"),
            "build.rs must print a per-file `cargo:rerun-if-changed` directive \
             (issue #718)"
        );
        assert!(
            build_rs.contains("cargo:rustc-env=CODEGRAPH_TEMPLATE_WATCH"),
            "build.rs must publish the manifest the coverage pin reads (issue #718)"
        );
    }

    #[test]
    fn js_template_literal_filter_escapes_backtick_dollar_and_backslash() {
        let mut tera = Tera::default();
        register_filters(&mut tera);
        tera.add_raw_template("t", "{{ prose | js_template_literal }}")
            .unwrap();
        let ctx = tera::Context::from_serialize(&serde_json::json!({
            "prose": "issued (`idNumber`, not `number`) — C:\\path and ${interp} but $ alone stays"
        }))
        .unwrap();
        let out = tera.render("t", &ctx).unwrap();
        assert_eq!(
            out,
            "issued (\\`idNumber\\`, not \\`number\\`) — C:\\\\path and \\${interp} but $ alone stays"
        );
    }

    #[test]
    fn rust_doc_filter_prefixes_continuation_lines() {
        let mut tera = Tera::default();
        register_filters(&mut tera);
        tera.add_raw_template("t", "    /// {{ d | rust_doc(prefix=\"    /// \") }}")
            .unwrap();
        let render = |d: &str| {
            let ctx = tera::Context::from_serialize(&serde_json::json!({ "d": d })).unwrap();
            tera.render("t", &ctx).unwrap()
        };
        assert_eq!(render("one line"), "    /// one line");
        assert_eq!(
            render("first\r\n\nthird"),
            "    /// first\n    ///\n    /// third"
        );
    }

    #[test]
    fn rust_str_filter_writes_a_literal() {
        let mut tera = Tera::default();
        register_filters(&mut tera);
        tera.add_raw_template("t", "{{ d | rust_str }}").unwrap();
        let ctx =
            tera::Context::from_serialize(&serde_json::json!({ "d": "a \"b\"\n\\c ā" })).unwrap();
        assert_eq!(tera.render("t", &ctx).unwrap(), r#""a \"b\"\n\\c ā""#);
    }

    /// Render the IFML layout template with a minimal shell context — the
    /// smallest template whose pack override proves the merge precedence.
    fn render_layout(tera: &Tera) -> String {
        let ctx = tera::Context::from_serialize(&serde_json::json!({
            "shell": {
                "import": { "export_name": "Nav", "import_path": "$lib/Nav.svelte" },
                "testid": null,
                "items": [{ "label": "Home", "href_attr": "href={/}" }]
            }
        }))
        .expect("test shell context serializes");
        tera.render("ifml/svelte/layout.tera", &ctx)
            .expect("layout template renders")
    }

    #[test]
    fn built_in_pack_template_dir_resolves_shipped_shadcn_svelte_dir() {
        let dir = built_in_pack_template_dir("shadcn-svelte")
            .expect("known pack resolves")
            .expect("shadcn-svelte ships template overrides");
        assert!(dir.is_dir(), "template dir must exist on disk: {dir:?}");
        assert!(dir.join("ifml/svelte/layout.tera").is_file());
    }

    #[test]
    fn built_in_pack_template_dir_unknown_pack_is_an_error() {
        let err = built_in_pack_template_dir("material").expect_err("unknown pack must error");
        assert!(
            err.to_string()
                .contains("unknown IFML design system pack \"material\""),
            "{err}"
        );
    }

    #[test]
    fn pack_templates_apply_without_project_overrides() {
        let tera = create_tera_for_run(Some("shadcn-svelte"), &[]).unwrap();
        assert!(
            render_layout(&tera).contains("data-slot=\"navigation-menu\""),
            "pack override must shadow the built-in layout"
        );
    }

    #[test]
    fn no_pack_selection_renders_builtin_layout() {
        let tera = create_tera_for_run(None, &[]).unwrap();
        assert!(
            !render_layout(&tera).contains("data-slot"),
            "built-in layout must stay pack-free"
        );
    }

    #[test]
    fn pack_beats_builtin_and_project_dir_beats_pack() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join("ifml/svelte")).unwrap();
        std::fs::write(
            project.path().join("ifml/svelte/layout.tera"),
            "PROJECT {{ shell.import.export_name }}",
        )
        .unwrap();

        let tera = create_tera_for_run(Some("shadcn-svelte"), &[project.path()]).unwrap();
        let out = render_layout(&tera);
        assert!(out.contains("PROJECT"), "project override must win: {out}");
        assert!(
            !out.contains("data-slot"),
            "pack template must not leak past the project override: {out}"
        );
    }

    #[test]
    fn unknown_design_system_is_an_error_in_create_tera_for_run() {
        assert!(create_tera_for_run(Some("material"), &[]).is_err());
    }

    #[test]
    fn empty_design_system_string_means_no_pack() {
        let tera = create_tera_for_run(Some(""), &[]).unwrap();
        assert!(!render_layout(&tera).contains("data-slot"));
    }
}
