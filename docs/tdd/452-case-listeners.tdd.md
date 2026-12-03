# Host-raised case listeners (pherolang#452)

pherolang ff6dd74 lowers three external triggers to generated CMMN `User`
event listeners and publishes the host wiring table
(`phero_backend_cmmn::external_listeners_owned`):

- a bare `.evt` event on-part;
- a machine transition the case file cannot observe;
- a domain event an operation emits.

PR1 mirrored that table onto `CaseNode.listeners` and refused every listener
by name. This change makes the in-host runtime raise two of the three kinds.

## Decisions

- **Domain events are signalled after the operation succeeds.** `raiseRefund`
  is a statement body that never saves, so the events producer refuses it
  (R4), and there is no transaction to enqueue into. The operation's handler
  wraps its execution block in an `async` block and sends the signal only when
  the response is a success. A denied or failed call raises nothing. The send
  is not transactional with the operation: a crash between the two loses the
  signal. An in-transaction enqueue for the writing arms is the follow-up.
- **Transitions are captured inside the update transaction.** The consumer
  re-reads the current row, which may already be past the transition, so the
  edge has to be recorded at write time:
  - before the write, `machine_state_sql` captures the field;
  - after it, `aggregate_transition_sql` sends a signal only when the field
    moved — the `IS DISTINCT FROM` check sits in the statement.
- **Matching is by states, never by trigger names.** A transition listener
  matches the field, the target and one of the on-part's source states. A
  trigger sharing the same edge is a named refusal (`shared_edge`), because
  the signal cannot tell the two apart.
- **The System principal is enumerated.** Each raisable listener gets one
  `raise_listener` Cedar permit, mirroring the `timer_fired` permits.
- **Bare `.evt` listeners stay refused.** In-host, the events plane delivers
  an event only to the consumers its `.evt` subscriptions declare, and the
  monolith drain does not spawn for `.evt`-only apps. Wiring the case plane in
  needs a registry hook plus that drain fix — its own slice.
- **The Workflows edge still refuses every listener.** The edge would need a
  userEvent core action and `drain.ts` routing.

## Teeth

- Making `raise_as_system` a no-op fails the live leg, whose signal drain
  reports `unchanged: 1`.
- Adding a second trigger on the claim edge (`escalate`) fails validation
  with the shared-edge refusal.
