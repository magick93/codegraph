# 008 — Guards that name the caller

**Status:** proposed (codegraph issue #1113). codegraph lowers the rule from
`domains.toml` today; this asks pherolang for the `.ddd` spelling.

## Problem

An op-level `when` reads the record (and, through `inject`, related
records), but never the signed-in caller. "You can't approve a record about
yourself, unless you are the owner" is a common rule (separation of duties
by subject, not by an earlier step — compare codegraph#968), and today it
needs a hand-written trigger or the codegraph config table:

```toml
[service_ops."ReviewService.approve"]
forbid_self = "subject.userId"
unless_roles = ["owner"]
```

## Ask

A clause on a service operation that names the record's subject, reached
through at most one reference, and the roles exempt from it — for example:

```
approve => ReviewRepository.save when (status == Submitted)
    forbid self(subject.userId) unless role Owner;
```

- The path resolves against the bound class (a field, or a single-valued
  reference then a field); the compiler checks it like a `condition_paths`
  entry and records it on `ServiceOperation` (`forbid_self: Option<Path>`,
  `unless_roles: Vec<String>`).
- The roles are actors of the imported policy (or org roles — the
  codegraph mapping is `[rbac.role_actors]`).

codegraph would then read the IR field instead of the config table and drop
the table (or keep it as an override).
