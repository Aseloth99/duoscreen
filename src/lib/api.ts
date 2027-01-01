/**
 * The contract between the Svelte UI and the Rust backend (src-tauri/src/commands.rs).
 *
 * Every type here is the JSON the backend sends (serde, camelCase). The UI never talks to the video pipeline: the
 * picture goes through a native Direct3D window on the receiver, not through the web view.
 *
 * Commands (all return the new AppState unless noted):
 *   get_state()                          -> AppState
 *   save_settings({ settings })          -> AppState   the changed fields (Partial<Settings>): merged field by field
 *                                                     over the current ones, then validated and clamped; a value the
 *                                                     backend does not know keeps the current one
 *   set_role({ role })                   -> AppState
 *   pair_device({ id })                  -> AppState   sender: start pairing with a found receiver
 *   pair_address({ addr })               -> AppState   sender: pair with "192.168.1.50", "192.168.1.50:39501" or a
 *                                                     computer name; not found = session.error "errAddress"
 *   confirm_pairing({ accept })          -> AppState   both sides: the codes match (true) / cancel (false)
 *   forget_device({ id })                -> AppState
 *   connect_device({ id })               -> AppState   sender: start sharing to a paired receiver
 *   disconnect()                         -> AppState   sender: stop sharing / receiver: end the session; an error
 *                                                     shown while no session runs is cleared
 *   show_stream()                        -> AppState   receiver: open the full-screen picture again after Esc
 *   set_autostart({ enabled })           -> AppState   "Açılışta Başlat" (HKCU Run value)
 *   reset_settings()                     -> AppState   "Varsayılanlara Sıfırla": every setting as on the first day but the
 *                                                     role, the name, the port, the screen, connecting and "Açılışta Başlat";
 *                                                     paired computers stay
 *   open_link({ url })                   -> boolean    the app's own website, in the browser (nothing else is opened)
 *   send_files({ paths })                -> AppState   "Dosya Aktarımı": files and folders to the other computer over
 *                                                     the running session (the window's drop zone is handled in Rust);
 *                                                     refused = files.last with ok false and the reason key
 *   pick_files({ folders })              -> AppState   "Dosya Seç…" / "Klasör Seç…": Windows' open dialog, then
 *                                                     send_files; nothing chosen = nothing happens
 *   cancel_transfer()                    -> AppState   "Vazgeç": stops the transfer on its way (either direction)
 *   open_received_folder()               -> null       "Klasörü Aç": Downloads\DuoScreen in Explorer (nothing in it
 *                                                     is ever opened by DuoScreen)
 *   toast_hide()                         -> null       the file notice window closes itself (ignored elsewhere)
 *   window_minimize() / window_toggle_maximize() / window_hide() / window_start_drag() / quit_app()   -> null
 *   open_windows_settings({ page })      -> null       "display" (ms-settings:display), "quiet" (ms-settings:quiethours,
 *                                                     Focus Assist / "Rahatsız Etme"), "network" or "vdd" (the virtual
 *                                                     display driver's official releases page, "Sürücüyü Kur");
 *                                                     (ms-settings:network-status): the user changes things there,
 *                                                     DuoScreen never changes the display or network setup itself
 *   export_diagnostics()                 -> string     writes a zip of the logs, settings (no keys) and link numbers
 *                                                     to Downloads and returns its path; fails with a message
 *   test_link({ id })                    -> AppState   sender: "Bağlantıyı Test Et" (~10 s) with a paired receiver; a
 *                                                     running session pauses for it; the outcome is in linkTest
 *   code_new()                           -> AppState   "Kodla Bağlan" > "Yeni Kod": this PC shows a new 9-digit code
 *                                                     (10 minutes) and waits for the other computer (see `code`)
 *   code_join({ code })                  -> AppState   "Kodla Bağlan" > "Bağlan": the code the other computer shows
 *                                                     ("482-913-275", any grouping); a malformed one = code.stage
 *                                                     "failed" with hint "codeHintFormat"
 *   code_cancel()                        -> AppState   "Vazgeç": no more attempts with the code (a session it found
 *                                                     goes on)
 *   add_virtual_mode()                   -> AppState   "Çözünürlüğü Ekle": the virtual display driver offers the
 *                                                     receiver's screen size (extend.wanted) from now on (one UAC
 *                                                     prompt; the driver's device restarts); fails with a message
 *   set_extend_side({ side })            -> AppState   "Ekranın Yeri": the extended screen goes to that side of this PC's
 *                                                     primary monitor, now and every time it comes on
 *   wake_device({ id })                  -> number     "Uyandır": Wake-on-LAN broadcast for a paired receiver;
 *                                                     the packets sent, or fails with a message
 *   session_history()                    -> SessionRecord[]   "Son Oturumlar", newest first (at most 100)
 *   clear_session_history()              -> SessionRecord[]   empties it (returns the empty list)
 *   get_update()                         -> UpdateStatus
 *   check_update_now()                   -> string     "Güncellemeleri Denetle": "up_to_date", "offer:<version>" or
 *                                                     "dev" (a development build never updates); fails with a
 *                                                     message when the server could not be asked (after 3 tries)
 *   start_update()                       -> null       "Güncelle": download, then install and restart as soon as no
 *                                                     session runs; fails with "no_offer"
 *   install_update_now()                 -> boolean    "Şimdi Kur": install the downloaded update although a session
 *                                                     runs (it ends); false = nothing downloaded and waiting
 *   cancel_update()                      -> boolean    stop the download
 *   decline_update()                     -> boolean    "Daha Sonra": this version is not installed by itself
 *   tray_menu_state()                    -> TrayMenuState | null   the tray menu window: what it shows now
 *   tray_menu_action({ id })             -> null       the tray menu window: an entry was chosen ("update", "show",
 *                                                     "hide", "settings", "share", "mode", "stream", "files", "theme:<mode>",
 *                                                     "quit"); the
 *                                                     menu closes first. Ignored from any other window
 *   tray_menu_size({ width, height })    -> null       the tray menu window: its card's size (CSS px, frame included)
 *   tray_menu_hide()                     -> null       the tray menu window: Esc / a click beside the card
 * Events:
 *   "duo://state"  payload AppState: on every change and once a second while the window is visible.
 *   "duo://update"  payload UpdateStatus: whenever it changed (offer, phase, progress, what the install waits for).
 *   "duo://open-update"  no payload: the tray's "Güncelle · vX" was chosen (open Settings > Updates).
 *   "duo://open-settings"  no payload: the tray's "Ayarlar" was chosen.
 *   "duo://menu-state"  payload TrayMenuState: to the tray menu window whenever it changed (also while hidden).
 *   "duo://menu-shown"  payload TrayMenuState: to the tray menu window as it is being shown (start fresh).
 *   "duo://toast"  no payload: to the file notice window: a newer outcome is in the state (read it again).
 */

export type Role = "none" | "sender" | "receiver";
export type ThemeMode = "system" | "dark" | "light";
export type DisplayMode = "auto" | "extend" | "mirror";
/** On which side of the sender's primary monitor the extended screen stands. */
export type ExtendSide = "left" | "right" | "above" | "below";
export type LangPref = "auto" | "tr" | "en";
/** "Tasarım": the soft embossed "Neumorfik" look (default) or frosted "Cam" (glass) panels; any theme works with either. */
export type Design = "neumorphic" | "glass";
/** "Renk": the family's ten colours (prefs.ts ACCENTS). */
export type Accent = "cyan" | "blue" | "teal" | "indigo" | "violet" | "rose" | "orange" | "red" | "green" | "yellow";
/** "auto" = H.264 4:2:0 (every PC decodes it); "sharp" = "Keskin Yazı", HEVC 4:4:4 when both PCs support it. */
/** What the tray's menu window shows (src-tauri/src/tray.rs `MenuState`; drawn by src/lib/traymenu.ts). */
export interface TrayMenuState {
  /** Sender with a virtual display driver: what is shared now ("extend" / "mirror"); the menu offers the other one.
   * "" = no switch (a receiver, or no driver). */
  displayMode: "extend" | "mirror" | "";
  /** The window is open: the first entry is "Gizle", otherwise "Göster". */
  windowVisible: boolean;
  role: Role;
  /** Sender: a session runs or is being set up ("Paylaşımı Durdur"). */
  sharing: boolean;
  /** Receiver: the full-screen picture was closed with Esc ("Görüntüyü Yeniden Aç" can be used). */
  streamHidden: boolean;
  /** Windows gave DuoScreen Ctrl+Alt+D: the session entry shows it. */
  hotkey: boolean;
  /** The running session moves files ("Dosya Gönder…" is offered). */
  files: boolean;
  /** The version of the update on offer, or null. */
  offer: string | null;
  theme: ThemeMode;
  style: Design;
  accent: Accent;
  lang: LangPref;
}

/** One finished session ("Son Oturumlar"; history.rs SessionRecord). */
export interface SessionRecord {
  /** Start of the picture (unix ms). */
  started: number;
  seconds: number;
  role: "sender" | "receiver";
  peerName: string;
  codec: string;
  width: number;
  height: number;
  /** Averages over the session. */
  fps: number;
  latencyMs: number;
  lossPct: number;
  mbps: number;
  /** "" = stopped by a user, else the error key. */
  end: string;
}

/** "auto": Keskin Yazı when both sides do HEVC 4:4:4 in hardware, else H.264; "sharp": Keskin Yazı whenever both
 * can; "h264": always H.264 (motion, games). */
export type CodecPref = "auto" | "sharp" | "h264";
/** Parity overhead: auto follows the measured loss; off 0 %, low ~10 %, medium ~20 %, high ~35 %. */
export type FecPref = "auto" | "off" | "low" | "medium" | "high";

export interface Settings {
  role: Role;
  /** Shown to the other PC; defaults to the computer name. 1-40 characters. */
  deviceName: string;
  lang: LangPref;
  theme: ThemeMode;
  /** Default "neumorphic"; a value this UI does not know is shown as "neumorphic" too (prefs.ts resolveDesign). */
  style: Design;
  /** "Renk". Default "teal". */
  accent: Accent;
  /** "Açılışta Başlat". Default ON once a role is picked. */
  autostart: boolean;
  /** Sender: share to the paired receiver as soon as it is found (and again after a drop). Default true. */
  autoConnect: boolean;
  /** Sender: "extend" ("Genişlet": the virtual display, put on the desktop for each session and taken off after it),
   * "mirror" ("Yansıt": captureMonitor) or "auto" (never chosen: extend when a virtual display driver is installed). */
  displayMode: DisplayMode;
  /** Sender, "mirror" only: monitor id to mirror; "" = the primary monitor. Ignored while extending. */
  captureMonitor: string;
  /** Receiver: monitor id the picture is shown on; "" = the primary monitor. */
  presentMonitor: string;
  /** Resolution cap, 0 = no cap (the captured monitor's own size). */
  maxWidth: number;
  maxHeight: number;
  /** 30, 60, 120. Default 60. */
  maxFps: number;
  /** Bitrate cap in Mbps, 5-150. Default 40. The link adapts below it. */
  maxBitrateMbps: number;
  codec: CodecPref;
  fec: FecPref;
  /** First of the three ports (discovery, control, video). Default 39500, allowed 1024-65000. */
  basePort: number;
  /** Sender: above-normal process priority + MMCSS for the capture/encode threads. Default true. */
  highPriority: boolean;
  /** Receiver: present without waiting for vsync (lower latency, may tear). Default false. */
  allowTearing: boolean;
  /** Receiver: "Ekran Boyutu": the extended screen's shorter side the sender should make (0 = this monitor's own
   * resolution; one of SCREEN_SIZES in options.ts). Smaller = everything looks larger. Default 0. */
  screenSize: number;
  /** Receiver: decode in software even when the GPU could (troubleshooting). Default false. */
  softwareDecode: boolean;
  /** Sender: "Yazılımla Kodla": Microsoft's H.264 encoder on the CPU instead of the graphics card's (troubleshooting;
   * at most 1080p and 60 fps). The software encoder also steps in by itself when no hardware one opens. Default false. */
  softwareEncode: boolean;
  /** Sender: "Diğer Bilgisayardan Kontrol": the receiver's mouse and keyboard may use the shared screen while its
   * full-screen picture has the focus. Default false. */
  allowInput: boolean;
  /** "Pilde Güç Tasarrufu": 30 fps and a moderate bitrate while this PC's (or, for a sender, the receiver's) battery is
   * under 30 % or Windows' battery saver is on; back to full speed plugged in or above 40 %. Default true. */
  batterySaver: boolean;
  /** Sender: "Bağlantı Kötüyse Çözünürlüğü Düşür": with the bitrate and frame rate at their floors and the picture
   * still breaking up, the stream goes down step by step (2160p -> 1440p -> 1080p, never below 1080p) and back up
   * when the link has room. Only with a receiver that follows it (newer than 1.1.4). Default true. */
  adaptiveResolution: boolean;
  /** "Kısayol Ctrl+Alt+D": sender starts / stops sharing, receiver opens the picture again. Default true. */
  hotkey: boolean;
  /** "Panoyu Paylaş": copied text goes to the other computer during a session (only when both have it on). Default false. */
  clipboard: boolean;
  /** "Dosya Aktarımı": files and folders can be dragged to the other computer during a session (the full-screen
   * picture, this window, the tray's "Dosya Gönder…"); they land in Downloads\DuoScreen there and are never opened by
   * themselves. Only when both have it on. Default true. */
  fileTransfer: boolean;
  /** Sender: "Sesi Diğer Bilgisayarda Çal": this PC's sound also plays on the receiver during a session (its own
   * speakers keep playing). Only with a receiver that can play it. Default false. */
  audioToPeer: boolean;
  /** "Sunum Modu: Paylaşırken Bildirimleri Gizle": DuoScreen's notices wait while a session runs; a mirroring sender's
   * card suggests Windows' "Rahatsız Etme". Windows' own setting is never changed. Default false. */
  presentationMode: boolean;
  /** "Güncellemeleri Otomatik Denetle": shortly after start-up and every four hours. Default true. */
  autoCheckUpdates: boolean;
  /** "Güncellemeleri Otomatik Kur": download in the background, install when no session runs and the window is
   *  hidden. Default true. Needs autoCheckUpdates. */
  autoInstallUpdates: boolean;
  /** Networks whose "Ortak ağ" warning was closed with "Bir Daha Gösterme" (names, at most 16). Default []. */
  hiddenNetworkWarnings: string[];
  /** "Kodla Bağlan": the relay for the sealed address lists. Hidden (no control in the UI): "" = ntfy.sh. */
  rendezvousUrl: string;
}

export type LinkGrade = "unknown" | "excellent" | "good" | "fair" | "poor";
/** Why the link looks weak; "" = no warning. "weak24" = jitter/loss typical for 2.4 GHz Wi-Fi or a far router. */
export type LinkWarning = "" | "weak24" | "highLoss" | "highJitter" | "lowBandwidth";

/** The parts of the picture's delay (ms), in the order it goes through them. */
export interface Stages {
  /** Both computers measured their half (an older version on the other side does not). */
  known: boolean;
  /** The sharing computer: capture and encoding. */
  prepareMs: number;
  /** Sending, travelling and repairing. */
  networkMs: number;
  /** The second computer: waiting for the decoder and decoding. */
  decodeMs: number;
  /** Waiting for the screen's next refresh. */
  showMs: number;
}

export interface LinkStats {
  grade: LinkGrade;
  warning: LinkWarning;
  rttMs: number;
  jitterMs: number;
  /** Packet loss on the wire, before repair (%). */
  lossPct: number;
  /** Frames that could not be repaired (%). */
  residualLossPct: number;
  bitrateMbps: number;
  targetMbps: number;
  fps: number;
  targetFps: number;
  /** Capture on the sender -> shown on the receiver, estimated with the clock offset (ms); 0 = not known yet. */
  latencyMs: number;
  /** Parity overhead in use (%). */
  fecPct: number;
  /** Counters since the session started. */
  recovered: number;
  retransmits: number;
  keyframes: number;
  /** Where the delay comes from, measured in the last second with a moving picture. */
  stages: Stages;
  /** Pictures that came late enough to be seen as a hitch, in the last minute. */
  lateMinute: number;
  /** Last 60 samples (one per second) for the small charts: newest last. */
  history: { rttMs: number[]; lossPct: number[]; bitrateMbps: number[]; latencyMs: number[] };
}

export type SessionPhase = "idle" | "searching" | "connecting" | "pairing" | "streaming" | "paused" | "error";

export interface Session {
  phase: SessionPhase;
  peerId: string;
  peerName: string;
  peerAddr: string;
  /** "H.264 4:2:0" / "HEVC 4:4:4"; "" when not streaming. */
  codec: string;
  /** i18n key that explains the codec choice, e.g. "sharpPeerCannot"; "" = nothing to explain. */
  codecNote: string;
  width: number;
  height: number;
  encoder: string;
  /** Sender: the picture is encoded on the CPU (Microsoft's software H.264 encoder). */
  encoderSoftware: boolean;
  decoder: string;
  /** i18n key (e.g. "errCapture", "errPeerRejected") or "" ; `errorDetail` carries the raw text for the tooltip. */
  error: string;
  errorDetail: string;
  /** Unix ms when the phase started. */
  since: number;
  /** Receiver: the full-screen picture was closed with Esc while the sender is still sharing. */
  streamHidden: boolean;
  /** Sender: the monitor being shared and whether it is the virtual display (else a monitor is mirrored). */
  sourceName: string;
  sourceVirtual: boolean;
  /** Sender: the shared monitor's size (0 = not known yet). */
  sourceWidth: number;
  sourceHeight: number;
  /** The receiver's mouse and keyboard may use the shared screen in this session (shown on both sides). */
  remoteInput: boolean;
  /** Copied text goes both ways in this session ("Panoyu Paylaş" on both computers). */
  clipboard: boolean;
  /** The receiver's touch screen / pen works on the shared screen in this session (control on, the receiver has one,
   * the sender can play it). Shown on both sides. */
  touch: boolean;
  pen: boolean;
  /** Files can go both ways in this session ("Dosya Aktarımı" on both computers). */
  files: boolean;
  /** "Pilde Güç Tasarrufu" holds the picture back: "local" (this PC's battery), "remote" (the other's) or "". */
  powerSaving: "" | "local" | "remote";
  /** ... at this frame rate (0 = not held), because of "low" (a battery under 30 %) or "saver" (Windows' battery
   * saver); "" from an older receiver that only says it saves. */
  powerFps: number;
  powerReason: "" | "low" | "saver";
  /** "Sesi Diğer Bilgisayarda Çal": the sender's sound plays on the receiver in this session (both sides show it). */
  audio: boolean;
  /** "Kablolu bağlantı": both computers wired at a gigabit or more (the slower side's speed in Mbit/s), 0 = no. */
  cableMbps: number;
  /** The stream's size when a bad link lowered it ("Bağlantı Kötüyse Çözünürlüğü Düşür"); 0 = the full size
   * (`width` x `height`). Shown on both sides. */
  reducedWidth: number;
  reducedHeight: number;
  /** How the two computers reach each other: "lan" (the network), "codeLocal" / "codeDirect" ("Kodla Bağlan": a LAN
   * address, or directly through the routers); "" before a connection. */
  path: SessionPath;
}

export type SessionPath = "" | "lan" | "codeLocal" | "codeDirect";

/** "Kodla Bağlan" (duo-engine status.rs `CodeLink`): the code this PC shows or was given and where finding the other
 * computer is. */
export interface CodeLink {
  /** Code mode is on. */
  active: boolean;
  /** The code was made here (shown with its countdown) or typed here. */
  mine: boolean;
  /** "482-913-275" while this PC shows it, else "". */
  code: string;
  /** Unix ms when the code stops being offered (0 while a session found by it runs). */
  expiresAt: number;
  stage: CodeStage;
  /** The other computer's name as it gave it ("" until found). */
  peerName: string;
  /** i18n key of the probable cause when an attempt failed ("codeHintBlocked", ...), "" otherwise. */
  hint: string;
  detail: string;
}

export type CodeStage = "" | "starting" | "published" | "found" | "trying" | "connected" | "failed" | "expired";

/** A PC found on the network (unauthenticated hint; the pairing proves who it is). */
export interface Peer {
  id: string;
  name: string;
  addr: string;
  role: Role;
  paired: boolean;
  /** Already showing another PC's screen. */
  busy: boolean;
  lastSeenMs: number;
}

export interface TrustedDevice {
  id: string;
  name: string;
  lastAddr: string;
  /** Unix ms. */
  pairedAt: number;
  /** Its network card address is known (learnt in a session): "Uyandır" (Wake-on-LAN) can be offered. */
  canWake: boolean;
}

/** The pairing dialog: both PCs show the same 6-digit code; the user confirms on both. */
export interface PairingPrompt {
  active: boolean;
  /** "482 913" */
  code: string;
  peerName: string;
  peerId: string;
  /** true on the receiver (the other PC asked), false on the sender (this PC asked). */
  incoming: boolean;
  /** This side already pressed "Kodlar Aynı"; waiting for the other side. */
  localConfirmed: boolean;
  /** Unix ms; the dialog closes itself after that. */
  expiresAt: number;
  /** "" while open; "done" | "rejected" | "timeout" | "mismatch" for a moment after it closed. */
  result: string;
}

export interface Monitor {
  id: string;
  name: string;
  width: number;
  height: number;
  hz: number;
  /** A virtual display driver's monitor (e.g. "Virtual Display Driver by MTT"): the one to share. */
  virtual: boolean;
  primary: boolean;
}

export interface Caps {
  gpu: string;
  encoders: string[];
  decoders: string[];
  /** This PC can do its half of "Keskin Yazı" (encode on the sender, decode on the receiver). */
  sharpText: boolean;
  /** Sender: the graphics card's encoder failed again and again in this run: the software one is used until restart. */
  encoderFallback: boolean;
  /** Sender: Windows' software H.264 encoder is there ("Yazılımla Kodla" can be offered). */
  softwareEncoder: boolean;
}

/** "none": no virtual display driver; "off": a driver (and maybe its monitor) but the monitor is not part of the
 * desktop (with "Genişlet", DuoScreen turns it on for a session); "on": it is part of the desktop. */
export type VirtualState = "none" | "off" | "on";

export interface VirtualDisplay {
  state: VirtualState;
  /** The driver's name ("Virtual Display Driver by MTT"), "" when none. */
  driver: string;
  /** The virtual monitor's name ("Linux FHD"), "" when Windows knows none. */
  monitor: string;
}

/** A network this PC is connected to; on a "public" one Windows Firewall blocks incoming connections. */
export interface NetworkInfo {
  name: string;
  category: "public" | "private" | "domain";
}

export interface AppState {
  version: string;
  settings: Settings;
  /** `addrs`: this PC's LAN addresses (the receiver shows them for "Pair by Address" on the sender). */
  identity: { id: string; name: string; fingerprint: string; addrs: string[] };
  session: Session;
  link: LinkStats;
  peers: Peer[];
  trusted: TrustedDevice[];
  pairing: PairingPrompt;
  monitors: Monitor[];
  caps: Caps;
  /** No role picked yet: the UI shows the welcome screen with the two role cards. */
  firstRun: boolean;
  /** Whether the "Açılışta Başlat" value is really in the registry (may differ from settings after a failure). */
  autostartActive: boolean;
  virtualDisplay: VirtualDisplay;
  /** Sender: what a session does now: "extend" or "mirror" (settings.displayMode "auto" decided). */
  displayMode: "extend" | "mirror";
  /** "Genişlet": whether DuoScreen has the virtual display on now (it turns it off after the session), its size,
   * and why the last attempt failed ("" = it did not). */
  extend: {
    attachedByApp: boolean;
    width: number;
    height: number;
    error: string;
    /** The receiver's screen in the last extending session (null = none yet) and whether the virtual display got
     * exactly that size (if not, "Çözünürlüğü Ekle" is offered). */
    wanted: { width: number; height: number; hz: number } | null;
    exact: boolean;
    /** "Ekranın Yeri": where it stands now (also when moved in Windows' settings), or will the next time. */
    side: ExtendSide;
  };
  networks: NetworkInfo[];
  /** Windows gave DuoScreen the Ctrl+Alt+D shortcut (false: off, or another program holds it). */
  hotkeyActive: boolean;
  /** The shortcut is on, but another program owns Ctrl+Alt+D (tried again every 10 s). */
  hotkeyTaken: boolean;
  /** "Bağlantıyı Test Et": running, or the last outcome (the receiver shows the one the sender ran too). */
  linkTest: LinkTestState;
  /** "Dosya Aktarımı": the transfer on its way and the last outcome. */
  files: FileTransfer;
  /** "Sunum Modu": DuoScreen's notices wait now (`active`); Windows' own on the shared screen: "held" (Windows holds
   * them back already), "hint" (suggest "Rahatsız Etme"), "" (not shared / not active). */
  presentation: Presentation;
  /** "Kodla Bağlan": the code in use and where finding the other computer is. */
  code: CodeLink;
}

/** "Sunum Modu" (duo-engine presentation.rs `PresentationStatus`). */
export interface Presentation {
  active: boolean;
  windows: "" | "held" | "hint";
}

/** "Dosya Aktarımı" (duo-engine status.rs `FileTransfer`). */
export interface FileTransfer {
  active: FileProgress | null;
  last: FileOutcome | null;
  /** Where files from the other computer go (Downloads\DuoScreen). */
  folder: string;
}

/** A transfer on its way. */
export interface FileProgress {
  /** The files come from the other computer. */
  incoming: boolean;
  /** The first top-level file or folder. */
  name: string;
  /** Top-level files and folders; files among everything; files done. */
  items: number;
  files: number;
  doneFiles: number;
  bytes: number;
  total: number;
  /** Bytes per second. */
  rate: number;
  /** The list of files is still being made (a big folder). */
  preparing: boolean;
}

/** How a transfer ended (or why it could not start). */
export interface FileOutcome {
  incoming: boolean;
  ok: boolean;
  name: string;
  items: number;
  /** Files that arrived (or went) whole. */
  files: number;
  bytes: number;
  /** i18n key when it did not work ("fileErrIntegrity", "fileErrCancelled", ...), "" when it did. */
  reason: string;
  /** Unix ms. */
  at: number;
  /** Counts outcomes (the notice is shown once for each). */
  seq: number;
}

/** "ethernet", "wifi24" (2.4 GHz), "wifi5" (5 GHz and up), "wifi" (band unknown) or "" (unknown). */
export type LinkKind = "" | "ethernet" | "wifi24" | "wifi5" | "wifi";

export interface LinkTestResult {
  rttP50Ms: number;
  rttP99Ms: number;
  jitterMs: number;
  lossPct: number;
  throughputMbps: number;
  /** This computer's and the other one's connection. */
  linkLocal: LinkKind;
  linkRemote: LinkKind;
  grade: "excellent" | "good" | "fair" | "poor";
  /** The quality preset that suits the link. */
  preset: "text" | "balanced" | "motion";
  /** Why it is fair / poor: "spikesPoor", "lossFair", ... (duo_core::link::verdict_reasons); [] from 1.1.2 and older. */
  reasons: string[];
  peerName: string;
  /** Unix ms. */
  at: number;
  /** How the two computers reached each other (see Session.path); "" from 1.1.5 and older. */
  path: SessionPath;
}

export interface LinkTestState {
  running: boolean;
  /** 0..1 */
  progress: number;
  peerName: string;
  /** i18n key of a failure ("errNotPaired", "errPeerOld", ...), "" when it worked. */
  error: string;
  errorDetail: string;
  result: LinkTestResult | null;
}

/** What the update server offers (the download address and the checksum stay in Rust). */
export interface UpdateOffer {
  version: string;
  /** Plain text as the server wrote it; may hold several versions as "version\nnote" blocks (updates.ts splitNotes). */
  notes: string;
  /** Download size in bytes, null = not known. */
  size: number | null;
  /** The server wants it installed (it is installed by itself even with the switches off; still never mid-session). */
  mandatory: boolean;
}

export type UpdatePhaseState = "idle" | "downloading" | "ready" | "installing" | "failed";

/** Everything about updates (app-kit's updatestate.rs `UpdateStatus`). */
export interface UpdateStatus {
  /** The running version. */
  current: string;
  /** The newer version on offer, null = none known (up to date, or not asked yet). */
  offer: UpdateOffer | null;
  /** `error` (only when failed) is a code: "checksum", "network: <detail>", "http: 503"... (updates.ts errorKey). */
  phase: { state: UpdatePhaseState; error?: string };
  /** Bytes received / expected (0 = not known) while downloading. */
  done: number;
  total: number;
  /** What the install waits for: "session" (sharing or showing runs; it goes in when that ends, or with "Install
   *  Now"), "window" (the automatic install waits until this window is hidden), "" (nothing). */
  waitingFor: "" | "session" | "window";
  /** Started by an update: the version it came from; "" otherwise. */
  updatedFrom: string;
  /** A development build: no checks, no updates. */
  dev: boolean;
}
