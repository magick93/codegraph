//! The IFML e2e generator (issue #317 module split): per-view spec
//! assembly, POM emission (kernel + page classes), stale-file cleanup, and
//! the Playwright harness scaffold.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::GenerationEntry;
use crate::ProjectConfig;
use crate::error::Result;
use crate::project_config::DtoKeyCasing;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use crate::ux::plan::UxPlan;
use async_trait::async_trait;
use codegraph_config::ux::UxRules;
use codegraph_config::{DomainConfig, IfmlComponentMappings};
use codegraph_core::traits::GraphQuerier;
use codegraph_naming::to_kebab_case;

use super::super::context::{IfmlComponent, IfmlModel, IfmlViewContainer};
use super::super::querier::{IfmlGraphQuerier, IfmlQuerier};
use super::super::route_generator::denial_target;
use super::super::selectors::ComponentSelectors;
use super::auth::{AuthTestSpec, PersonaSpec, ShellNavJourney, WorkflowJourney};
use super::pom::{ViewPom, pom_file_set};
use super::render::{
    package_json, playwright_config, render_action_spec, render_machine_spec, render_spec,
    render_ux_spec, render_workflow_spec,
};
use super::spec_payload::{UxViewTest, ViewJourney, ViewTestSpec, WorkflowTest};
use super::ux_plans::build_ux_plans;

/// Global generator emitting IFML-driven Playwright E2E specs.
///
/// One spec file per view container under `{fw}/tests/ifml/{view-kebab}.spec.ts`,
/// with test kinds selected by what the model supports:
///
/// - render (always): goto the view route, expect the heading + primary
///   component testid.
/// - click-through (schema-backed API required): seed a fixture entity via the
///   API, click a row, assert the navigation-flow target URL with the
///   parameter bindings substituted.
/// - form validation negative (typed form spec with required fields): submit
///   empty, assert the input is in the invalid state.
/// - form CRUD round trip (schema-backed API + save navigation): create a
///   fixture, load the edit form, submit a modified value, assert the save
///   navigation and API persistence.
///
/// API-dependent kinds are skipped when the bound entity has no schema in the
/// graph (e.g. `ifml-generate` without `--schemas`), so a schema-less run
/// emits render tests only.
///
/// Since #317 every spec kind drives the view through the emitted POM
/// (kernel + per-view page classes under `tests/pages/`), which is emitted
/// on the same spec-infra gate: whenever any spec is emitted.
///
/// With `project.codegen.ifml_e2e_auth` (issue #463) the generator
/// additionally emits the test-side auth bootstrap —
/// `tests/e2e/auth.setup.ts` (per-persona API-key provisioning), the
/// `tests/e2e/personas.ts` fixtures, the `{view}.auth.spec.ts` family, the
/// `tests/journeys/*.journey.spec.ts` specs, and the extended POM surface
/// (`{comp}DeleteViaMenu`/`press{Comp}Cancel`) — and moves the persona
/// coverage out of the base specs' inline `addInitScript` blocks. Issue
/// #468 W5 extends the same flag-gated family with the navigation
/// journeys (`{view}.journey.spec.ts`: the navigate() graph as chained
/// steps asserting each landing URL + visible surface), the persona
/// gating describes (denied personas hit the redirect AND a hidden
/// surface; skipped with a comment without a differing-access persona
/// pair), and the wizard POM surface (`step(name)` on xor views plus the
/// `journeyTo{Target}` hop methods). Flag off keeps every artifact
/// byte-identical.
pub struct IfmlE2eTestGenerator {
    output_dir: PathBuf,
    framework: String,
    pub(super) mappings: Option<IfmlComponentMappings>,
    /// Integrated mode (issue #468 W1b): the specs share the entity ui
    /// app's playwright run, so the IFML tree moves under `tests/ifml/` —
    /// journeys included — and the auth bootstrap lands in
    /// `tests/ifml/support/` instead of `tests/e2e/` (no collision with the
    /// entity suite's `tests/e2e/fixtures/personas.ts`).
    integrated: bool,
    /// The DTO wire-key casing (#539 follow-through): fixture POST bodies
    /// must match the create/update DTOs' serde contract.
    pub(super) dto_casing: DtoKeyCasing,
    /// API-key authorization modes (issue #635): persona keys are API-key
    /// sessions, so the action-leg planner reads the same policy surface
    /// the handler renders from.
    pub(super) api_key_authz: crate::profile::ApiKeyAuthz,
    /// Required create-body fields the seed projection could not fill
    /// (issue #806). Drained once per run into the run-path WARN and the
    /// emitted `tests/ifml/omitted-specs.md`; interior mutability keeps the
    /// `&self` assembly helpers signature-compatible.
    pub(super) seed_gaps: std::sync::Mutex<Vec<super::fixtures::SeedGap>>,
}

/// Where the auth-bootstrap family lives, relative to the output root.
struct SupportPaths {
    auth_setup: &'static str,
    personas: &'static str,
    /// The import specifier the IFML specs/journeys use for the personas
    /// module (relative to `tests/ifml/`).
    personas_import: &'static str,
}

const STANDALONE_SUPPORT: SupportPaths = SupportPaths {
    auth_setup: "tests/e2e/auth.setup.ts",
    personas: "tests/e2e/personas.ts",
    personas_import: "../e2e/personas",
};

const INTEGRATED_SUPPORT: SupportPaths = SupportPaths {
    auth_setup: "tests/ifml/support/auth.setup.ts",
    personas: "tests/ifml/support/personas.ts",
    personas_import: "./support/personas",
};

impl IfmlE2eTestGenerator {
    pub fn new(output_dir: &Path, framework: &str) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            framework: framework.to_string(),
            mappings: None,
            integrated: false,
            dto_casing: DtoKeyCasing::default(),
            api_key_authz: crate::profile::ApiKeyAuthz::default(),
            seed_gaps: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// The DTO wire-key casing the fixture bodies serialize with (set from
    /// the build plan in the registry).
    pub fn with_dto_casing(mut self, casing: DtoKeyCasing) -> Self {
        self.dto_casing = casing;
        self
    }

    /// Thread the build's API-key authorization modes (issue #635).
    pub fn with_api_key_authz(mut self, authz: crate::profile::ApiKeyAuthz) -> Self {
        self.api_key_authz = authz;
        self
    }

    pub fn with_mappings(mut self, mappings: Option<IfmlComponentMappings>) -> Self {
        self.mappings = mappings;
        self
    }

    /// Integrated mode (issue #468 W1b): journeys co-locate with the specs
    /// under `tests/ifml/` and the auth bootstrap moves to
    /// `tests/ifml/support/`.
    pub fn with_integration(mut self) -> Self {
        self.integrated = true;
        self
    }

    fn support(&self) -> &'static SupportPaths {
        if self.integrated {
            &INTEGRATED_SUPPORT
        } else {
            &STANDALONE_SUPPORT
        }
    }

    /// Journey specs: standalone they live in their own `tests/journeys/`
    /// directory; integrated they join the specs under `tests/ifml/` so the
    /// single ui playwright config's `ifml` project picks them up.
    fn journeys_dir(&self) -> PathBuf {
        if self.integrated {
            self.output_dir.join("tests").join("ifml")
        } else {
            self.output_dir.join("tests").join("journeys")
        }
    }

    pub(super) fn selectors(
        &self,
        vc: &IfmlViewContainer,
        c: &IfmlComponent,
    ) -> ComponentSelectors {
        ComponentSelectors::for_component(self.mappings.as_ref(), &vc.name, c)
    }

    /// Drop every spec whose seed fixture cannot complete (issue #806): a
    /// required create-body field with no seed value/target means the record
    /// cannot be created, so the spec that would open it is omitted — never
    /// emitted as a guaranteed 4xx. The dropped gaps join the run's gap sink
    /// and land in `omitted-specs.md`.
    fn drop_unseedable(&self, families: &mut SpecFamilies<'_>, journeys: &mut JourneySet) {
        fn note(
            gaps: &[super::fixtures::SeedGap],
            sink: &mut Vec<super::fixtures::SeedGap>,
        ) -> bool {
            sink.extend(gaps.iter().cloned());
            gaps.is_empty()
        }
        let mut dropped: Vec<super::fixtures::SeedGap> = Vec::new();
        for spec in &mut families.specs {
            spec.click_throughs
                .retain(|test| note(&test.fixture.gaps, &mut dropped));
            spec.round_trips
                .retain(|test| note(&test.fixture.gaps, &mut dropped));
        }
        families.workflow_specs.retain_mut(|(_, tests)| {
            tests.retain(|test| note(&test.fixture.gaps, &mut dropped));
            !tests.is_empty()
        });
        families
            .ux_specs
            .retain(|(_, test)| note(&test.fixture.gaps, &mut dropped));
        families.action_specs.retain_mut(|spec| {
            spec.tests
                .retain(|test| note(&test.fixture.gaps, &mut dropped));
            !spec.tests.is_empty()
        });
        journeys.workflow_journeys.retain(|journey| {
            journey.gaps.is_empty() || {
                dropped.extend(journey.gaps.iter().cloned());
                false
            }
        });
        journeys.view_journeys.retain(|journey| {
            let mut gaps: Vec<super::fixtures::SeedGap> = Vec::new();
            gaps.extend(
                journey
                    .open_seed
                    .iter()
                    .flat_map(|seed| seed.gaps.iter().cloned()),
            );
            gaps.extend(
                journey
                    .seeds
                    .iter()
                    .flat_map(|seed| seed.gaps.iter().cloned()),
            );
            gaps.is_empty() || {
                dropped.extend(gaps);
                false
            }
        });
        if !dropped.is_empty()
            && let Ok(mut sink) = self.seed_gaps.lock()
        {
            sink.extend(dropped);
        }
    }

    /// Drain, dedupe and report the run's unseedable required fields.
    fn take_seed_gaps(&self) -> Vec<super::fixtures::SeedGap> {
        let mut gaps = self
            .seed_gaps
            .lock()
            .map(|mut sink| std::mem::take(&mut *sink))
            .unwrap_or_default();
        gaps.sort();
        gaps.dedup();
        for gap in &gaps {
            eprintln!("warning: ifml e2e: seed gap — {gap}");
        }
        gaps
    }

    /// The omission manifest: guarded detail/edit views with no seedable
    /// component AND the required create-body fields no seed could fill. It
    /// is written rather than silently dropping the specs.
    fn emit_omitted_specs(
        &self,
        auth: &AuthSpecSet,
        gaps: &[super::fixtures::SeedGap],
        files: &mut Vec<GeneratedFile>,
    ) {
        if auth.omitted.is_empty() && gaps.is_empty() {
            return;
        }
        let mut manifest = String::from("# Omitted IFML specs\n\n");
        if !auth.omitted.is_empty() {
            manifest.push_str(
                "The following guarded detail/edit views emit no auth spec because\n\
                 no schema-backed component could seed the record the id route\n\
                 requires. They are listed here rather than silently dropped.\n\n",
            );
            for (view, reason) in &auth.omitted {
                manifest.push_str(&format!("- `{view}` — {reason}\n"));
            }
            manifest.push('\n');
        }
        if !gaps.is_empty() {
            manifest.push_str(
                "The following required create-body fields have no fixture value, so\n\
                 the specs that seed the affected entity are omitted (issue #806).\n\
                 Each line names the entity, the create-DTO field and the reason.\n\n",
            );
            for gap in gaps {
                manifest.push_str(&format!(
                    "- `{}` / `{}` — {}\n",
                    gap.entity, gap.field, gap.reason
                ));
            }
        }
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("tests")
                .join("ifml")
                .join("omitted-specs.md"),
            content: manifest,
        });
    }
}

#[async_trait]
impl GlobalGenerator for IfmlE2eTestGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::IfmlE2eTest
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        _generation_order: &[GenerationEntry],
        _tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        if self.framework != "svelte" {
            return Ok(vec![]);
        }
        // A generator instance is rebuilt per run, but a caller may generate
        // twice on one instance (tests): never leak gaps across runs.
        if let Ok(mut gaps) = self.seed_gaps.lock() {
            gaps.clear();
        }

        let querier = IfmlGraphQuerier::new(db)
            .with_type_suffix(&config.defaults.type_suffix)
            .with_unmodified_grants(self.api_key_authz.unmodified_grants);
        let model = querier
            .get_ifml_model()
            .await
            .map_err(crate::error::Error::Graph)?;
        if model.view_containers.is_empty() {
            // Issue #468 finding 1: enabled-but-empty used to be silent.
            eprintln!(
                "warning: ifml_e2e_test: no IFML model in the graph \
                 (pass --ifml-files); no view specs emitted"
            );
            return Ok(vec![]);
        }

        // Flags + per-family payload assembly (issue #751 split).
        let mut families = self
            .assemble_spec_families(db, config, project, &model)
            .await?;

        if self.nothing_to_emit(&families, &model) {
            return Ok(vec![]);
        }

        // The journeys (issue #463): workflow handoffs + the shell nav
        // walk, plus the per-view navigate() walks and the journey hops
        // threaded into the POM plans (issue #751 split).
        let mut journeys = self
            .build_journey_set(db, config, project, &model, &families.personas)
            .await;

        // Issue #806: a fixture with a seed gap cannot create its record, so
        // the specs that depend on it are omitted here (recorded below in
        // `omitted-specs.md` via the generator's gap sink). Runs before the
        // per-view borrow is taken.
        self.drop_unseedable(&mut families, &mut journeys);

        let spec_by_view: HashMap<&str, &ViewTestSpec> = families
            .specs
            .iter()
            .map(|spec| (spec.view_name.as_str(), spec))
            .collect();

        // Remove stale per-view spec files, workflow/ux/auth/action specs,
        // POM page classes, and journeys for views no longer in the model
        // (issue #751 split — the sweep passes moved verbatim).
        self.sweep_stale_outputs(&families, &spec_by_view, &model);

        // The POM plans (built once — the auth-spec assembly reads the same
        // plan the page classes render from).
        let pom_plans = self.build_pom_plans(config, &families, &model, &spec_by_view, &journeys);
        let pom_by_view: HashMap<&str, &ViewPom> = pom_plans
            .iter()
            .map(|(kebab, pom)| (kebab.as_str(), pom))
            .collect();

        // Resolve the journeys' arrival assertions against the POM plans
        // (the surfaces each target page class actually exposes).
        let pom_refs_by_name: HashMap<String, &ViewPom> = pom_by_view
            .iter()
            .map(|(kebab, pom)| ((*kebab).to_string(), *pom))
            .collect();
        super::assembly::resolve_journey_arrivals(&mut journeys.view_journeys, &pom_refs_by_name);
        journeys
            .view_journeys
            .retain(|journey| !journey.paths.is_empty());

        // The auth family (issue #463): one `{view}.auth.spec.ts` per
        // guarded view, built from the same payloads + POM plan.
        let auth = self
            .build_auth_specs(db, config, project, &model, &families, &pom_by_view)
            .await;

        // Issue #806: the run's unseedable required fields — the auth seed
        // path records them while `build_auth_specs` runs, so the sink is
        // drained only now.
        let gaps = self.take_seed_gaps();

        // Per-family spec emission (issue #751 split).
        let mut files = self.emit_spec_files(&families, &model, &auth);
        self.emit_journey_files(&families, &journeys, &mut files);
        self.emit_pom_and_harness(&families, &pom_plans, &mut files);
        self.emit_omitted_specs(&auth, &gaps, &mut files);

        Ok(files)
    }
}

/// The per-family spec payloads + flag planes assembled from one IFML
/// model pass (issue #751 split): what [`IfmlE2eTestGenerator::generate`]
/// threads through its phase helpers. Owned payloads; `ux_rules` borrows
/// the resolved rules out of `project` (they also flow into the POM plans).
struct SpecFamilies<'a> {
    /// Test-side auth bootstrap flag (issue #463): flag off ⇒ no personas,
    /// no auth specs, no journeys — byte-identical output.
    auth_enabled: bool,
    /// TanStack form layer (issue #580): the validation spec family
    /// gains the per-field message-visibility assertion under the flag.
    tanstack: bool,
    /// ux-rules plane (issue #303): the resolved rules — `None` = flag
    /// off → no plans, no ux specs (byte-identical output).
    ux_rules: Option<&'a UxRules>,
    /// One ux plan per bound entity (issue #303).
    ux_plans: HashMap<String, UxPlan>,
    /// The test-side personas (issue #463) — empty when the flag is off.
    personas: Vec<PersonaSpec>,
    /// Base per-view specs (render/click-through/validation/round-trip).
    specs: Vec<ViewTestSpec>,
    /// Per-view workflow spec payloads.
    workflow_specs: Vec<(String, Vec<WorkflowTest>)>,
    /// Per-view ux spec payloads.
    ux_specs: Vec<(String, UxViewTest)>,
    /// WS6: the manifest-proven action ops per view (empty ⇒ no action
    /// POM surface, no action specs).
    actions_by_view: HashMap<String, Vec<super::pom::PomAction>>,
    /// WS6: the manifest-proven action spec payloads.
    action_specs: Vec<super::spec_payload::ActionSpec>,
    /// Machine-bearing entity titles (issue #817) — the graph-resolved
    /// set the POM plans check.
    machine_entities: HashSet<String>,
    /// Per-view machine read-model spec payloads (issue #817).
    machine_specs: Vec<(String, Vec<super::spec_payload::MachineTest>)>,
}

/// The journey payload set (issue #751 split): the three journey
/// families plus the POM hop steps the page classes carry.
struct JourneySet {
    /// Workflow handoffs across personas (issue #463).
    workflow_journeys: Vec<WorkflowJourney>,
    /// The shell nav walk (issue #463).
    shell_journey: Option<ShellNavJourney>,
    /// The per-view navigate() walks (issue #468 W5).
    view_journeys: Vec<ViewJourney>,
    /// Journey hops (issue #468 W5) per departing view — threaded into
    /// the source views' POM plans; the method names are frozen in the
    /// journey payloads.
    steps_by_view: HashMap<String, Vec<super::pom::PomJourneyStep>>,
}

/// The auth spec family output (issue #751 split): built specs plus the
/// explicitly-omitted guarded detail/edit views (listed rather than
/// silently dropped).
struct AuthSpecSet {
    specs: Vec<AuthTestSpec>,
    omitted: Vec<(String, String)>,
}

impl IfmlE2eTestGenerator {
    /// Flags + the per-family payload pass (issue #751 split): the flags,
    /// the ux planes, the personas, and one assembly call per family per
    /// view. Moved verbatim from `generate`.
    async fn assemble_spec_families<'a>(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        project: &'a ProjectConfig,
        model: &IfmlModel,
    ) -> Result<SpecFamilies<'a>> {
        // Test-side auth bootstrap (issue #463): flag off ⇒ no personas,
        // no auth specs, no journeys — byte-identical output.
        let auth_enabled = project.codegen.ifml_e2e_auth;
        // TanStack form layer (issue #580): the validation spec family
        // gains the per-field message-visibility assertion under the flag.
        let tanstack = project.codegen.ifml_tanstack_forms;

        let mut specs = Vec::new();
        let mut workflow_specs: Vec<(String, Vec<WorkflowTest>)> = Vec::new();
        let mut machine_specs: Vec<(String, Vec<super::spec_payload::MachineTest>)> = Vec::new();
        // WS6: the folded IFML manifest (pherolang #118) — the action-op
        // plane's input. `None` degrades every consumer (pre-WS6 graphs,
        // no `--ifml-files`): no action POM surface, no action specs,
        // byte-identical output.
        let ifml_manifest = db
            .get_ifml_manifest()
            .await
            .map_err(crate::error::Error::Graph)?
            .as_ref()
            .map(crate::ifml::manifest::read_manifest)
            .transpose()?;
        // WS6: the manifest-proven action ops per view + the action spec
        // payloads (empty ⇒ no action POM surface, no action specs).
        let mut actions_by_view: HashMap<String, Vec<super::pom::PomAction>> = HashMap::new();
        let mut action_specs: Vec<super::spec_payload::ActionSpec> = Vec::new();
        // ux-rules plane (issue #303): one plan per bound entity plus one
        // ux spec per view with an eligible fallback list. Flag off → no
        // plans, no ux specs (byte-identical output).
        let ux_rules = project.ux.ux.as_ref();
        let ux_plans = match ux_rules {
            Some(rules) => build_ux_plans(db, config, model, rules).await?,
            None => HashMap::new(),
        };
        let mut ux_specs: Vec<(String, UxViewTest)> = Vec::new();
        // The entity set with a machine read MODEL (issues #817 + #824):
        // one graph walk, narrowed by the SAME loader rule the api plane
        // emits the read model by — a machine-bearing design without a
        // loader gets neither machine specs nor machine POM methods.
        let machine_entities = crate::machines::machine_read_model_titles(db, config).await;
        let human_actors: Vec<String> = if auth_enabled || model.policy.is_some() {
            let mut names: Vec<String> = db
                .get_actors()
                .await
                .map_err(crate::error::Error::Graph)?
                .into_iter()
                .filter(|actor| actor.kind.as_deref() != Some("agent"))
                .map(|actor| actor.name)
                .collect();
            // Actors repeat across per-domain policies (every .actor
            // re-imports the core ladder — the PolicyContext dedup fixed
            // the capability map, this fixes the list): one persona per
            // name, or the gating specs emit duplicate titles and
            // Playwright aborts the run (issue #468).
            names.sort();
            names.dedup();
            names
        } else {
            Vec::new()
        };
        let personas = if auth_enabled {
            super::auth::build_personas(model, &human_actors)
        } else {
            Vec::new()
        };
        let denial = denial_target(model);
        for vc in &model.view_containers {
            let mut spec = self
                .build_view_spec(db, config, &project.identity.api_version, model, vc)
                .await;
            if let Some(policy) = &model.policy {
                spec.personas = self.build_persona_tests(policy, &human_actors, vc, &denial);
            }
            // Issue #809: a guarded view's action tests must bind a persona
            // that the view permits, or the load's client-side guard
            // redirects mid-click (the detach loop). The view's persona
            // tests already encode the permit decision; resolve before
            // `spec` moves into the spec family.
            let action_persona =
                if auth_enabled && (!vc.roles.is_empty() || !vc.requires.is_empty()) {
                    spec.personas
                        .iter()
                        .find(|p| p.permitted)
                        .map(|p| super::auth::persona_id(&p.actor))
                } else {
                    None
                };
            if has_tests(&spec) {
                specs.push(spec);
            }
            if let Some(rules) = ux_rules
                && let Some(ux_test) = self
                    .build_view_ux_test(
                        db,
                        config,
                        &project.identity.api_version,
                        vc,
                        rules,
                        &ux_plans,
                    )
                    .await
            {
                ux_specs.push((vc.name.clone(), ux_test));
            }
            let workflow_tests = self
                .build_view_workflow_tests(db, config, &project.identity.api_version, vc)
                .await;
            if !workflow_tests.is_empty() {
                workflow_specs.push((vc.name.clone(), workflow_tests));
            }
            // Issue #817: the machine read-model spec family.
            let machine_tests = self
                .build_view_machine_tests(db, config, &project.identity.api_version, vc)
                .await;
            if !machine_tests.is_empty() {
                machine_specs.push((vc.name.clone(), machine_tests));
            }
            // WS6: the manifest-proven action specs + POM surface per view.
            if let Some((pom_actions, mut action_spec)) = self
                .build_action_spec(
                    db,
                    config,
                    &project.identity.api_version,
                    vc,
                    ifml_manifest.as_ref(),
                )
                .await
            {
                action_spec.persona = action_persona;
                actions_by_view.insert(vc.name.clone(), pom_actions);
                action_specs.push(action_spec);
            }
        }
        Ok(SpecFamilies {
            auth_enabled,
            tanstack,
            ux_rules,
            ux_plans,
            personas,
            specs,
            workflow_specs,
            machine_specs,
            ux_specs,
            actions_by_view,
            action_specs,
            machine_entities,
        })
    }

    /// Issue #560: the bail-out predates the auth/ux/journey spec
    /// families — it must only fire when NOTHING will be emitted, not
    /// when the base-spec families alone are empty (a persona-only
    /// guarded model still produces auth specs + journeys). Warns and
    /// returns true when the run would emit nothing.
    fn nothing_to_emit(&self, families: &SpecFamilies<'_>, model: &IfmlModel) -> bool {
        let base_spec_content = |spec: &ViewTestSpec| {
            if families.auth_enabled {
                has_tests_excluding_personas(spec)
            } else {
                has_tests(spec)
            }
        };
        let has_auth_surface = families.auth_enabled
            && model
                .view_containers
                .iter()
                .any(|vc| !vc.roles.is_empty() || !vc.requires.is_empty());
        if !families.specs.iter().any(base_spec_content)
            && families.workflow_specs.is_empty()
            && families.machine_specs.is_empty()
            && families.ux_specs.is_empty()
            && families.action_specs.is_empty()
            && !has_auth_surface
        {
            eprintln!(
                "warning: ifml_e2e_test: model has {} view(s) but none assembled \
                 a render/click-through/validation/round-trip spec",
                model.view_containers.len()
            );
            return true;
        }
        false
    }

    /// Remove stale per-view spec files for views no longer in the model,
    /// stale workflow specs whose view no longer carries workflow
    /// tests (e.g. the workflow config or a mapped collection changed
    /// across regenerations into the same root), stale ux specs
    /// (issue #303) whose view lost its ux eligibility (flag off, view
    /// removed, or a mapping now replaces the fallback), stale auth
    /// specs (issue #463) whose view lost its guard or the flag turned
    /// off, and stale POM page classes (#317) for removed views.
    fn sweep_stale_outputs(
        &self,
        families: &SpecFamilies<'_>,
        spec_by_view: &HashMap<&str, &ViewTestSpec>,
        model: &IfmlModel,
    ) {
        let active_specs: HashSet<String> = model
            .view_containers
            .iter()
            // Issue #560: views whose base spec was suppressed (persona-only
            // under the auth flag) must not keep a stale file alive.
            .filter(|vc| {
                spec_by_view
                    .get(vc.name.as_str())
                    .map(|spec| {
                        if families.auth_enabled {
                            has_tests_excluding_personas(spec)
                        } else {
                            has_tests(spec)
                        }
                    })
                    .unwrap_or(false)
            })
            .map(|vc| format!("{}.spec.ts", to_kebab_case(&vc.name)))
            .collect();
        let active_workflow_specs: HashSet<String> = families
            .workflow_specs
            .iter()
            .map(|(view_name, _)| format!("{}.workflow.spec.ts", to_kebab_case(view_name)))
            .collect();
        let active_machine_specs: HashSet<String> = families
            .machine_specs
            .iter()
            .map(|(view_name, _)| format!("{}.machine.spec.ts", to_kebab_case(view_name)))
            .collect();
        let active_ux_specs: HashSet<String> = families
            .ux_specs
            .iter()
            .map(|(view_name, _)| format!("{}.ux.spec.ts", to_kebab_case(view_name)))
            .collect();
        let active_action_specs: HashSet<String> = families
            .action_specs
            .iter()
            .map(|spec| format!("{}.action.spec.ts", to_kebab_case(&spec.view_name)))
            .collect();
        let active_auth_specs: HashSet<String> = if families.auth_enabled {
            model
                .view_containers
                .iter()
                .filter(|vc| !vc.roles.is_empty() || !vc.requires.is_empty())
                .map(|vc| format!("{}.auth.spec.ts", to_kebab_case(&vc.name)))
                .collect()
        } else {
            HashSet::new()
        };
        let active_pages: HashSet<String> = model
            .view_containers
            .iter()
            .map(|vc| format!("{}-page.ts", to_kebab_case(&vc.name)))
            .collect();
        let specs_dir = self.output_dir.join("tests").join("ifml");
        if specs_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&specs_dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.ends_with(".spec.ts") {
                    continue;
                }
                if name.strip_suffix(".workflow.spec.ts").is_some() {
                    if !active_workflow_specs.contains(name) {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                if name.strip_suffix(".machine.spec.ts").is_some() {
                    if !active_machine_specs.contains(name) {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                if name.strip_suffix(".ux.spec.ts").is_some() {
                    if !active_ux_specs.contains(name) {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                if name.strip_suffix(".action.spec.ts").is_some() {
                    if !active_action_specs.contains(name) {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                if name.strip_suffix(".auth.spec.ts").is_some() {
                    if !active_auth_specs.contains(name) {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                if name.ends_with(".journey.spec.ts") {
                    // Journeys are kept/swept by the journeys pass below
                    // (integrated mode co-locates them in this directory).
                    continue;
                }
                if !active_specs.contains(name) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        let pages_dir = self.output_dir.join("tests").join("pages");
        if pages_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&pages_dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                // Only page classes are view-scoped; `support/` holds the
                // stable kernel.
                if name.ends_with("-page.ts") && !active_pages.contains(name) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    /// The journeys (issue #463): workflow handoffs + the shell nav
    /// walk. Issue #468 W5 adds the per-view navigate() walks — built
    /// BEFORE the POM plans so the page classes carry the hop methods.
    async fn build_journey_set(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        project: &ProjectConfig,
        model: &IfmlModel,
        personas: &[PersonaSpec],
    ) -> JourneySet {
        let auth_enabled = project.codegen.ifml_e2e_auth;
        let workflow_journeys = if auth_enabled {
            super::auth::build_workflow_journeys(
                db,
                config,
                &project.identity.api_version,
                model,
                personas,
                self.dto_casing,
            )
            .await
        } else {
            Vec::new()
        };
        let shell_journey = if auth_enabled {
            super::auth::build_shell_journey(model, personas)
        } else {
            None
        };
        let view_journeys = if auth_enabled {
            self.build_view_journeys(db, config, &project.identity.api_version, model, personas)
                .await
        } else {
            Vec::new()
        };

        // The POM plans read the same plans the page classes render from.
        // Journey hops (issue #468 W5) thread into the source views'
        // plans; the method names are frozen in the journey payloads.
        let mut steps_by_view: HashMap<String, Vec<super::pom::PomJourneyStep>> = HashMap::new();
        for journey in &view_journeys {
            for path in &journey.paths {
                // A hop's method lives on the page class of the view it
                // DEPARTS from (`path.views[i]`), not the journey source.
                for (departure, step) in path.views.iter().zip(&path.steps) {
                    let entry = steps_by_view.entry(departure.clone()).or_default();
                    if entry.iter().any(|s| s.method == step.method) {
                        continue;
                    }
                    entry.push(super::pom::PomJourneyStep {
                        method: step.method.clone(),
                        component: step.hop.source_component.clone(),
                        row: step.hop.kind == super::spec_payload::JourneyHopKind::Row,
                        submit: step.hop.kind == super::spec_payload::JourneyHopKind::Submit,
                        fills: step.hop.fills.clone(),
                        pattern: step.hop.target_pattern.clone(),
                    });
                }
            }
        }
        JourneySet {
            workflow_journeys,
            shell_journey,
            view_journeys,
            steps_by_view,
        }
    }

    /// The POM plans (built once — the auth-spec assembly reads the same
    /// plan the page classes render from). Journey hops (issue #468 W5)
    /// thread into the source views' plans.
    fn build_pom_plans(
        &self,
        config: &DomainConfig,
        families: &SpecFamilies<'_>,
        model: &IfmlModel,
        spec_by_view: &HashMap<&str, &ViewTestSpec>,
        journeys: &JourneySet,
    ) -> Vec<(String, ViewPom)> {
        model
            .view_containers
            .iter()
            .map(|vc| {
                let spec = spec_by_view.get(vc.name.as_str()).copied();
                let kebab = to_kebab_case(&vc.name);
                let empty_steps = Vec::new();
                let journey_steps = journeys.steps_by_view.get(&vc.name).unwrap_or(&empty_steps);
                let empty_actions = Vec::new();
                let actions = families
                    .actions_by_view
                    .get(&vc.name)
                    .unwrap_or(&empty_actions)
                    .clone();
                let pom = super::pom::build_view_pom(
                    config,
                    self.mappings.as_ref(),
                    vc,
                    spec,
                    families.ux_rules,
                    &families.ux_plans,
                    families.auth_enabled,
                    journey_steps,
                    actions,
                    &families.machine_entities,
                );
                (kebab, pom)
            })
            .collect()
    }

    /// The auth family (issue #463): one `{view}.auth.spec.ts` per
    /// guarded view, built from the same payloads + POM plan.
    async fn build_auth_specs(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        project: &ProjectConfig,
        model: &IfmlModel,
        families: &SpecFamilies<'_>,
        pom_by_view: &HashMap<&str, &ViewPom>,
    ) -> AuthSpecSet {
        let mut auth_specs = Vec::new();
        let mut omitted_auth_specs: Vec<(String, String)> = Vec::new();
        if families.auth_enabled {
            let spec_by_view: HashMap<&str, &ViewTestSpec> = families
                .specs
                .iter()
                .map(|spec| (spec.view_name.as_str(), spec))
                .collect();
            for vc in &model.view_containers {
                let Some(spec) = spec_by_view.get(vc.name.as_str()) else {
                    continue;
                };
                let Some(pom) = pom_by_view.get(to_kebab_case(&vc.name).as_str()) else {
                    continue;
                };
                let open = self
                    .journey_open_seed(db, config, &project.identity.api_version, vc)
                    .await;
                match super::auth::build_auth_spec(vc, spec, pom, open) {
                    Some(auth) => auth_specs.push(auth),
                    None if (!vc.roles.is_empty() || !vc.requires.is_empty())
                        && crate::ifml::api_paths::id_param_from(&vc.params).is_some() =>
                    {
                        omitted_auth_specs.push((
                            vc.name.clone(),
                            "detail/edit auth spec omitted: no schema-backed component \
                             could seed a record for the id route"
                                .to_string(),
                        ));
                    }
                    None => {}
                }
            }
        }
        AuthSpecSet {
            specs: auth_specs,
            omitted: omitted_auth_specs,
        }
    }

    /// The per-family spec files: base specs, workflow specs, ux specs,
    /// WS6 action specs, auth specs, and the omitted-auth-spec manifest
    /// (issue #751 split — each family's emission loop moved verbatim).
    fn emit_spec_files(
        &self,
        families: &SpecFamilies<'_>,
        model: &IfmlModel,
        auth: &AuthSpecSet,
    ) -> Vec<GeneratedFile> {
        let mut files: Vec<GeneratedFile> = families
            .specs
            .iter()
            // Issue #560: under the auth flag the persona tests render in
            // `{view}.auth.spec.ts` — a view whose ONLY payload is personas
            // must not emit a base spec with an empty describe body.
            .filter(|spec| {
                if families.auth_enabled {
                    has_tests_excluding_personas(spec)
                } else {
                    true
                }
            })
            .map(|spec| GeneratedFile {
                path: self
                    .output_dir
                    .join("tests")
                    .join("ifml")
                    .join(format!("{}.spec.ts", to_kebab_case(&spec.view_name))),
                // Under the auth flag the persona tests move to the
                // `{view}.auth.spec.ts` family; a persona-only payload
                // renders an empty base describe (the file itself stays —
                // the suite layout is stable across flag toggles).
                content: render_spec(spec, !families.auth_enabled, families.tanstack),
            })
            .collect();

        for (view_name, workflow_tests) in &families.workflow_specs {
            if let Some(vc) = model
                .view_containers
                .iter()
                .find(|vc| &vc.name == view_name)
            {
                files.push(GeneratedFile {
                    path: self
                        .output_dir
                        .join("tests")
                        .join("ifml")
                        .join(format!("{}.workflow.spec.ts", to_kebab_case(view_name))),
                    content: render_workflow_spec(vc, workflow_tests),
                });
            }
        }

        // Issue #817: the machine read-model specs — one
        // `{view}.machine.spec.ts` per view with a machine-bearing
        // details/form component.
        for (view_name, machine_tests) in &families.machine_specs {
            if let Some(vc) = model
                .view_containers
                .iter()
                .find(|vc| &vc.name == view_name)
            {
                files.push(GeneratedFile {
                    path: self
                        .output_dir
                        .join("tests")
                        .join("ifml")
                        .join(format!("{}.machine.spec.ts", to_kebab_case(view_name))),
                    content: render_machine_spec(vc, machine_tests),
                });
            }
        }

        for (view_name, ux_test) in &families.ux_specs {
            files.push(GeneratedFile {
                path: self
                    .output_dir
                    .join("tests")
                    .join("ifml")
                    .join(format!("{}.ux.spec.ts", to_kebab_case(view_name))),
                content: render_ux_spec(view_name, ux_test),
            });
        }

        // WS6: the action specs — one `{view}.action.spec.ts` per view
        // with manifest-proven, route-resolvable action ops.
        for action_spec in &families.action_specs {
            files.push(GeneratedFile {
                path: self.output_dir.join("tests").join("ifml").join(format!(
                    "{}.action.spec.ts",
                    to_kebab_case(&action_spec.view_name)
                )),
                content: render_action_spec(action_spec, self.support().personas_import),
            });
        }

        for auth_spec in &auth.specs {
            files.push(GeneratedFile {
                path: self.output_dir.join("tests").join("ifml").join(format!(
                    "{}.auth.spec.ts",
                    to_kebab_case(&auth_spec.view_name)
                )),
                content: super::auth::render_auth_spec(auth_spec, self.support().personas_import),
            });
        }

        files
    }

    /// The journey files + their stale sweep (issue #751 split): workflow
    /// handoffs, the shell nav walk, the per-view navigate() walks, and —
    /// flag off — the auth TS bootstrap cleanup.
    fn emit_journey_files(
        &self,
        families: &SpecFamilies<'_>,
        journeys: &JourneySet,
        files: &mut Vec<GeneratedFile>,
    ) {
        let journeys_dir = self.journeys_dir();
        for journey in &journeys.workflow_journeys {
            files.push(GeneratedFile {
                path: journeys_dir.join(format!(
                    "{}-workflow.journey.spec.ts",
                    to_kebab_case(&journey.entity)
                )),
                content: super::auth::render_workflow_journey(
                    journey,
                    self.support().personas_import,
                ),
            });
        }
        if let Some(journey) = &journeys.shell_journey {
            files.push(GeneratedFile {
                path: journeys_dir.join("shell-nav.journey.spec.ts"),
                content: super::auth::render_shell_nav_journey(
                    journey,
                    self.support().personas_import,
                ),
            });
        }

        // The per-view navigate() walks (issue #468 W5).
        for journey in &journeys.view_journeys {
            files.push(GeneratedFile {
                path: journeys_dir.join(format!(
                    "{}.journey.spec.ts",
                    to_kebab_case(&journey.view_name)
                )),
                content: super::auth::render_view_journey(journey, self.support().personas_import),
            });
        }

        // Journey stale sweep: flag off (or a lost journey) removes the
        // file — workflow handoffs, the shell nav walk, AND the per-view
        // navigate() walks; the auth TS bootstrap likewise never lingers.
        let active_journeys: HashSet<String> = if families.auth_enabled {
            super::auth::journey_file_names(&journeys.workflow_journeys)
                .into_iter()
                .chain(super::auth::view_journey_file_names(
                    &journeys.view_journeys,
                ))
                .collect()
        } else {
            HashSet::new()
        };
        let journeys_dir = self.journeys_dir();
        if journeys_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&journeys_dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.ends_with(".journey.spec.ts") && !active_journeys.contains(name) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        if !families.auth_enabled {
            let support = self.support();
            for rel in [support.auth_setup, support.personas] {
                let path = self.output_dir.join(rel);
                if path.exists() {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    /// POM infra (issue #317), the auth bootstrap (issue #463), and the
    /// standalone harness scaffold (issue #751 split — the loops moved
    /// verbatim; ordering preserved by the caller).
    fn emit_pom_and_harness(
        &self,
        families: &SpecFamilies<'_>,
        pom_plans: &[(String, ViewPom)],
        files: &mut Vec<GeneratedFile>,
    ) {
        // POM infra (issue #317): kernel + one page class per view
        // container, emitted on the same spec-infra gate as the specs.
        let pom_refs: Vec<(&str, &ViewPom)> = pom_plans
            .iter()
            .map(|(kebab, pom)| (kebab.as_str(), pom))
            .collect();
        for (path, content) in pom_file_set(&pom_refs) {
            files.push(GeneratedFile {
                path: self.output_dir.join(path),
                content,
            });
        }

        // The auth bootstrap (issue #463): per-persona API-key provisioning
        // + the shared persona fixtures. Integrated mode keeps the family
        // out of the entity suite's `tests/e2e/` tree (issue #468 W1b).
        if families.auth_enabled && !families.personas.is_empty() {
            let support = self.support();
            files.push(GeneratedFile {
                path: self.output_dir.join(support.auth_setup),
                content: super::auth::render_auth_setup(&families.personas),
            });
            files.push(GeneratedFile {
                path: self.output_dir.join(support.personas),
                content: super::auth::render_personas(&families.personas),
            });
        }

        // Standalone mode owns its harness files (if-absent, so a real app's
        // hand-edits survive). Integrated mode NEVER emits them: the entity
        // scaffold's playwright.config.ts + package.json are authoritative,
        // and an if-absent check here would race the scaffold on a fresh ui
        // tree (issue #468 W1b).
        if !self.integrated {
            let config_path = self.output_dir.join("playwright.config.ts");
            if !config_path.exists() {
                let global_setup = (families.auth_enabled && !families.personas.is_empty())
                    .then_some("tests/e2e/auth.setup.ts");
                files.push(GeneratedFile {
                    path: config_path,
                    content: playwright_config(global_setup).to_string(),
                });
            }
            let package_path = self.output_dir.join("package.json");
            if !package_path.exists() {
                files.push(GeneratedFile {
                    path: package_path,
                    content: package_json().to_string(),
                });
            }
        }
    }
}

fn has_tests(spec: &ViewTestSpec) -> bool {
    spec.render.is_some()
        || !spec.personas.is_empty()
        || !spec.click_throughs.is_empty()
        || !spec.validations.is_empty()
        || !spec.round_trips.is_empty()
}

/// [`has_tests`] minus the persona payload — the base-spec content test for
/// runs where personas render in `{view}.auth.spec.ts` instead (issue #560).
fn has_tests_excluding_personas(spec: &ViewTestSpec) -> bool {
    spec.render.is_some()
        || !spec.click_throughs.is_empty()
        || !spec.validations.is_empty()
        || !spec.round_trips.is_empty()
}
