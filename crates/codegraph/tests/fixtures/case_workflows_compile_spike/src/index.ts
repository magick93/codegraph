// Spike for codegraph #971 hard parts 1–2: can a CMMN plan compile to
// structured-concurrency Workflow code?
import {
  WorkflowEntrypoint,
  type WorkflowEvent,
  type WorkflowSleepDuration,
  type WorkflowStep,
} from "cloudflare:workers";

import { plan as onboarding } from "./compiled/onboarding";
import { CaseRun, type CaseFile } from "./runtime/compiled";

type Env = Record<string, unknown>;

/** The compiled Onboarding plan (codegraph #971) as a Workflow: the case's
 * stages, tasks and milestones are this instance's named steps and waits. */
export class OnboardingCompiled extends WorkflowEntrypoint<Env, { file: CaseFile }> {
  override async run(event: WorkflowEvent<{ file: CaseFile }>, step: WorkflowStep) {
    const rt = new CaseRun(step, { ...event.payload.file }, {
      automated: async () => ({ kind: "complete", outputs: [] }),
    });
    await onboarding(rt);
    return { file: rt.file };
  }
}

/** Hard part 1: an exit criterion races a task's pending wait. The race runs
 * OUTSIDE any step and is pinned by a step, so replay takes the cached
 * winner whatever the promises resolve to on the second run. */
export class ExitRace extends WorkflowEntrypoint<Env, { timeout: WorkflowSleepDuration }> {
  override async run(event: WorkflowEvent<{ timeout: WorkflowSleepDuration }>, step: WorkflowStep) {
    const log: string[] = [];
    // The task's own wait: completion of "Prepare".
    const task = step
      .waitForEvent("PreStart/Prepare", { type: "complete-Prepare", timeout: event.payload.timeout })
      .then(() => "completed" as const);
    // The exit signal: the "Signed" milestone, itself driven by another task.
    const exit = step
      .waitForEvent("PreStart/Sign", { type: "complete-Sign", timeout: event.payload.timeout })
      .then(() => step.do("Signed", async () => "occurred"))
      .then(() => "exited" as const);
    // Never-settling losers must not keep the instance alive or crash it.
    task.catch(() => undefined);
    exit.catch(() => undefined);
    const winner = await Promise.race([task, exit]);
    const settled = await step.do("Prepare:settled", async () => winner);
    log.push(`Prepare:${settled}`);
    // A step after the race proves the instance proceeds past the loser.
    await step.do("after", async () => "ok");
    return { log };
  }
}

/** Hard part 2: the same event type waited on repeatedly (a case-file
 * listener loop / repeating task). Events sent before each wait must be
 * buffered and delivered FIFO to the successive waits. */
export class Fifo extends WorkflowEntrypoint<Env, { count: number }> {
  override async run(event: WorkflowEvent<{ count: number }>, step: WorkflowStep) {
    // Let the test send every event before the first wait opens.
    await step.sleep("let-events-arrive", "2 seconds");
    const seen: unknown[] = [];
    for (let n = 0; n < event.payload.count; n += 1) {
      const got = await step.waitForEvent<{ n: number }>(`casefile:worker#${n}`, {
        type: "casefile-worker",
        timeout: "30 seconds",
      });
      seen.push(got.payload.n);
    }
    return { seen };
  }
}

/** Hard part 2b: an event aimed at an item that never opens must neither
 * block nor leak into another wait. */
export class NeverOpened extends WorkflowEntrypoint<Env, Record<string, never>> {
  override async run(_event: WorkflowEvent<Record<string, never>>, step: WorkflowStep) {
    await step.sleep("let-events-arrive", "2 seconds");
    const got = await step.waitForEvent<{ who: string }>("Open/Task", {
      type: "complete-Open",
      timeout: "30 seconds",
    });
    return { got: got.payload.who };
  }
}

export default {
  async fetch(): Promise<Response> {
    return new Response("spike");
  },
};
