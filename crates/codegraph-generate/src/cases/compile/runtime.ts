// The runtime a compiled case plan calls (codegraph #971). Hand-written, not
// generated: every primitive here is a named Cloudflare Workflow step, wait or
// sleep, so the instance history reads as the case's plan model. Decisions a
// replay could take differently (a race, a case-file dispatch) are pinned in a
// step: on replay the cached result wins.
// Generated tree copy — DO NOT EDIT.
import type { WorkflowSleepDuration, WorkflowStep } from "cloudflare:workers";

/** The case file: item name → its current value (absent = not created). */
export type CaseFile = Record<string, unknown>;

/** How a plan item ended. */
export type Outcome = string;

/** One plan item's signals. `done` fires on completion / occurrence (the
 * `Complete` / `Occur` on-parts); `ended` fires however the item ended. */
export interface Signal {
  readonly done: Promise<void>;
  readonly ended: Promise<void>;
  end(outcome: Outcome): void;
}

export type Signals<K extends string> = Record<K, Signal>;

/** How an automated task ended, as the host reports it. */
export type AutomatedResult =
  | { kind: "complete"; outputs: [string, unknown][] }
  | { kind: "fault"; errorName: string; message: string };

/** What the host's automated-task runner is handed. It runs its own named
 * steps (the call, its retries), so the step log reads as the task. */
export interface AutomatedTask {
  step: WorkflowStep;
  path: string;
  item: string;
  file: CaseFile;
  /** The session whose action enabled the task (`user:<id>` …), pinned in a
   * step; `null` = the case plane's System principal. */
  launcher: string | null;
}

/** A human task opening or closing (the task index write). */
export interface TaskChange {
  item: string;
  path: string;
  role: string | null;
  state: "open" | "closed";
  /** The session that completed it (`closed` only). */
  actor: string | null;
}

/** What the host wires in. */
export interface CaseHooks {
  /** An automated (service / decision) task. */
  automated(task: AutomatedTask): Promise<AutomatedResult>;
  /** A human task opening or closing: the task index write. */
  task?(change: TaskChange): Promise<void>;
  /** A milestone occurring: its `emits` publish inside the milestone step. */
  occurred?(path: string, item: string): Promise<void>;
  /** A stage completing: its still-open human tasks leave the index. */
  stageClosed?(stage: string): Promise<void>;
}

/** The payload every typed event may carry: the authorized session. */
interface Issued {
  actor?: string | null;
}

/** The event type completing a human task at `path`. */
export function completeEvent(path: string): string {
  return `complete-${slug(path)}`;
}

/** The event type delivering a case-file transition. */
export function caseFileEvent(item: string, transition: string): string {
  return `casefile-${slug(item)}-${slug(transition)}`;
}

/** The event type planning a discretionary item into a stage. */
export function planEvent(stage: string): string {
  return `plan-${slug(stage)}`;
}

function slug(text: string): string {
  return text.replace(/[^A-Za-z0-9_-]/g, "-").slice(0, 90);
}

// ── If-part helpers (compiled conditions read the case file through these) ──

/** `item = {}`: the item was never created (or was deleted). */
export function absent(file: CaseFile, item: string): boolean {
  const value = file[item];
  return value === undefined || value === null;
}

/** `count(item)`: the item's cardinality. */
export function count(file: CaseFile, item: string): number {
  const value = file[item];
  if (Array.isArray(value)) return value.length;
  return value === undefined || value === null ? 0 : 1;
}

/** `item.a.b`: a field below an item (`null` when any hop is missing). */
export function field(file: CaseFile, item: string, path: string[]): unknown {
  let value: unknown = file[item];
  for (const key of path) {
    if (value === null || typeof value !== "object") return null;
    value = (value as Record<string, unknown>)[key];
  }
  return value ?? null;
}

// The longest single wait Workflows allows; a longer human wait re-arms.
const LONGEST_WAIT: WorkflowSleepDuration = "365 days";

interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
  reject(reason: unknown): void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface Subscriber {
  armed: boolean;
  cond: (file: CaseFile) => boolean;
  fire: Deferred<void>;
}

export class CaseRun {
  readonly file: CaseFile;
  private readonly failure = deferred<never>();
  private readonly subscribers = new Map<string, Subscriber>();
  /** Sentries a pinned dispatch already fired (a replay can see the cached
   * dispatch before the sentry re-registers). */
  private readonly fired = new Set<string>();
  /** The session behind the most recent completion or planning event. */
  private lastActor: string | null = null;

  constructor(
    private readonly step: WorkflowStep,
    file: CaseFile,
    private readonly hooks: CaseHooks,
    /** The session that started the case: it launches the automated tasks
     * that open before any other session acts. */
    starter: string | null = null,
  ) {
    this.file = file;
    this.lastActor = starter;
    this.failure.promise.catch(() => undefined);
  }

  /** One signal per plan item. */
  signals<K extends string>(ids: readonly K[]): Signals<K> {
    const out = {} as Signals<K>;
    for (const id of ids) {
      const done = deferred<void>();
      const ended = deferred<void>();
      out[id] = {
        done: done.promise,
        ended: ended.promise,
        end(outcome: Outcome) {
          if (outcome === "completed" || outcome === "occurred") done.resolve();
          ended.resolve();
        },
      };
    }
    return out;
  }

  /** Run a plan item concurrently; its failure fails the case. */
  item(signal: Signal, body: () => Promise<Outcome>): void {
    body().then(
      (outcome) => signal.end(outcome),
      (error: unknown) => this.failure.reject(error),
    );
  }

  /** Await `work`, failing fast when any concurrent item failed. */
  guard<T>(work: Promise<T>): Promise<T> {
    return Promise.race([work, this.failure.promise]);
  }

  /** A human task: a named wait completed by `completeEvent(path)`. */
  async human(path: string, item: string, role: string | null): Promise<void> {
    if (this.hooks.task) {
      const task = this.hooks.task;
      await this.step.do(`${path}:open`, async () => {
        await task({ item, path, role, state: "open", actor: null });
        return true;
      });
    }
    const event = (await this.waitLong(path, completeEvent(path))) as Issued | null;
    const actor = event?.actor ?? null;
    this.lastActor = actor;
    if (this.hooks.task) {
      const task = this.hooks.task;
      await this.step.do(`${path}:closed`, async () => {
        await task({ item, path, role, state: "closed", actor });
        return true;
      });
    }
  }

  /** A milestone: a named step, so the history shows it occurring. Its
   * `emits` publish inside the step (at least once). */
  async milestone(path: string): Promise<void> {
    const occurred = this.hooks.occurred;
    const item = path.slice(path.lastIndexOf("/") + 1);
    await this.step.do(path, async () => {
      if (occurred) await occurred(path, item);
      return "occurred";
    });
  }

  /** A stage completing (CMMN terminates its open children): the host
   * closes their task-index rows, so the case API refuses them. */
  async stageClosed(stage: string): Promise<void> {
    const closed = this.hooks.stageClosed;
    if (!closed) return;
    await this.step.do(`${stage}:closed`, async () => {
      await closed(stage);
      return true;
    });
  }

  /** A timer event listener: a named sleep. */
  async timer(path: string, millis: number): Promise<void> {
    await this.step.sleep(path, millis);
  }

  /** An automated task: the host runs it in its own named steps; its
   * outputs land in the case file. A fault ends the item `faulted` (its
   * `Complete` on-parts never fire). */
  async automated(path: string, item: string): Promise<Outcome> {
    const current = this.lastActor;
    const launcher = await this.step.do(`${path}:launcher`, async () => current);
    const result = await this.hooks.automated({ step: this.step, path, item, file: this.file, launcher });
    if (result.kind === "fault") return "faulted";
    for (const [key, value] of result.outputs) this.file[key] = value;
    return "completed";
  }

  /** A race (an exit criterion, several entry criteria) pinned by a step:
   * the first contender to settle wins, and a replay reads the cached
   * winner whatever the promises resolve to the second time. */
  async settle(name: string, contenders: Record<string, Promise<unknown>>): Promise<Outcome> {
    const racing = Object.entries(contenders).map(([key, promise]) => {
      const keyed = promise.then(() => key);
      keyed.catch(() => undefined);
      return keyed;
    });
    const winner = await Promise.race(racing);
    return this.step.do(name, async () => winner);
  }

  /** Keep the case file current from `caseFileEvent(item, transition)`,
   * and fire the armed sentries whose condition then holds. The dispatch is
   * pinned per event, so a replay fires the same sentries. */
  listen(item: string, transition: string): void {
    const type = caseFileEvent(item, transition);
    // The item the case started with: its creation is the case's first
    // `create` transition (a stage entering `on <item>.create` opens at start).
    const seeded = transition === "create" && !absent(this.file, item);
    const loop = async () => {
      for (let n = 0; ; n += 1) {
        const event =
          seeded && n === 0
            ? { value: this.file[item] }
            : await this.waitLong(`casefile:${item}:${transition}#${n}`, type);
        const payload = (event ?? {}) as { value?: unknown };
        this.file[item] = transition === "delete" ? null : (payload.value ?? null);
        const fired = await this.step.do(`casefile:${item}:${transition}#${n}:fired`, async () =>
          [...this.subscribers.entries()]
            .filter(([key, sub]) => key.startsWith(`${type}|`) && sub.armed && sub.cond(this.file))
            .map(([key]) => key),
        );
        for (const key of fired) {
          const sub = this.subscribers.get(key);
          if (sub === undefined) {
            this.fired.add(key);
          } else {
            this.subscribers.delete(key);
            sub.fire.resolve();
          }
        }
      }
    };
    loop().catch((error: unknown) => this.failure.reject(error));
  }

  /** A sentry over a case-file on-part (+ compiled if-part): resolves at the
   * first transition, after it is armed, for which `cond` holds. */
  caseFile(sentry: string, item: string, transition: string, cond: (file: CaseFile) => boolean): Promise<void> {
    const key = `${caseFileEvent(item, transition)}|${sentry}`;
    if (this.fired.delete(key)) return Promise.resolve();
    const fire = deferred<void>();
    this.subscribers.set(key, { armed: true, cond, fire });
    return fire.promise;
  }

  /** A planning table: each `planEvent(stage)` naming one of `options`
   * starts that discretionary item as a branch of its own. */
  plan(stage: string, options: string[], start: (item: string, n: number) => Promise<void>): void {
    const loop = async () => {
      for (let n = 0; ; n += 1) {
        const event = (await this.waitLong(`plan:${stage}#${n}`, planEvent(stage))) as
          | ({ item?: string } & Issued)
          | null;
        const item = event?.item;
        if (event?.actor !== undefined) this.lastActor = event.actor;
        if (item !== undefined && options.includes(item)) {
          start(item, n).catch((error: unknown) => this.failure.reject(error));
        }
      }
    };
    loop().catch((error: unknown) => this.failure.reject(error));
  }

  /** `waitForEvent` with no practical deadline: the 365-day limit re-arms. */
  private async waitLong(name: string, type: string): Promise<unknown> {
    for (let attempt = 0; ; attempt += 1) {
      try {
        const event = await this.step.waitForEvent(attempt === 0 ? name : `${name}~${attempt}`, {
          type,
          timeout: LONGEST_WAIT,
        });
        return event.payload;
      } catch (error) {
        if (!isTimeout(error)) throw error;
      }
    }
  }
}

function isTimeout(error: unknown): boolean {
  return error instanceof Error && /timed? ?out/i.test(error.message);
}
