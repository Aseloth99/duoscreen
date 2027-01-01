/**
 * The only door to the Rust backend. Inside the app it is Tauri's `invoke` and the "duo://..." events; in the vite dev
 * server without Tauri (screenshots, layout work) a mock answers instead. The mock is imported dynamically behind
 * `import.meta.env.DEV`, so a production build does not contain it.
 */
import type { AppState, TrayMenuState, UpdateStatus } from "./api";

/** Every command the backend offers (api.ts lists them with their arguments). */
export const COMMANDS = [
  "get_state",
  "save_settings",
  "set_role",
  "pair_device",
  "pair_address",
  "confirm_pairing",
  "forget_device",
  "connect_device",
  "disconnect",
  "show_stream",
  "set_autostart",
  "reset_settings",
  "open_link",
  "send_files",
  "pick_files",
  "cancel_transfer",
  "open_received_folder",
  "toast_hide",
  "window_minimize",
  "window_toggle_maximize",
  "window_hide",
  "window_start_drag",
  "quit_app",
  "open_windows_settings",
  "export_diagnostics",
  "session_history",
  "wake_device",
  "add_virtual_mode",
  "set_extend_side",
  "test_link",
  "code_new",
  "code_join",
  "code_cancel",
  "clear_session_history",
  "get_update",
  "check_update_now",
  "start_update",
  "install_update_now",
  "cancel_update",
  "decline_update",
  "tray_menu_state",
  "tray_menu_action",
  "tray_menu_size",
  "tray_menu_hide",
] as const;
export type Command = (typeof COMMANDS)[number];

export const STATE_EVENT = "duo://state";
export const UPDATE_EVENT = "duo://update";
export const OPEN_UPDATE_EVENT = "duo://open-update";
export const OPEN_SETTINGS_EVENT = "duo://open-settings";
export const MENU_STATE_EVENT = "duo://menu-state";
export const MENU_SHOWN_EVENT = "duo://menu-shown";
export const TOAST_EVENT = "duo://toast";

export interface Backend {
  call(cmd: Command, args?: Record<string, unknown>): Promise<unknown>;
  onState(cb: (s: AppState) => void): Promise<() => void>;
  onUpdate(cb: (u: UpdateStatus) => void): Promise<() => void>;
  /** The tray's "Güncelle · vX". */
  onOpenUpdate(cb: () => void): Promise<() => void>;
  /** The tray's "Ayarlar". */
  onOpenSettings(cb: () => void): Promise<() => void>;
  /** The tray menu window: its state changed (`shown` false) or it is being shown (`shown` true). */
  onMenu(cb: (state: TrayMenuState, shown: boolean) => void): Promise<() => void>;
  /** The file notice window: a newer outcome is in the state. */
  onToast(cb: () => void): Promise<() => void>;
  /** Files are dragged over the window (true) or left / were dropped (false). Rust sends the dropped files itself. */
  onDragOver(cb: (over: boolean) => void): Promise<() => void>;
}

const inTauri = (): boolean => typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

let chosen: Promise<Backend> | null = null;

function backend(): Promise<Backend> {
  if (chosen) return chosen;
  if (inTauri()) {
    chosen = (async () => {
      const { invoke } = await import("@tauri-apps/api/core");
      const { listen } = await import("@tauri-apps/api/event");
      return {
        call: (cmd, args) => invoke(cmd, args ?? {}),
        onState: async (cb) => listen<AppState>(STATE_EVENT, (e) => cb(e.payload)),
        onUpdate: async (cb) => listen<UpdateStatus>(UPDATE_EVENT, (e) => cb(e.payload)),
        onOpenUpdate: async (cb) => listen(OPEN_UPDATE_EVENT, () => cb()),
        onOpenSettings: async (cb) => listen(OPEN_SETTINGS_EVENT, () => cb()),
        onMenu: async (cb) => {
          const offs = await Promise.all([
            listen<TrayMenuState>(MENU_STATE_EVENT, (e) => cb(e.payload, false)),
            listen<TrayMenuState>(MENU_SHOWN_EVENT, (e) => cb(e.payload, true)),
          ]);
          return () => offs.forEach((off) => off());
        },
        onToast: async (cb) => listen(TOAST_EVENT, () => cb()),
        onDragOver: async (cb) => {
          // Tauri's own drag-and-drop events of this window (the paths are not needed here)
          const offs = await Promise.all([
            listen("tauri://drag-enter", () => cb(true)),
            listen("tauri://drag-leave", () => cb(false)),
            listen("tauri://drag-drop", () => cb(false)),
          ]);
          return () => offs.forEach((off) => off());
        },
      } satisfies Backend;
    })();
  } else if (import.meta.env.DEV) {
    chosen = import("./mock").then((m) => m.createMock(window.location.search));
  } else {
    chosen = Promise.reject(new Error("DuoScreen UI runs inside the DuoScreen app only"));
  }
  return chosen;
}

/** Run a backend command. Commands that change something answer with the new state (see api.ts). */
export async function call<T = AppState>(cmd: Command, args?: Record<string, unknown>): Promise<T> {
  return (await (await backend()).call(cmd, args)) as T;
}

/** Hear every new state from the backend; returns the function that stops listening. */
export async function onState(cb: (s: AppState) => void): Promise<() => void> {
  return (await backend()).onState(cb);
}

/** Hear every change of the update status. */
export async function onUpdate(cb: (u: UpdateStatus) => void): Promise<() => void> {
  return (await backend()).onUpdate(cb);
}

/** Hear the tray's "Güncelle · vX". */
export async function onOpenUpdate(cb: () => void): Promise<() => void> {
  return (await backend()).onOpenUpdate(cb);
}

/** Hear the tray's "Ayarlar". */
export async function onOpenSettings(cb: () => void): Promise<() => void> {
  return (await backend()).onOpenSettings(cb);
}

/** The file notice window: hear that a newer outcome is in the state. */
export async function onToast(cb: () => void): Promise<() => void> {
  return (await backend()).onToast(cb);
}

/** Files dragged over the window (the drop zone lights up). */
export async function onDragOver(cb: (over: boolean) => void): Promise<() => void> {
  return (await backend()).onDragOver(cb);
}

/** The tray menu window: hear its state changes and its showing. */
export async function onMenu(cb: (state: TrayMenuState, shown: boolean) => void): Promise<() => void> {
  return (await backend()).onMenu(cb);
}
