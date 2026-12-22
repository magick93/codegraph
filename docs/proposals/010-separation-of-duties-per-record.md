# 010 — Separation of duties per person and record

**Status:** proposed (codegraph issue #968). codegraph lowers the rule from
`domains.toml` today; this asks pherolang for the `.actor` spelling.

## Problem

`never_both { PreparePayRun, ApprovePayRun }` is about ROLES: no actor may
hold both capabilities, and the compiler refuses one that does. Auditors ask
for something else: the same PERSON may not do both steps on the same record.
A role ladder where the payroll administrator may prepare any run and approve
any other cannot be written today, so the rule lives outside the policy:

```toml
[rbac.separation_of_duties]
pay_run_approval = { pair = ["PreparePayRun", "ApprovePayRun"], tenant_configurable = true }
```

## Ask

A second form beside `never_both`, for example:

```
never_same_person PayRunApproval { PreparePayRun, ApprovePayRun } optional;
```

- One actor may hold both capabilities; the compiler checks that both are
  bound to the same class (or to one aggregate).
- `optional` marks a rule an organization may switch off.
- The artifact carries it beside `never_both` (name, pair, `optional`), and
  the semantic graph's separation-of-duty analytic does not report the pair.

codegraph would read the artifact and keep the config table as an override.
