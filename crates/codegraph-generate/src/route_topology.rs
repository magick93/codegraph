//! Where an entity's routes mount: its role, its parents and their segments.
//!
//! The router decides which entity nests under which. Every other plane that
//! addresses a route (handlers and their OpenAPI paths, workflow actions,
//! service operations, contracts, media, UI pages) must name the same path, so
//! the rule lives here once:
//!
//! - [`NestingRules::parent_of`] is the rule itself. The router applies it to
//!   the entities it mounts.
//! - [`RouteTopology::resolve`] applies it to one entity from the graph, hop by
//!   hop up to the domain level.

use std::collections::{HashMap, HashSet};

use codegraph_config::{DomainConfig, EntityConfig};
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{ParentCandidate, SchemaNode};

use crate::api::api_model::resolve_path_segment_with_config;
use crate::api::router::{param_name_from_path_segment, strip_suffix};
use crate::ddd::aggregate::AuthoredBoundaryIndex;
use crate::error::Result;

/// The role of an entity mounted at the domain level.
pub const ROOT: &str = "root";
/// The role of an entity mounted under its parent.
pub const CHILD: &str = "child";

/// Which declaration nests an entity, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NestingSource {
    /// An authored `.ddd` aggregate boundary (issue #666).
    Authored,
    /// `role = "child"` with `parent` in domains.toml.
    Config,
    /// The graph's parent candidate at this position.
    Graph(usize),
}

/// One step up the route: the parent an entity nests under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentHop {
    pub parent_title: String,
    /// The child's column holding the parent id.
    pub fk_column: String,
    pub source: NestingSource,
}

/// The inputs of the nesting rule for one domain.
pub struct NestingRules<'a> {
    pub config: &'a DomainConfig,
    pub domain: &'a str,
    pub authored: &'a AuthoredBoundaryIndex,
    pub candidates: &'a [ParentCandidate],
}

impl<'a> NestingRules<'a> {
    fn entity_config(&self, title: &str) -> Option<&'a EntityConfig> {
        self.config
            .domains
            .get(self.domain)
            .and_then(|domain| domain.get_entity_config(title))
    }

    /// The role before nesting: the configured one, else [`ROOT`]. A class an
    /// authored membership proves an aggregate root is never a child.
    pub fn declared_role(&self, title: &str) -> &'a str {
        let role = self
            .entity_config(title)
            .and_then(|config| config.role.as_deref())
            .unwrap_or(ROOT);
        if role == CHILD && self.authored.proven_root(title) {
            ROOT
        } else {
            role
        }
    }

    /// The parent `title` nests under. `mounted` tells whether the router
    /// mounts a parent; one it does not mount falls through to the next
    /// declaration. An entity without a non-root role nests only through an
    /// authored boundary: a graph reference alone never moves its routes.
    pub fn parent_of(&self, title: &str, mounted: impl Fn(&str) -> bool) -> Option<ParentHop> {
        let usable = |parent: &str| parent != title && mounted(parent);
        if let Some(parent) = self.authored.routing_parent(title, self.domain)
            && let Some(fk_column) = self.authored_fk_column(title, parent)
            && usable(parent)
        {
            return Some(ParentHop {
                parent_title: parent.to_string(),
                fk_column,
                source: NestingSource::Authored,
            });
        }
        let role = self.declared_role(title);
        if role == ROOT {
            return None;
        }
        if role == CHILD
            && let Some(parent) = self.configured_parent(title)
            && usable(parent)
        {
            return Some(ParentHop {
                parent_title: parent.to_string(),
                fk_column: self.configured_fk_column(title, parent),
                source: NestingSource::Config,
            });
        }
        self.candidates
            .iter()
            .enumerate()
            .find(|(_, candidate)| {
                candidate.child_title == title && usable(&candidate.parent_title)
            })
            .map(|(position, candidate)| ParentHop {
                parent_title: candidate.parent_title.clone(),
                fk_column: self.candidate_fk_column(title, candidate),
                source: NestingSource::Graph(position),
            })
    }

    /// Every parent [`Self::parent_of`] may consider for `title`.
    fn considered_parents(&self, title: &str) -> Vec<&str> {
        self.authored
            .routing_parent(title, self.domain)
            .into_iter()
            .chain(self.configured_parent(title))
            .chain(
                self.candidates
                    .iter()
                    .filter(|candidate| candidate.child_title == title)
                    .map(|candidate| candidate.parent_title.as_str()),
            )
            .collect()
    }

    fn configured_parent(&self, title: &str) -> Option<&'a str> {
        self.entity_config(title)
            .and_then(|config| config.parent.as_deref())
    }

    /// `parent_ref` names the column whichever declaration nests the entity.
    fn parent_ref(&self, title: &str) -> Option<String> {
        self.entity_config(title)
            .and_then(|config| config.parent_ref.clone())
    }

    fn configured_fk_column(&self, title: &str, parent: &str) -> String {
        self.parent_ref(title).unwrap_or_else(|| {
            let parent = strip_suffix(parent, &self.config.defaults.type_suffix);
            format!("{}_id", codegraph_naming::to_snake_case(parent))
        })
    }

    fn candidate_fk_column(&self, title: &str, candidate: &ParentCandidate) -> String {
        self.parent_ref(title).unwrap_or_else(|| {
            crate::fk_column_for_candidate(candidate, &self.config.defaults.type_suffix)
        })
    }

    /// `None` when nothing links the member to its authored root.
    fn authored_fk_column(&self, title: &str, parent: &str) -> Option<String> {
        self.parent_ref(title).or_else(|| {
            self.candidates
                .iter()
                .find(|c| c.child_title == title && c.parent_title == parent)
                .map(|c| crate::fk_column_for_candidate(c, &self.config.defaults.type_suffix))
        })
    }
}

/// An ancestor in an entity's route.
#[derive(Debug, Clone)]
pub struct RouteAncestor {
    pub title: String,
    /// `false` for a value object or codelist, which the router mounts too.
    pub is_entity: bool,
    pub entity_name: String,
    pub module_name: String,
    pub path_segment: String,
    /// The path parameter carrying this ancestor's id.
    pub param_name: String,
    /// The column of the entity below holding this ancestor's id.
    pub fk_column: String,
}

/// How the walk up from an entity ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainEnd {
    /// At the domain level.
    Mounted,
    /// At an entity with a non-root role and no mounted parent: the router
    /// mounts no route for it, nor for anything nested in it.
    Unmounted {
        title: String,
        role: String,
        configured_parent: Option<String>,
        candidate: Option<String>,
    },
    /// At a parent already in the chain.
    Cycle(String),
}

/// The route position of one entity.
#[derive(Debug, Clone)]
pub struct RouteTopology {
    /// [`CHILD`] when the entity nests, else its declared role.
    pub role: String,
    /// The ancestors, nearest first.
    pub ancestors: Vec<RouteAncestor>,
    pub end: ChainEnd,
    /// See [`Self::named_parent`].
    stand_in: Option<RouteAncestor>,
}

impl RouteTopology {
    /// Resolve where the router mounts `title`.
    ///
    /// # Errors
    ///
    /// A failed graph read.
    pub async fn resolve(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        domain: &str,
        title: &str,
        candidates: &[ParentCandidate],
    ) -> Result<Self> {
        let authored = AuthoredBoundaryIndex::from_graph(db, &config.defaults.type_suffix).await;
        let rules = NestingRules {
            config,
            domain,
            authored: &authored,
            candidates,
        };

        let mut ancestors: Vec<RouteAncestor> = Vec::new();
        let mut visited = HashSet::from([title.to_string()]);
        let mut current = title.to_string();
        let end = loop {
            let mut mounted: HashMap<String, SchemaNode> = HashMap::new();
            for parent in rules.considered_parents(&current) {
                if !mounted.contains_key(parent)
                    && let Some(schema) = mounted_schema(db, config, domain, parent).await?
                {
                    mounted.insert(parent.to_string(), schema);
                }
            }
            let Some(hop) = rules.parent_of(&current, |parent| mounted.contains_key(parent)) else {
                break rules.unparented(&current);
            };
            if !visited.insert(hop.parent_title.clone()) {
                break ChainEnd::Cycle(hop.parent_title);
            }
            let schema = &mounted[&hop.parent_title];
            let path_segment = resolve_path_segment_with_config(
                rules.entity_config(&hop.parent_title),
                schema,
                config,
            );
            ancestors.push(RouteAncestor {
                title: hop.parent_title.clone(),
                is_entity: schema.is_entity,
                entity_name: schema.rust_type_name(),
                module_name: schema.pg_table_name(),
                param_name: param_name_from_path_segment(&path_segment),
                path_segment,
                fk_column: hop.fk_column,
            });
            current = hop.parent_title;
        };

        let role = if ancestors.is_empty() {
            rules.declared_role(title)
        } else {
            CHILD
        };
        let stand_in = (ancestors.is_empty() && role == CHILD)
            .then(|| rules.stand_in_parent(title))
            .flatten();
        Ok(Self {
            role: role.to_string(),
            ancestors,
            end,
            stand_in,
        })
    }

    #[must_use]
    pub fn is_child(&self) -> bool {
        self.role == CHILD
    }

    #[must_use]
    pub fn parent(&self) -> Option<&RouteAncestor> {
        self.ancestors.first()
    }

    #[must_use]
    pub fn grandparent(&self) -> Option<&RouteAncestor> {
        self.ancestors.get(1)
    }

    /// The parent the generated handler names. For a child whose configured
    /// parent is not mounted this is a stand-in spelled from the configured
    /// name: the handler still compiles, though no router mounts it.
    #[must_use]
    pub fn named_parent(&self) -> Option<&RouteAncestor> {
        self.parent().or(self.stand_in.as_ref())
    }

    /// How many ancestor ids a handler extracts from the path. Handlers bind a
    /// parent and a grandparent at most.
    #[must_use]
    pub fn path_params(&self) -> usize {
        if self.is_child() {
            self.ancestors.len().clamp(1, 2)
        } else {
            0
        }
    }
}

impl NestingRules<'_> {
    /// The configured parent of `title`, spelled from its name alone.
    fn stand_in_parent(&self, title: &str) -> Option<RouteAncestor> {
        let parent = self.configured_parent(title)?;
        let name = strip_suffix(parent, &self.config.defaults.type_suffix);
        let path_segment = codegraph_naming::to_kebab_case(name);
        Some(RouteAncestor {
            title: parent.to_string(),
            is_entity: false,
            entity_name: name.to_string(),
            module_name: codegraph_naming::to_snake_case(name),
            param_name: param_name_from_path_segment(&path_segment),
            path_segment,
            fk_column: self.configured_fk_column(title, parent),
        })
    }

    /// Why the walk stops at an entity without a parent.
    fn unparented(&self, title: &str) -> ChainEnd {
        let role = self.declared_role(title);
        if role == ROOT {
            return ChainEnd::Mounted;
        }
        ChainEnd::Unmounted {
            title: title.to_string(),
            role: role.to_string(),
            configured_parent: self.configured_parent(title).map(str::to_string),
            candidate: self
                .candidates
                .iter()
                .find(|candidate| candidate.child_title == title)
                .map(|candidate| candidate.parent_title.clone()),
        }
    }
}

/// The schema of `title` when the router of `domain` mounts it: a generated
/// entity of the domain (see `ordering::compute_generation_order`) whose
/// generation mode emits routes.
async fn mounted_schema(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    title: &str,
) -> Result<Option<SchemaNode>> {
    let entry = config.domains.get(domain);
    let mode = entry
        .and_then(|entry| entry.get_entity_config(title))
        .and_then(|entity| entity.generation_mode.as_deref())
        .unwrap_or(&config.defaults.generation_mode);
    if mode == "handler_only" || mode == "ddd_only" {
        return Ok(None);
    }
    let left_out = entry.is_some_and(|entry| {
        entry
            .exclude
            .iter()
            .chain(&entry.force_value_objects)
            .any(|excluded| excluded == title)
    });
    if left_out {
        return Ok(None);
    }
    Ok(db
        .get_schema_in_domain(title, domain)
        .await?
        .filter(|schema| {
            !schema.pg_table_name().is_empty()
                && schema.parent_schema.is_none()
                && !schema.is_register_class()
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::mock::MockEngine;
    use codegraph_core::types::DetectionSource;

    fn config(entities: &str) -> DomainConfig {
        toml::from_str(&format!(
            "[defaults]\noperations = [\"read\"]\n\n[domains.hr]\nlabel = \"HR\"\n\
             schema_dir = \"hr\"\npostgres_schema = \"hr\"\n\n{entities}"
        ))
        .unwrap()
    }

    fn engine() -> MockEngine {
        let schema = crate::ifml::api_paths::tests::schema;
        MockEngine::builder()
            .with_schema(schema("Company", "hr", true))
            .with_schema(schema("Team", "hr", true))
            .with_schema(schema("Member", "hr", true))
            .with_schema(schema("Bank", "finance", true))
            .build()
    }

    fn candidate(parent: &str, child: &str) -> ParentCandidate {
        ParentCandidate {
            parent_title: parent.into(),
            child_title: child.into(),
            field_name: "members".into(),
            source: DetectionSource::ArrayItems,
        }
    }

    async fn topology(entities: &str, candidates: &[ParentCandidate]) -> RouteTopology {
        RouteTopology::resolve(&engine(), &config(entities), "hr", "Member", candidates)
            .await
            .unwrap()
    }

    const CHILD_OF_TEAM: &str =
        "[domains.hr.entity_config.Member]\nrole = \"child\"\nparent = \"Team\"\n";

    #[tokio::test]
    async fn a_graph_candidate_alone_nests_nothing() {
        let route = topology("", &[candidate("Team", "Member")]).await;
        assert_eq!((route.role.as_str(), route.path_params()), (ROOT, 0));
        assert_eq!(route.end, ChainEnd::Mounted);
    }

    #[tokio::test]
    async fn the_parent_keeps_its_configured_segment() {
        let entities =
            format!("{CHILD_OF_TEAM}[domains.hr.entity_config.Team]\npath_segment = \"squads\"\n");
        let route = topology(&entities, &[]).await;
        let parent = route.parent().unwrap();
        assert_eq!(parent.path_segment, "squads");
        assert_eq!(parent.param_name, "squad_id");
        assert_eq!(parent.fk_column, "team_id");
        assert_eq!(route.path_params(), 1);
    }

    /// Company contains Team, but Team has no role: the router mounts it at
    /// the domain level, so a member's route carries one ancestor id.
    #[tokio::test]
    async fn a_contained_parent_without_a_role_is_the_top() {
        let route = topology(CHILD_OF_TEAM, &[candidate("Company", "Team")]).await;
        assert_eq!(route.ancestors.len(), 1);
        assert_eq!(route.path_params(), 1);
    }

    #[tokio::test]
    async fn ancestors_are_nearest_first() {
        let entities = format!(
            "{CHILD_OF_TEAM}[domains.hr.entity_config.Team]\nrole = \"child\"\nparent = \"Company\"\n"
        );
        let route = topology(&entities, &[]).await;
        let titles: Vec<_> = route.ancestors.iter().map(|a| a.title.as_str()).collect();
        assert_eq!(titles, ["Team", "Company"]);
        assert_eq!(route.path_params(), 2);
    }

    /// A stale configured parent falls through to the first mounted candidate.
    #[tokio::test]
    async fn an_unmounted_configured_parent_falls_through_to_the_graph() {
        let entities = CHILD_OF_TEAM.replace("Team", "Squad");
        let candidates = [candidate("Bank", "Member"), candidate("Team", "Member")];
        let route = topology(&entities, &candidates).await;
        assert_eq!(route.parent().unwrap().title, "Team");
    }

    #[tokio::test]
    async fn a_child_without_a_mounted_parent_is_reported_and_still_named() {
        let route = topology(&CHILD_OF_TEAM.replace("Team", "PaySquad"), &[]).await;
        assert!(route.parent().is_none() && route.is_child());
        assert_eq!(
            route.end,
            ChainEnd::Unmounted {
                title: "Member".into(),
                role: CHILD.into(),
                configured_parent: Some("PaySquad".into()),
                candidate: None,
            }
        );
        assert_eq!(route.named_parent().unwrap().path_segment, "pay-squad");
        assert_eq!(route.path_params(), 1);
    }

    #[tokio::test]
    async fn a_cycle_ends_the_chain() {
        let entities = format!(
            "{CHILD_OF_TEAM}[domains.hr.entity_config.Team]\nrole = \"child\"\nparent = \"Member\"\n"
        );
        let route = topology(&entities, &[]).await;
        assert_eq!(route.end, ChainEnd::Cycle("Member".into()));
        assert_eq!(route.ancestors.len(), 1);
    }
}
