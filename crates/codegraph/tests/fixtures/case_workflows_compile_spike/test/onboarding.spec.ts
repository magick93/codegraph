// The compiled Onboarding (codegraph #971) driven end to end under the local
// Workflows runtime: the history is the plan model's own names.
import { env, introspectWorkflowInstance } from "cloudflare:test";
import { describe, expect, it } from "vitest";

import { caseFileEvent, completeEvent, planEvent } from "../src/runtime/compiled";

const ONBOARDING = (env as unknown as { ONBOARDING: Workflow }).ONBOARDING;

async function finish(instance: WorkflowInstance) {
  for (let i = 0; i < 300; i += 1) {
    const s = await instance.status();
    if (s.status === "complete" || s.status === "errored" || s.status === "terminated") return s;
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error("instance never finished");
}

describe("compiled Onboarding", () => {
  it("runs PreStart → ReadyToStart → DayOne, and the #970 §1 criterion fires", async () => {
    const id = "onboarding-happy";
    const intro = await introspectWorkflowInstance(ONBOARDING, id);
    const instance = await ONBOARDING.create({ id, params: { file: { worker: { status: "Pending" } } } });
    // A discretionary item planned into PreStart, then completed.
    await instance.sendEvent({ type: planEvent("PreStart"), payload: { item: "VerifyWorkRights" } });
    await instance.sendEvent({ type: completeEvent("PreStart/VerifyWorkRights#0"), payload: {} });
    for (const task of ["SignAgreement", "DeclareTaxCode", "SetUpPay"]) {
      await instance.sendEvent({ type: completeEvent(`PreStart/${task}`), payload: {} });
    }
    expect(await intro.waitForStepResult({ name: "PreStart/AgreementSigned" })).toBe("occurred");
    expect(await intro.waitForStepResult({ name: "PreStart/ReadyToStart" })).toBe("occurred");
    // PrepareAgreement was exited by AgreementSigned, pinned by its step.
    expect(await intro.waitForStepResult({ name: "PreStart/PrepareAgreement:settled" })).toBe("exited");
    // A non-Active update leaves ConfirmStart open...
    await instance.sendEvent({ type: caseFileEvent("worker", "update"), payload: { value: { status: "Pending" } } });
    // ...the Active one exits it (and enters Induction): the criterion the
    // FEEL lowering made unreachable.
    await instance.sendEvent({ type: caseFileEvent("worker", "update"), payload: { value: { status: "Active" } } });
    expect(await intro.waitForStepResult({ name: "DayOne/ConfirmStart:settled" })).toBe("exited");
    const s = await finish(instance);
    expect(s.status).toBe("complete");
    expect((s.output as { file: { worker: { status: string } } }).file.worker.status).toBe("Active");
    await intro.dispose();
  });

  it("does not leave PreStart while a required milestone is missing", async () => {
    const instance = await ONBOARDING.create({ id: "onboarding-partial", params: { file: { worker: { status: "Pending" } } } });
    await instance.sendEvent({ type: completeEvent("PreStart/SignAgreement"), payload: {} });
    await instance.sendEvent({ type: completeEvent("PreStart/DeclareTaxCode"), payload: {} });
    await instance.sendEvent({ type: caseFileEvent("worker", "update"), payload: { value: { status: "Active" } } });
    await new Promise((r) => setTimeout(r, 1500));
    expect((await instance.status()).status).not.toBe("complete");
  });
});
