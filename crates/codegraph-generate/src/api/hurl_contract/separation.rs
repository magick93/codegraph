//! The separation-of-duties legs of an actions contract (issue #968).
//!
//! The planner's legs all send the run's one API key. Where that key is
//! bound by the policy (`api_key_mode = "agent" | "per_key"`), this pass
//! replays the record's history over them: a leg whose other side the same
//! caller already performed answers 403, and the step is then taken by a
//! second key, so the rest of the sequence keeps its state. For a rule an
//! organization may switch, the same key finally walks a fresh record end to
//! end with the rule off. Under `bypass` keys skip the refusal and the legs
//! stay as planned.

use super::actions::OpLeg;
use crate::ddd::service_ops::ServiceOpRoute;
use crate::ddd::service_ops::separation::Duty;

/// What the pass needs besides the legs.
pub(super) struct SeparationLegs<'a> {
    pub api_version: &'a str,
    /// Another key of the organization is another principal: the generated
    /// `/api-keys` route is served, and keys are agents of their own.
    pub second_keys: bool,
    /// `/separation-of-duties` is served.
    pub settings_route: bool,
    pub create_url: &'a str,
    pub create_body: &'a str,
    /// `{{pay_run_id}}`: the record the legs act on.
    pub capture_ref: &'a str,
}

/// A caller: `0` is the run's key, `n` the n-th minted one.
type Caller = usize;

fn key_header(caller: Caller) -> String {
    match caller {
        0 => String::new(),
        n => format!("Authorization: Bearer {{{{duty_key_{n}}}}}"),
    }
}

/// The duties of the leg's route, when the leg reaches the gate: an action on
/// the contract's record that is not refused earlier (403, 404, 422) and is
/// no seam.
fn gated_duties<'r>(routes: &'r [ServiceOpRoute], leg: &OpLeg) -> Option<&'r [Duty]> {
    if !leg.reaches_the_gate() {
        return None;
    }
    let gate = routes
        .iter()
        .find(|route| route.op_name == leg.op_name && route.service == leg.service)?
        .separation
        .as_ref()?;
    (!gate.keys_exempt).then_some(gate.duties.as_slice())
}

/// The rule that refuses `caller`, if any.
fn refusal<'d>(
    duties: &'d [Duty],
    performed: &[(String, Caller)],
    caller: Caller,
) -> Option<&'d Duty> {
    duties.iter().find(|duty| {
        duty.default_enforced
            && performed
                .iter()
                .any(|(done, who)| *who == caller && *done == duty.partner)
    })
}

/// Rewrite the planned legs. Legs no rule names pass through untouched.
pub(super) fn apply(
    routes: &[ServiceOpRoute],
    legs: Vec<OpLeg>,
    ctx: &SeparationLegs<'_>,
) -> Vec<OpLeg> {
    if !legs.iter().any(|leg| gated_duties(routes, leg).is_some()) {
        return legs;
    }
    let mut performed: Vec<(String, Caller)> = Vec::new();
    let mut out: Vec<OpLeg> = Vec::new();
    let mut minted: Caller = 0;
    // The successful steps so far, all by the run's key, and the walk that
    // ends at the first refused one.
    let mut walk: Vec<OpLeg> = Vec::new();
    let mut opt_out: Option<(String, Vec<OpLeg>)> = None;
    for leg in legs {
        // A create-shaped action makes another record: nothing on this one.
        let duties = gated_duties(routes, &leg).filter(|_| leg.expect != 201);
        let mut caller = 0;
        if let Some(duties) = duties
            && let Some(duty) = refusal(duties, &performed, 0)
        {
            out.push(leg.refused(&format!(
                "separation of duties (`{}`): this key performed `{}` on the record",
                duty.rule, duty.partner
            )));
            let next = (1..=minted + 1)
                .find(|who| refusal(duties, &performed, *who).is_none())
                .filter(|_| ctx.second_keys);
            let Some(next) = next else {
                // Nobody else can take the step, so what follows would act on
                // a state the contract did not reach.
                break;
            };
            caller = next;
            minted = minted.max(next);
            if opt_out.is_none()
                && ctx.settings_route
                && leg.expect == 200
                && duty.configurable
                && duties.iter().all(|d| d.rule == duty.rule)
            {
                let mut steps = walk.clone();
                steps.push(leg.clone());
                opt_out = Some((duty.rule.clone(), steps));
            }
        }
        if leg.expect == 200 && leg.reaches_the_gate() {
            walk.push(leg.clone());
            performed.extend(
                duties
                    .unwrap_or_default()
                    .iter()
                    .map(|duty| (duty.duty.clone(), caller)),
            );
        }
        out.push(leg.sent_with(key_header(caller)));
    }
    let mut mint: Vec<OpLeg> = (1..=minted)
        .map(|n| OpLeg::raw(mint_entry(ctx.api_version, n)))
        .collect();
    mint.append(&mut out);
    if let Some((rule, steps)) = opt_out
        // A child contract's record is its parent, which this contract does
        // not create anew.
        && steps.iter().all(|step| step.on_own_record())
    {
        mint.extend(opt_out_walk(&rule, steps, ctx));
    }
    mint.extend((1..=minted).map(|n| {
        OpLeg::raw(format!(
            "DELETE {{{{base_url}}}}/api/{}/api-keys/{{{{duty_key_{n}_id}}}}\n\
             Authorization: Bearer {{{{api_key}}}}\n\nHTTP 204",
            ctx.api_version
        ))
    }));
    mint
}

fn mint_entry(api_version: &str, n: Caller) -> String {
    format!(
        "# Another caller of the same organization (issue #968): keys with no recorded\n\
         # creator are principals of their own.\n\
         POST {{{{base_url}}}}/api/{api_version}/api-keys\n\
         Authorization: Bearer {{{{api_key}}}}\n\
         {{\"name\": \"hurl-separation-of-duties-{n}\", \"scopes\": [\"*\"]}}\n\n\
         HTTP 201\n[Captures]\nduty_key_{n}: jsonpath \"$.data.key\"\n\
         duty_key_{n}_id: jsonpath \"$.data.id\""
    )
}

fn setting_entry(api_version: &str, rule: &str, enforced: bool, note: &str) -> String {
    format!(
        "# {note}\n\
         PUT {{{{base_url}}}}/api/{api_version}/separation-of-duties/{rule}\n\
         Authorization: Bearer {{{{api_key}}}}\n\
         {{\"enforced\": {enforced}}}\n\n\
         HTTP 200\n[Asserts]\njsonpath \"$.data.enforced\" == {enforced}"
    )
}

/// The organization opts out, one key performs both sides on a fresh record,
/// and the rule is put back.
fn opt_out_walk(rule: &str, steps: Vec<OpLeg>, ctx: &SeparationLegs<'_>) -> Vec<OpLeg> {
    const CAPTURE: &str = "opted_out_record_id";
    // A sole identity is unique: the second record needs its own.
    let body = ctx.create_body.replace(
        "\"00000000-0000-0000-0000-000000000001\"",
        "\"{{newUuid}}\"",
    );
    let mut legs = vec![
        OpLeg::raw(setting_entry(
            ctx.api_version,
            rule,
            false,
            &format!("The organization switches `{rule}` off: one caller may do both steps"),
        )),
        OpLeg::raw(format!(
            "POST {}\nAuthorization: Bearer {{{{api_key}}}}\n{body}\n\nHTTP 201\n[Captures]\n\
             {CAPTURE}: jsonpath \"$.data.id\"",
            ctx.create_url
        )),
    ];
    legs.extend(
        steps
            .into_iter()
            .map(|step| step.on_record(&format!("{{{{{CAPTURE}}}}}"), ctx.capture_ref)),
    );
    legs.push(OpLeg::raw(setting_entry(
        ctx.api_version,
        rule,
        true,
        "Back to the default",
    )));
    legs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn duty(partner: &str) -> Duty {
        Duty {
            rule: "approval".to_string(),
            duty: "Approve".to_string(),
            partner: partner.to_string(),
            default_enforced: true,
            configurable: true,
        }
    }

    #[test]
    fn a_caller_is_refused_only_for_its_own_partner_duty() {
        let performed = vec![("Prepare".to_string(), 0)];
        assert!(refusal(&[duty("Prepare")], &performed, 0).is_some());
        assert!(refusal(&[duty("Prepare")], &performed, 1).is_none());
        assert!(refusal(&[duty("Other")], &performed, 0).is_none());
        let off = Duty {
            default_enforced: false,
            ..duty("Prepare")
        };
        assert!(refusal(&[off], &performed, 0).is_none());
    }

    #[test]
    fn a_contract_without_a_rule_is_untouched() {
        let legs = vec![OpLeg::raw("GET {{base_url}}".to_string())];
        let ctx = SeparationLegs {
            api_version: "v1",
            second_keys: true,
            settings_route: true,
            create_url: "",
            create_body: "",
            capture_ref: "",
        };
        assert_eq!(apply(&[], legs, &ctx).len(), 1);
    }
}
