// Case Onboarding, compiled from its plan model (codegraph #971): every stage,
// task, milestone and timer below is a named Workflow step or wait, so the
// instance's history reads as the case. Generated — DO NOT EDIT.
import { field, type CaseFile, type CaseRun, type Signals } from "../runtime/compiled";

export const PLAN_ITEMS = ["AgreementSigned", "ChaseOutstanding", "ConfirmStart", "DayOne", "DeclareTaxCode", "EnrolBenefits", "Induction", "Onboarding_plan", "PayReady", "PreStart", "PreStartOverdue", "PrepareAgreement", "ReadyToStart", "SetUpPay", "SignAgreement", "TaxCodeDeclared", "VerifyWorkRights"] as const;
type Sig = Signals<(typeof PLAN_ITEMS)[number]>;

export async function plan(rt: CaseRun): Promise<void> {
  const file = rt.file;
  const sig: Sig = rt.signals(PLAN_ITEMS);
  rt.listen("worker", "create");
  rt.listen("worker", "update");
  await rt.guard(stage_Onboarding_plan(rt, sig, file));
}

/** Stage Onboarding_plan. */
async function stage_Onboarding_plan(rt: CaseRun, sig: Sig, file: CaseFile): Promise<"completed"> {
  void file;
  rt.item(sig["PreStart"], async () => {
    await rt.caseFile("sentry_PreStart_entry_0", "worker", "create", (file) => true);
    await stage_PreStart(rt, sig, file);
    return "completed";
  });
  rt.item(sig["DayOne"], async () => {
    await sig["ReadyToStart"].done;
    await stage_DayOne(rt, sig, file);
    return "completed";
  });
  // Completes when its autoComplete items have; its open tasks then close.
  await Promise.all([sig["PreStart"].ended, sig["DayOne"].ended]);
  await rt.stageClosed("Onboarding_plan");
  return "completed";
}

/** Stage DayOne. */
async function stage_DayOne(rt: CaseRun, sig: Sig, file: CaseFile): Promise<"completed"> {
  void file;
  rt.item(sig["ConfirmStart"], async () => {
    // Exit criterion: the work races the exit, pinned by a step.
    return rt.settle("DayOne/ConfirmStart:settled", { completed: rt.human("DayOne/ConfirmStart", "ConfirmStart", "hr"), exited: rt.caseFile("sentry_ConfirmStart_exit_0", "worker", "update", (file) => field(file, "worker", ["status"]) === "Active") });
  });
  rt.item(sig["Induction"], async () => {
    await rt.caseFile("sentry_Induction_entry_0", "worker", "update", (file) => field(file, "worker", ["status"]) === "Active");
    await rt.human("DayOne/Induction", "Induction", "manager");
    return "completed";
  });
  // Planning table: discretionary items planned at runtime.
  rt.plan("DayOne", ["EnrolBenefits"], (planned, n) => {
    switch (planned) {
      case "EnrolBenefits":
        return rt.human(`DayOne/EnrolBenefits#${n}`, "EnrolBenefits", "newHire");
      default:
        return Promise.resolve();
    }
  });
  // Completes when its required items have; its open tasks then close.
  await Promise.all([sig["ConfirmStart"].ended]);
  await rt.stageClosed("DayOne");
  return "completed";
}

/** Stage PreStart. */
async function stage_PreStart(rt: CaseRun, sig: Sig, file: CaseFile): Promise<"completed"> {
  void file;
  rt.item(sig["PrepareAgreement"], async () => {
    // Exit criterion: the work races the exit, pinned by a step.
    return rt.settle("PreStart/PrepareAgreement:settled", { completed: rt.human("PreStart/PrepareAgreement", "PrepareAgreement", "hr"), exited: sig["AgreementSigned"].done });
  });
  rt.item(sig["SignAgreement"], async () => {
    await rt.human("PreStart/SignAgreement", "SignAgreement", "newHire");
    return "completed";
  });
  rt.item(sig["DeclareTaxCode"], async () => {
    await rt.human("PreStart/DeclareTaxCode", "DeclareTaxCode", "newHire");
    return "completed";
  });
  rt.item(sig["SetUpPay"], async () => {
    await rt.human("PreStart/SetUpPay", "SetUpPay", "payroll");
    return "completed";
  });
  rt.item(sig["PreStartOverdue"], async () => {
    await rt.timer("PreStart/PreStartOverdue", 1209600000);
    return "occurred";
  });
  rt.item(sig["ChaseOutstanding"], async () => {
    await sig["PreStartOverdue"].done;
    // Exit criterion: the work races the exit, pinned by a step.
    return rt.settle("PreStart/ChaseOutstanding:settled", { completed: rt.human("PreStart/ChaseOutstanding", "ChaseOutstanding", "hr"), exited: sig["ReadyToStart"].done });
  });
  rt.item(sig["AgreementSigned"], async () => {
    await sig["SignAgreement"].done;
    await rt.milestone("PreStart/AgreementSigned");
    return "occurred";
  });
  rt.item(sig["TaxCodeDeclared"], async () => {
    await sig["DeclareTaxCode"].done;
    await rt.milestone("PreStart/TaxCodeDeclared");
    return "occurred";
  });
  rt.item(sig["PayReady"], async () => {
    await sig["SetUpPay"].done;
    await rt.milestone("PreStart/PayReady");
    return "occurred";
  });
  rt.item(sig["ReadyToStart"], async () => {
    await Promise.all([sig["AgreementSigned"].done, sig["TaxCodeDeclared"].done, sig["PayReady"].done]);
    await rt.milestone("PreStart/ReadyToStart");
    return "occurred";
  });
  // Planning table: discretionary items planned at runtime.
  rt.plan("PreStart", ["VerifyWorkRights"], (planned, n) => {
    switch (planned) {
      case "VerifyWorkRights":
        return rt.human(`PreStart/VerifyWorkRights#${n}`, "VerifyWorkRights", "hr");
      default:
        return Promise.resolve();
    }
  });
  // Completes when its required items have; its open tasks then close.
  await Promise.all([sig["AgreementSigned"].ended, sig["TaxCodeDeclared"].ended, sig["PayReady"].ended]);
  await rt.stageClosed("PreStart");
  return "completed";
}
