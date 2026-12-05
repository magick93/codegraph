import { env, introspectWorkflowInstance } from "cloudflare:test";
import { describe, expect, it } from "vitest";

type Bindings = { EXIT_RACE: Workflow; FIFO: Workflow; NEVER_OPENED: Workflow };
const b = env as unknown as Bindings;

async function finish(instance: WorkflowInstance) {
  for (let i = 0; i < 300; i += 1) {
    const s = await instance.status();
    if (s.status === "complete" || s.status === "errored" || s.status === "terminated") return s;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("instance never finished");
}

describe("hard part 1: exit criterion races a pending task wait", () => {
  it("exit wins: instance completes while the task's wait is still pending", async () => {
    const instance = await b.EXIT_RACE.create({ id: "exit-wins", params: { timeout: "1 hour" } });
    await new Promise((r) => setTimeout(r, 300));
    await instance.sendEvent({ type: "complete-Sign", payload: {} });
    const s = await finish(instance);
    expect(s.status).toBe("complete");
    expect((s.output as { log: string[] }).log).toEqual(["Prepare:exited"]);
  });

  it("a late event for the terminated task is ignored", async () => {
    const instance = await b.EXIT_RACE.create({ id: "late", params: { timeout: "1 hour" } });
    await new Promise((r) => setTimeout(r, 300));
    await instance.sendEvent({ type: "complete-Sign", payload: {} });
    await finish(instance);
    // Delivering to a completed instance must not throw or flip the outcome.
    let sendError: unknown = null;
    try {
      await instance.sendEvent({ type: "complete-Prepare", payload: {} });
    } catch (e) {
      sendError = e;
    }
    const s = await instance.status();
    expect(s.status).toBe("complete");
    expect((s.output as { log: string[] }).log).toEqual(["Prepare:exited"]);
    console.log("late sendEvent to a complete instance:", sendError === null ? "accepted" : String(sendError));
  });

  it("task wins when it completes first", async () => {
    const instance = await b.EXIT_RACE.create({ id: "task-wins", params: { timeout: "1 hour" } });
    await new Promise((r) => setTimeout(r, 300));
    await instance.sendEvent({ type: "complete-Prepare", payload: {} });
    const s = await finish(instance);
    expect((s.output as { log: string[] }).log).toEqual(["Prepare:completed"]);
  });

  it("replay keeps the pinned winner (step result cached)", async () => {
    const id = "replay";
    const intro = await introspectWorkflowInstance(b.EXIT_RACE, id);
    const instance = await b.EXIT_RACE.create({ id, params: { timeout: "1 hour" } });
    await new Promise((r) => setTimeout(r, 300));
    await instance.sendEvent({ type: "complete-Sign", payload: {} });
    expect(await intro.waitForStepResult({ name: "Prepare:settled" })).toBe("exited");
    await intro.waitForStatus("complete");
    await intro.dispose();
  });
});

describe("hard part 2: repeated waits on one event type", () => {
  it("buffered events reach successive waits FIFO", async () => {
    const instance = await b.FIFO.create({ id: "fifo", params: { count: 3 } });
    for (const n of [0, 1, 2]) {
      await instance.sendEvent({ type: "casefile-worker", payload: { n } });
    }
    const s = await finish(instance);
    expect(s.status).toBe("complete");
    expect((s.output as { seen: number[] }).seen).toEqual([0, 1, 2]);
  });

  it("an event for an item that never opens neither blocks nor leaks", async () => {
    const instance = await b.NEVER_OPENED.create({ id: "never", params: {} });
    await instance.sendEvent({ type: "complete-Closed", payload: { who: "stray" } });
    await instance.sendEvent({ type: "complete-Open", payload: { who: "right" } });
    const s = await finish(instance);
    expect(s.status).toBe("complete");
    expect((s.output as { got: string }).got).toBe("right");
  });
});
