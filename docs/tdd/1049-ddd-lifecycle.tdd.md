# Issue #1049 — lowering the `.ddd` persistence lifecycle

pherolang#517 added an entity-design `lifecycle { deletion; marker;
visibility; propagation }` block and `.actor` capability scopes
(`CollectionVisibility`, `Restore`, `Purge`). Until this change codegraph
refused every block by name (`ingest::ddd_invokes::unlowered_lifecycles`),
because ignoring it would hard-delete entities the model says soft-delete.

The work landed in three slices on one branch. Each slice was test-first,
and the gates were green after each one.

## Decisions

| Question | Decision | Why |
|---|---|---|
| Does a lifecycle block change the audit band? | No. `audit_band` (DDL band, scope RLS, demo flag) is split from `auditable` (soft-deletes). | A `deletion Hard` entity must keep its scope-enforcement RLS. |
| Default output | No block ⇒ the synthetic `deleted_at` marker, byte-identical. | Every existing tree is unaffected (canaries, CRUD goldens, handler matrix, review fixture). |
| One spelling of the marker | `SoftDeleteMarker` (`sql_live`, `sql_mark`, `seaorm_*`, `marks_date`). | Both providers and every read plane test and write it the same way. |
| Status restore | The request names the target state; the deleted literal (or none) is 422. | A Status field has no single "live" value (user decision). |
| No `CollectionVisibility` capability | Keep the #792 manager role gate, with a warning. | User decision; widening reads stays privileged. |
| Restore/purge HTTP surface | Root entities only; 204; 404 unknown, 409 live; gated on the capability inside the handler. | The handler extracts one id; nested children would need the ancestor tuple. |
| Propagation mechanism | Pre-delete steps in the repository transaction, no DDL change. | Applied migrations never change; byte identity holds. |
| Contained entities without a repository | A declared soft `deletion` is never inferred append-only. | Upstream lets only roots declare a repository; such entities are deleted through propagation. |

## Gates

- `cargo test -p codegraph --test ddd_lifecycle_tests` (11): DDL, both
  providers' SQL, the Status guard, visibility handlers, restore/purge
  surface, cornucopia probe and propagation queries, hurl legs, the media
  refusal, the `SoftCascade` refusal.
- `cargo test -p codegraph --test repository_compile_tests ddd_lifecycle`:
  the SeaORM repository plane compiles (#551).
- `cargo test -p codegraph --test service_ops_compile_gate -- --ignored
  generated_app_with_ddd_lifecycle_compiles`: the whole SeaORM app compiles.
  Offline, set `SWAGGER_UI_DOWNLOAD_URL` to a local swagger-ui zip.
- `cargo test -p codegraph --test cornucopia_lifecycle_compile_tests --
  --ignored`: the cornucopia half compiles against the REAL
  `cornucopia-queries` build over a migrated scratch database. Its first
  run caught the restore bind order: cornucopia numbers parameters by
  first occurrence, so `SET "status" = :state WHERE "id" = :id` binds
  `(state, id)`.
- In-crate KATs: `lifecycle::tests`, `lifecycle_ops::tests`,
  `lifecycle_propagation::tests`, `api::hurl_contract::lifecycle::tests`.
- Grafeo deep round-trip of `lifecycle_json` and `scope`;
  `artifact_kit_tests` (`GRAPH_FORMAT_VERSION` 34 → 35).

## Known gaps

- A soft-cascade stamps a contained `date` marker with `NOW()`, relying on
  Postgres's assignment cast.
- A root's response still hydrates soft-deleted contained entities.
- The `?include=` contract legs of an `ExplicitOnly` entity do not state
  `include_deleted`.
- The media gate and the case-event consumer refuse a modeled marker by name
  instead of reading it.
- Restore/purge are not mounted on nested children.
- pherolang's union-integrity X0002 flags scoped capabilities as uncarried.
  Doctor filters it for scoped capabilities (#1068) until upstream exempts them.
