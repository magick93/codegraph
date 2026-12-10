//! The `codegraph.types/1` view: codelists and the shared vocabulary.

use serde::{Deserialize, Serialize};

use super::{ViewName, view_id};
use crate::types::{CodeList, EnumValue};

/// The `codegraph.types/1` view document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypesView {
    pub view: String,
    pub codelists: Vec<ViewCodelist>,
}

/// A codelist and its values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewCodelist {
    pub id: String,
    pub name: ViewName,
    pub values: Vec<ViewCodelistValue>,
}

/// One codelist value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewCodelistValue {
    pub code: String,
    pub name: ViewName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl TypesView {
    pub const VIEW: &'static str = "codegraph.types/1";
}

/// Build the types view from codelists and their values, in sort order.
pub fn types_view<'a>(
    codelists: impl IntoIterator<Item = (&'a CodeList, &'a [EnumValue])>,
) -> TypesView {
    TypesView {
        view: TypesView::VIEW.into(),
        codelists: codelists
            .into_iter()
            .map(|(codelist, values)| codelist_view(codelist, values))
            .collect(),
    }
}

fn codelist_view(codelist: &CodeList, values: &[EnumValue]) -> ViewCodelist {
    let mut name = ViewName::from_identifier(&codelist.name);
    if let Some(table) = &codelist.table_name {
        name = name.with_physical(table.clone());
    }
    let mut sorted: Vec<&EnumValue> = values.iter().collect();
    sorted.sort_by_key(|value| value.sort_order);
    ViewCodelist {
        id: view_id("codelist", &[&codelist.name]),
        name,
        values: sorted
            .into_iter()
            .map(|value| {
                let mut name = ViewName::from_identifier(&value.value);
                if let Some(display) = &value.display_name {
                    name = name.with_display(display.clone());
                }
                ViewCodelistValue {
                    code: value.value.clone(),
                    name,
                    description: None,
                }
            })
            .collect(),
    }
}
