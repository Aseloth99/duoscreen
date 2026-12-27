/** What this app tells the shared parts of the page (Ortak/ui). */
import type { Accent, Design } from "./api";

/** Its own look: the default, and the first choice in Settings. */
export const DEFAULT_DESIGN: Design = "neumorphic";
/** Its colour until another one is picked (the backend's default too). */
export const DEFAULT_ACCENT: Accent = "teal";
