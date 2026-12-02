// The support domain worker the cases worker's `SUPPORT_WORKER` binding
// reaches in the Workflows live gate (issue #933). It records every call —
// path, idempotency key, the session's bearer, the body — and answers the
// generated success envelope, so the gate proves what the Workflow SENT
// without the whole domain stack. `/__calls` reads the record back.
const calls = [];

export default {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/__calls") {
      return Response.json(calls);
    }
    calls.push({
      method: request.method,
      path: url.pathname,
      idempotencyKey: request.headers.get("idempotency-key"),
      authorization: request.headers.get("authorization"),
      body: await request.text(),
    });
    return Response.json({ data: true });
  },
};
