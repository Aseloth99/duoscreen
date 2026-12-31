/**
 * The colour of an icon where icons are read, not pressed all day: menus and the settings' pages (`<Icon … hued />`).
 * One table for every app, so that a folder or a trash can looks the same everywhere. An icon that is not here keeps the
 * colour of its text: arrows, check marks, the plain "x". The colours are the --hue-* of base.css.
 */
const HUES: Record<string, string> = {
  // what it is about
  file: "blue", text: "blue", clock: "blue", history: "blue", calendar: "blue", cpu: "blue", info: "blue", globe: "blue", language: "blue", search: "blue", list: "blue", sort: "blue", details: "blue",
  home: "teal", disc: "violet", usb: "teal", wrench: "blue",
  folder: "orange", folderPlus: "orange", archive: "orange", key: "orange", bell: "orange",
  image: "green", camera: "green", crop: "green", resize: "green",
  video: "violet", slides: "violet", cut: "violet", window: "violet", squares: "violet", app: "violet", panel: "violet", print: "violet", grid: "violet", album: "violet", layers: "violet", tray: "violet",
  music: "pink", sound: "pink", volume: "pink", mute: "pink", subtitles: "pink", palette: "pink", chat: "pink",
  star: "yellow", starFull: "yellow", starFilled: "yellow", sun: "yellow", bolt: "yellow", gauge: "yellow", sparkle: "yellow",
  // the parts of the computer, like PulseTray's cards
  memory: "violet", gpu: "pink", network: "teal", wifi: "blue", system: "teal", processes: "blue", npu: "yellow", battery: "green", disk: "orange", sensors: "red", ping: "teal", heart: "red", alert: "orange", diagnose: "teal",
  // what it does
  play: "green", save: "green", download: "green", update: "green", shield: "green", lock: "green", rocket: "green",
  pause: "orange", eraser: "orange",
  edit: "blue", pen: "blue", sliders: "blue", gear: "blue", monitor: "blue", laptop: "blue", moon: "violet",
  copy: "teal", clipboard: "teal", external: "teal", upload: "teal", send: "teal", swap: "teal", compare: "teal", link: "teal", keyboard: "teal", contrast: "teal", eye: "teal", eyeoff: "teal", eyeOff: "teal", pin: "teal", fit: "teal", plug: "teal",
  refresh: "teal", sync: "teal", undo: "teal", loop: "teal", turnRight: "teal", turnLeft: "teal",
  trash: "red", power: "red", ban: "red", stop: "red",
};

/** The CSS colour of an icon, undefined = the colour of the text around it. */
export const hue = (icon: string): string | undefined => (Object.hasOwn(HUES, icon) ? `var(--hue-${HUES[icon]})` : undefined);
export const HUE_NAMES = [...new Set(Object.values(HUES))];
