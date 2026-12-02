// The Workflows live gate's drive (issue #933): the support MVP over HTTP
// against `wrangler dev` — start → worklist → claim/start/complete → the
// service task (posted to the stub domain worker as the launcher) → the
// decision (dsntk in the wasm engine) → the milestone → history with actors.
// Usage: node drive.mjs <cases base url> <stub base url> <jwt secret>
import assert from "node:assert/strict";
import crypto from "node:crypto";

const [casesUrl, stubUrl, secret] = process.argv.slice(2);
const AGENT = "00000000-0000-4000-8000-00000000000a";
const STRANGER = "00000000-0000-4000-8000-00000000000b";
const TICKET = "00000000-0000-4000-8000-0000000000c1";

function session(sub) {
  const encode = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
  const now = Math.floor(Date.now() / 1000);
  const head = encode({ alg: "HS256", typ: "JWT" });
  const claims = encode({ sub, aud: "authenticated", iat: now, exp: now + 3600 });
  const signature = crypto.createHmac("sha256", secret).update(`${head}.${claims}`).digest("base64url");
  return `${head}.${claims}.${signature}`;
}

async function call(user, method, path, body) {
  const response = await fetch(`${casesUrl}/api/v1/cases${path}`, {
    method,
    headers: { authorization: `Bearer ${session(user)}`, "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  console.log(`${method} ${path} -> ${response.status}`);
  return { status: response.status, body: text === "" ? null : JSON.parse(text) };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function view(id) {
  const read = await call(AGENT, "GET", `/RefundDesk/${id}`);
  assert.equal(read.status, 200, JSON.stringify(read.body));
  return read.body.data;
}

function state(data, item) {
  return data.planItems.find((planItem) => planItem.definitionId === item)?.state;
}

async function until(id, label, predicate) {
  for (let attempt = 0; attempt < 60; attempt += 1) {
    const data = await view(id);
    if (predicate(data)) {
      return data;
    }
    await sleep(500);
  }
  throw new Error(`timed out waiting for ${label}`);
}

const started = await call(AGENT, "POST", "/RefundDesk", {
  case_file: {
    ticket: { id: TICKET, ticketNo: "00000000-0000-4000-8000-0000000000c2", refundCents: 100, internal: false, needsRefund: true },
    helper: { active: true },
    requested_cents: 2500,
  },
});
assert.equal(started.status, 201, JSON.stringify(started.body));
const id = started.body.data.id;
await until(id, "the projection", (data) => data.sequence >= 0);

const stage = await call(AGENT, "POST", `/RefundDesk/${id}/items/Assessment/activate`);
assert.equal(stage.status, 200, JSON.stringify(stage.body));

const worklist = await call(AGENT, "GET", "/worklist");
assert.equal(worklist.status, 200);
assert.ok(
  worklist.body.data.some((row) => row.instanceId === id && row.item === "ReviewTicket"),
  `the agent's worklist carries ReviewTicket: ${JSON.stringify(worklist.body)}`,
);

// The Cedar gate: a role mapped to no actor performs no case role.
const denied = await call(STRANGER, "POST", `/RefundDesk/${id}/items/ReviewTicket/complete`);
assert.equal(denied.status, 403, JSON.stringify(denied.body));

for (const verb of ["claim", "start", "complete"]) {
  const acted = await call(AGENT, "POST", `/RefundDesk/${id}/items/ReviewTicket/${verb}`);
  assert.equal(acted.status, 200, `${verb}: ${JSON.stringify(acted.body)}`);
}

// The service task: activated, run on the domain worker, settled.
const assess = await call(AGENT, "POST", `/RefundDesk/${id}/items/AssessRefund/activate`);
assert.ok([200, 202].includes(assess.status), JSON.stringify(assess.body));
const settled = await until(id, "AssessRefund to complete", (data) => state(data, "AssessRefund") === "Completed");
assert.equal(state(settled, "RefundSettled"), "Completed", "the milestone occurs on the service task's completion");

const calls = await (await fetch(`${stubUrl}/__calls`)).json();
assert.equal(calls.length, 1, `the operation runs exactly once: ${JSON.stringify(calls)}`);
const [op] = calls;
assert.equal(op.method, "POST");
assert.equal(op.path, `/ticket/${TICKET}/actions/raise_refund`);
const assessRefund = settled.planItems.find((planItem) => planItem.definitionId === "AssessRefund");
assert.equal(op.idempotencyKey, `${id}:${assessRefund.id}`, "the call carries the task's idempotency key");
assert.match(op.authorization ?? "", /^Bearer [\w-]+\.[\w-]+\.[\w-]+$/, "the call carries a minted session");
const claims = JSON.parse(Buffer.from(op.authorization.split(".")[1], "base64url").toString());
assert.equal(claims.sub, AGENT, "the operation runs as its launcher");
assert.deepEqual(JSON.parse(op.body), { ticketNo: "00000000-0000-4000-8000-0000000000c2", cents: 2500 });

// The decision: dsntk in the wasm engine.
const decide = await call(AGENT, "POST", `/RefundDesk/${id}/items/AssessAuthority/activate`);
assert.ok([200, 202].includes(decide.status), JSON.stringify(decide.body));
const decided = await until(id, "AssessAuthority to complete", (data) => state(data, "AssessAuthority") === "Completed");
const assessment = decided.caseFile.find((item) => item.definitionId === "assessment");
assert.equal(assessment?.value, "approved at the desk");

const history = await call(AGENT, "GET", `/RefundDesk/${id}/history`);
assert.equal(history.status, 200);
assert.ok(history.body.data.length > 0);
for (const row of history.body.data) {
  assert.ok(row.actor, `every history row carries its actor: ${JSON.stringify(row)}`);
}
assert.ok(
  history.body.data.some((row) => row.action === "settle" && row.actor === `user:${AGENT}`),
  "the settle is stamped with the launcher",
);
console.log("workflows live gate: the support MVP ran on Cloudflare Workflows");
