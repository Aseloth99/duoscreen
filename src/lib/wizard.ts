/**
 * The setup wizard's steps and how it moves between them (pure; tested with node --test). Wizard.svelte shows them.
 */
import type { Role } from "./api";

export type Step = "role" | "pair" | "virtual" | "firewall" | "test";

/** Role -> pairing -> (sender only) virtual screen -> firewall -> connection test. */
export function wizardSteps(role: Role): Step[] {
  return role === "receiver" ? ["role", "pair", "firewall", "test"] : ["role", "pair", "virtual", "firewall", "test"];
}

/** Where the wizard opens: at the role cards on the first run, at pairing when reopened with a role chosen. */
export function startStep(role: Role): number {
  return role === "none" ? 0 : 1;
}

/**
 * Geri: every step after the first goes back to the one before it (the role step too: its cards then show the
 * role already chosen, and İleri goes on with it). Nothing is undone on the way back.
 */
export function backFrom(i: number): number {
  return Math.max(0, i - 1);
}

/** İleri: the next step, never past the last one (the role step only goes on once a role is chosen). */
export function nextFrom(i: number, steps: readonly Step[], role: Role): number {
  if (steps[i] === "role" && role === "none") return i;
  return Math.min(steps.length - 1, i + 1);
}
