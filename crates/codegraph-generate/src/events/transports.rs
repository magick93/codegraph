//! `.deploy` channel transport bindings vs the run's events transport
//! (pherolang#462).
//!
//! A `.deploy` profile may place each imported `.evt` channel on a broker
//! (`transports { refunds -> kafka }`). codegraph generates exactly one DSL
//! channel substrate per run, chosen by `events_transport`: `pgmq` (the
//! default) or `cloudflare_queues` (workers only). A binding the generated
//! app cannot honour is refused by NAME before any tree is written — never a
//! silently ignored placement. Which deployments are checked follows the
//! run's topology, the case plane's rule (`cases::deploy`): a workers run
//! selects the `cloudflareWorkers` deployments, a monolith run every other
//! target.

use codegraph_core::types::DeployModelGraph;

use super::model::EventsTransport;
use crate::cases::deploy::CLOUDFLARE_WORKERS;

/// The transport keyword the run's substrate answers to, if it has one in
/// the upstream vocabulary (pgmq has none: it is not a deploy-level broker).
fn honoured_keyword(transport: EventsTransport) -> Option<&'static str> {
    match transport {
        EventsTransport::Pgmq => None,
        EventsTransport::CloudflareQueues => Some("cloudflare.queues"),
    }
}

/// Every transport binding of a selected deployment that names a broker
/// the generated app does not deliver over.
pub fn transport_binding_refusals(
    deploys: &[DeployModelGraph],
    workers_topology: bool,
    transport: EventsTransport,
) -> Vec<String> {
    let honoured = honoured_keyword(transport);
    let mut refusals = Vec::new();
    for model in deploys {
        for deployment in &model.deployments {
            let Some(profile) = model
                .profiles
                .iter()
                .find(|profile| profile.name == deployment.profile)
            else {
                continue;
            };
            if (profile.target == CLOUDFLARE_WORKERS) != workers_topology {
                continue;
            }
            for binding in &profile.transports {
                if Some(binding.transport.as_str()) == honoured {
                    continue;
                }
                refusals.push(format!(
                    "deployment `{}` (profile `{}`, {}) binds channel `{}` of `{}` to \
                     transport `{}`, but the generated app delivers DSL channels over `{}` \
                     (events_transport = \"{}\") and generates no `{}` broker — remove the \
                     binding or bind the channel to {}",
                    deployment.name,
                    profile.name,
                    model.source_path,
                    binding.channel,
                    binding.contract,
                    binding.transport,
                    honoured.unwrap_or("pgmq"),
                    transport.as_str(),
                    binding.transport,
                    honoured
                        .map(|keyword| format!("`{keyword}`"))
                        .unwrap_or_else(|| "nothing (pgmq has no deploy-level broker)".to_string()),
                ));
            }
        }
    }
    refusals
}

#[cfg(test)]
mod tests {
    use codegraph_core::types::{
        DeployDeploymentNode, DeployModelGraph, DeployProfileNode, DeployTransportNode,
    };

    use super::*;

    fn model(target: &str, transport: &str) -> DeployModelGraph {
        DeployModelGraph {
            source_path: "app.deploy".into(),
            applications: vec![],
            profiles: vec![DeployProfileNode {
                source_path: "app.deploy".into(),
                name: "prod".into(),
                target: target.into(),
                defaults: vec![],
                policies: vec![],
                mappings: vec![],
                transports: vec![DeployTransportNode {
                    profile: "prod".into(),
                    channel: "refunds".into(),
                    contract: "support.evt".into(),
                    transport: transport.into(),
                }],
            }],
            deployments: vec![DeployDeploymentNode {
                source_path: "app.deploy".into(),
                name: "production".into(),
                application: "App".into(),
                profile: "prod".into(),
                configure: vec![],
            }],
        }
    }

    #[test]
    fn a_broker_the_run_does_not_generate_is_refused_by_name() {
        let refusals = transport_binding_refusals(
            &[model("kubernetes", "kafka")],
            false,
            EventsTransport::Pgmq,
        );
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(refusals[0].contains("channel `refunds`"), "{}", refusals[0]);
        assert!(refusals[0].contains("transport `kafka`"), "{}", refusals[0]);
        assert!(
            refusals[0].contains("events_transport = \"pgmq\""),
            "{}",
            refusals[0]
        );
    }

    #[test]
    fn cloudflare_queues_is_honoured_under_its_events_transport() {
        let edge = [model(CLOUDFLARE_WORKERS, "cloudflare.queues")];
        assert!(
            transport_binding_refusals(&edge, true, EventsTransport::CloudflareQueues).is_empty()
        );
        assert_eq!(
            transport_binding_refusals(&edge, true, EventsTransport::Pgmq).len(),
            1
        );
    }

    #[test]
    fn only_the_runs_topology_is_checked() {
        // A kafka cluster profile beside a workers run is not that run's.
        assert!(
            transport_binding_refusals(
                &[model("kubernetes", "kafka")],
                true,
                EventsTransport::Pgmq
            )
            .is_empty()
        );
        assert!(
            transport_binding_refusals(
                &[model(CLOUDFLARE_WORKERS, "cloudflare.queues")],
                false,
                EventsTransport::Pgmq
            )
            .is_empty()
        );
    }
}
