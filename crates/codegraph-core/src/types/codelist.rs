use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeList {
    pub name: String,
    pub description: Option<String>,
    /// A table name the model declares (or a suffix-stripped one): kept
    /// only when it differs from the name the Postgres realisation derives
    /// from [`CodeList::name`] (issue #1010, M3e).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_name: Option<String>,
    pub render_as: String,
}

impl CodeList {
    /// The Postgres table name: the declared [`CodeList::table_name`], or
    /// realised from [`CodeList::name`].
    pub fn pg_table_name(&self) -> String {
        use codegraph_targets::TargetRealization;
        self.table_name.clone().unwrap_or_else(|| {
            codegraph_targets::Postgres.name(
                &codegraph_targets::NameTokens::from_identifier(&self.name),
                codegraph_targets::NameKind::Table,
            )
        })
    }

    /// Drop a declared table name equal to the realised one.
    pub fn normalized(mut self) -> Self {
        if let Some(declared) = self.table_name.take()
            && !declared.is_empty()
            && declared != self.pg_table_name()
        {
            self.table_name = Some(declared);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnumValue {
    pub value: String,
    pub display_name: Option<String>,
    pub sort_order: i32,
}
