/**
 * The update on offer and what is happening to it, kept in step with the backend through its "update" event
 * (app-shell's update.rs, over the backend door of backend.ts). One store for Settings > Updates and the title-bar
 * indicator; the tray menu is built by the backend itself.
 */
import type { UpdateStatus } from "./api";
import { call, onOpenUpdate, onUpdate } from "./backend";

/** What the last "Güncellemeleri Denetle" press found (shown under the button). */
export type CheckResult = "" | "checking" | "upToDate" | "offer" | "failed" | "dev";

/** The check is often instant; the spinner stays a moment so the press visibly does something. */
const MIN_CHECK_MS = 1200;

class UpdateStore {
  status = $state<UpdateStatus | null>(null);
  check = $state<CheckResult>("");
  /** Bytes per second while downloading, smoothed. */
  speed = $state(0);
  #last: { t: number; done: number } | null = null;

  offer = $derived(this.status?.offer ?? null);
  phase = $derived(this.status?.phase.state ?? "idle");

  /** Follows the backend; `openUpdate` runs when the tray's "Güncelle · vX" is chosen (an app that opens it another way
   * leaves it out). */
  async start(openUpdate?: () => void): Promise<void> {
    await onUpdate((u) => this.apply(u));
    if (openUpdate) await onOpenUpdate(openUpdate);
    await this.refresh();
  }

  async refresh(): Promise<void> {
    try {
      this.apply(await call<UpdateStatus>("get_update"));
    } catch {
      /* no backend: nothing on offer */
    }
  }

  apply(u: UpdateStatus): void {
    const was = this.status;
    if (u.phase.state === "downloading") {
      const now = performance.now();
      if (was?.phase.state !== "downloading" || u.done < (this.#last?.done ?? 0)) {
        this.speed = 0;
        this.#last = { t: now, done: u.done };
      } else if (this.#last && now - this.#last.t >= 150) {
        const inst = ((u.done - this.#last.done) / (now - this.#last.t)) * 1000;
        this.speed = this.speed ? this.speed * 0.6 + inst * 0.4 : inst;
        this.#last = { t: now, done: u.done };
      }
    } else {
      this.speed = 0;
      this.#last = null;
    }
    this.status = u;
  }

  /** "Güncellemeleri Denetle". */
  async checkNow(): Promise<void> {
    if (this.check === "checking") return;
    this.check = "checking";
    const started = performance.now();
    let next: CheckResult = "failed";
    try {
      const r = await call<string>("check_update_now");
      next = r === "dev" ? "dev" : r.startsWith("offer:") ? "offer" : "upToDate";
      await this.refresh();
    } catch {
      next = "failed";
    }
    const left = MIN_CHECK_MS - (performance.now() - started);
    if (left > 0) await new Promise((done) => setTimeout(done, left));
    this.check = next;
  }

  /** "Güncelle": download (or join the running download), then install and restart as soon as nothing is in the way.
   *  Returns false when there was nothing to install. */
  async go(): Promise<boolean> {
    try {
      await call<null>("start_update");
      await this.refresh();
      return true;
    } catch {
      if (this.status) this.status = { ...this.status, phase: { state: "failed", error: "no_offer" } };
      return false;
    }
  }

  /** "Şimdi Kur": install the downloaded update although something is in the way (`Shell::moment`). */
  async installNow(): Promise<void> {
    try {
      await call<boolean>("install_update_now");
    } catch {
      /* the status says what happened */
    }
  }

  async cancel(): Promise<void> {
    try {
      await call<boolean>("cancel_update");
      await this.refresh();
    } catch {
      /* nothing to cancel */
    }
  }

  /** "Daha Sonra": this version is no longer installed by itself (the indicator and "Güncelle" stay). */
  async later(): Promise<void> {
    if (!this.offer) return;
    try {
      await call<boolean>("decline_update");
      await this.refresh();
    } catch {
      /* nothing on offer */
    }
  }
}

export const update = new UpdateStore();
