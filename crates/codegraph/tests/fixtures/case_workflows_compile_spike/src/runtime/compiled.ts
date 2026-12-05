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

/** What the host wires in. */
export interface CaseHooks {
  /** An automated (service / decision) task's work, run inside its step. */
  automated(item: string, file: CaseFile): Promise<unknown>;
  /** A human task opening or closing: the task index write. */
  task?(change: { item: string; path: string; role: string | null; state: "open" | "closed" }): Promise<void>;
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

  constructor(
    private readonly step: WorkflowStep,
    file: CaseFile,
    private readonly hooks: CaseHooks,
  ) {
    this.file = file;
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
        await task({ item, path, role, state: "open" });
        return true;
      });
    }
    await this.waitLong(path, completeEvent(path));
    if (this.hooks.task) {
      const task = this.hooks.task;
      await this.step.do(`${path}:closed`, async () => {
        await task({ item, path, role, state: "closed" });
        return true;
      });
    }
  }

  /** A milestone: a named step, so the history shows it occurring. */
  async milestone(path: string): Promise<void> {
    await this.step.do(path, async () => "occurred");
  }

  /** A timer event listener: a named sleep. */
  async timer(path: string, millis: number): Promise<void> {
    await this.step.sleep(path, millis);
  }

  /** An automated task: its work inside a named, retried step. */
  async automated(path: string, item: string): Promise<void> {
    const hooks = this.hooks;
    const file = this.file;
    await this.step.do(path, async () => {
      const result = await hooks.automated(item, file);
      return result === undefined ? null : JSON.parse(JSON.stringify(result));
    });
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
        const event = (await this.waitLong(`plan:${stage}#${n}`, planEvent(stage))) as { item?: string } | null;
        const item = event?.item;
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
