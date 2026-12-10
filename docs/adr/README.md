# Architecture decision records

Immutable records of architectural decisions in codegraph. A record is
superseded by a later record, never edited in place (beyond status changes).

File names are `NNNN-kebab-case-title.md`. Sections: Context, Decision (D1…Dn),
Costs, Alternatives considered, Consequences.

| ADR | Decision | Status | Date |
|---|---|---|---|
| [0001](0001-generator-modules-via-extism.md) | Generator modules run as sandboxed Extism plugins over target-neutral views; the core model becomes target-neutral | Proposed | 2026-12-10 |
