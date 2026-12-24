<script lang="ts">
  /** Settings in four sections; changes apply at once and are saved a moment later (store.update). */
  import Icon from "./Icon.svelte";
  import MonitorPicker from "./MonitorPicker.svelte";
  import HistoryList from "./HistoryList.svelte";
  import LinkTest from "./LinkTest.svelte";
  import UpdateCard from "./UpdateCard.svelte";
  import { update } from "./update.svelte";
  import type { Key } from "./i18n";
  import type { Settings } from "./api";
  import { store, SECTIONS, type Section } from "./store.svelte";
  import { THEME_MODES, LANG_PREFS, STYLE_MODES, langChoiceLabel } from "./prefs";
  import { BITRATE_CHOICES, CODEC_CHOICES, FEC_CHOICES, FPS_CHOICES, PRESETS, RESOLUTIONS, ROLE_CHOICES, nearestChoice, presetOf, presentMonitorOf, resolutionIndex, screenSizeChoices } from "./options";
  import { fingerprint, parsePort } from "./format";
  import { tr, trf } from "./tr";
  import { call } from "./backend";

  const app = $derived(store.app!);
  const st = $derived(store.settings!);
  /** "Genişlet" / "Yansıt" as a session does it now ("auto" decided by the backend). */
  const mode = $derived(app.displayMode ?? "mirror");
  const vd = $derived(app.virtualDisplay);
  const ext = $derived(app.extend);
  /** The receiver's size is not offered by the driver: "Çözünürlüğü Ekle". */
  const addable = $derived(mode === "extend" && vd.state !== "none" && !!ext?.wanted && !ext.exact && ext.width > 0);
  let adding = $state(false);
  async function addMode() {
    adding = true;
    await store.run("add_virtual_mode");
    adding = false;
  }
  async function installDriver() {
    try {
      await call("open_windows_settings", { page: "vdd" });
    } catch (e) {
      store.lastError = String(e);
    }
  }
  // "Ekran Boyutu" (receiver): the choices fit the monitor the picture goes to
  const screenMon = $derived(presentMonitorOf(app.monitors, st.presentMonitor));
  const screenChoices = $derived(screenMon ? screenSizeChoices(screenMon.width, screenMon.height, st.screenSize) : []);
  const screenPick = $derived(screenChoices.find((c) => c.size === st.screenSize) ?? null);

  const sender = $derived(st.role === "sender");
  const receiver = $derived(st.role === "receiver");

  const SECTION_KEY: Record<Section, Key> = {
    general: "secGeneral",
    display: "secDisplay",
    network: "secNetwork",
    advanced: "secAdvanced",
    update: "secUpdate",
  };
  const THEME_KEY: Record<string, Key> = { system: "themeSystem", dark: "themeDark", light: "themeLight" };
  const STYLE_KEY: Record<string, Key> = { neumorphic: "styleNeumorphic", glass: "styleGlass" };

  let nameText = $state(store.settings?.deviceName ?? "");
  let portText = $state(String(store.settings?.basePort ?? 39500));
  const nameOk = $derived(nameText.trim().length >= 1 && nameText.trim().length <= 40);
  const port = $derived(parsePort(portText));

  function set(patch: Partial<Settings>) {
    store.update(patch);
  }
  function onName(v: string) {
    nameText = v;
    if (nameOk) set({ deviceName: v.trim() });
  }
  function onPort(v: string) {
    portText = v;
    const p = parsePort(v);
    if (p !== null) set({ basePort: p });
  }
  async function setRole(role: "sender" | "receiver") {
    if (role === st.role) return;
    await store.flush();
    await store.run("set_role", { role });
  }
  const resIdx = $derived(resolutionIndex(st.maxWidth, st.maxHeight));
  const bitrate = $derived(nearestChoice(BITRATE_CHOICES, st.maxBitrateMbps));
  const preset = $derived(presetOf(st));

  /** "Tanı Dosyası Oluştur": the zip's path (Explorer shows it selected) or what went wrong. */
  let diag = $state<{ busy: boolean; text: string; ok: boolean }>({ busy: false, text: "", ok: true });
  async function exportDiagnostics() {
    diag = { busy: true, text: "", ok: true };
    try {
      const path = await call<string>("export_diagnostics");
      diag = { busy: false, text: trf("diagSaved", { path }), ok: true };
    } catch (e) {
      diag = { busy: false, text: trf("diagFailed", { error: String(e) }), ok: false };
    }
  }
  const autostartFailed = $derived(app.settings.autostart !== app.autostartActive);

  /** The line under the version: what the last check found, or that this PC was just updated. */
  const checkLine = $derived.by((): { text: string; tone: string } | null => {
    const u = update.status;
    switch (update.check) {
      case "checking":
        return { text: tr("updateChecking"), tone: "" };
      case "upToDate":
        return { text: "✓  " + tr("upToDate"), tone: "tone-ok" };
      case "failed":
        return { text: "✕  " + tr("checkFailed"), tone: "tone-bad" };
      case "dev":
        return { text: tr("devBuild"), tone: "" };
    }
    if (u?.dev) return { text: tr("devBuild"), tone: "" };
    if (u?.updatedFrom && !u.offer) return { text: "✓  " + trf("updatedNote", { from: u.updatedFrom, to: u.current }), tone: "tone-ok" };
    return null;
  });
</script>

<div class="settings">
  <div class="tabs seg" role="tablist">
    {#each SECTIONS as sec (sec)}
      <button class:on={store.section === sec} role="tab" aria-selected={store.section === sec} onclick={() => (store.section = sec)}>
        {tr(SECTION_KEY[sec])}
      </button>
    {/each}
  </div>

  <section class="card">
    {#if store.section === "general"}
      <div class="row">
        <div class="lbl">
          <b>{tr("role")}</b>
          <small>{tr("roleChangeHint")}</small>
        </div>
        <div class="seg">
          {#each ROLE_CHOICES as r (r.id)}
            <button class:on={st.role === r.id} onclick={() => setRole(r.id)}>{tr(r.key)}</button>
          {/each}
        </div>
      </div>
      <div class="row">
        <div class="lbl">
          <b>{tr("deviceName")}</b>
          <small>{tr("deviceNameHint")}</small>
        </div>
        <input class="field name" class:bad={!nameOk} maxlength="40" value={nameText} oninput={(e) => onName(e.currentTarget.value)} spellcheck="false" />
      </div>
      <div class="row">
        <div class="lbl"><b>{tr("language")}</b></div>
        <div class="seg">
          {#each LANG_PREFS as l (l)}
            <button class:on={st.lang === l} onclick={() => set({ lang: l })}>{langChoiceLabel(l, tr("langAuto"), store.systemLang)}</button>
          {/each}
        </div>
      </div>
      <div class="row">
        <div class="lbl"><b>{tr("theme")}</b></div>
        <div class="seg">
          {#each THEME_MODES as m (m)}
            <button class:on={st.theme === m} onclick={() => set({ theme: m })}>{tr(THEME_KEY[m])}</button>
          {/each}
        </div>
      </div>
      <div class="row">
        <div class="lbl">
          <b>{tr("style")}</b>
          <small>{tr("styleTip")}</small>
        </div>
        <div class="seg" role="group" aria-label={tr("style")}>
          {#each STYLE_MODES as m (m)}
            <button class:on={store.style === m} aria-pressed={store.style === m} onclick={() => set({ style: m })}>{tr(STYLE_KEY[m])}</button>
          {/each}
        </div>
      </div>
      <div class="row">
        <div class="lbl">
          <b>{tr("autostart")}</b>
          <small class:tone-bad={autostartFailed}>{autostartFailed ? tr("autostartFailed") : tr("autostartHint")}</small>
        </div>
        <button
          class="switch"
          class:on={app.settings.autostart}
          role="switch"
          aria-checked={app.settings.autostart}
          aria-label={tr("autostart")}
          onclick={() => store.run("set_autostart", { enabled: !app.settings.autostart })}><i></i></button
        >
      </div>
      {#if sender || receiver}
        <div class="row">
          <div class="lbl">
            <b>{tr("hotkey")}</b>
            <small>{sender ? tr("hotkeyHintSender") : tr("hotkeyHintReceiver")}</small>
            {#if st.hotkey && app.hotkeyTaken}<small class="tone-warn">{tr("hotkeyTaken")}</small>{/if}
          </div>
          <button class="switch" class:on={st.hotkey} role="switch" aria-checked={st.hotkey} aria-label={tr("hotkey")} onclick={() => set({ hotkey: !st.hotkey })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("batterySaver")}</b>
            <small>{tr("batterySaverHint")}</small>
          </div>
          <button class="switch" class:on={st.batterySaver} role="switch" aria-checked={st.batterySaver} aria-label={tr("batterySaver")} onclick={() => set({ batterySaver: !st.batterySaver })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("clipboard")}</b>
            <small>{tr("clipboardHint")}</small>
          </div>
          <button class="switch" class:on={st.clipboard} role="switch" aria-checked={st.clipboard} aria-label={tr("clipboard")} onclick={() => set({ clipboard: !st.clipboard })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("fileTransfer")}</b>
            <small>{tr("fileTransferHint")}</small>
          </div>
          <button class="switch" class:on={st.fileTransfer} role="switch" aria-checked={st.fileTransfer} aria-label={tr("fileTransfer")} onclick={() => set({ fileTransfer: !st.fileTransfer })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("presentationMode")}</b>
            <small>{tr("presentationModeHint")}</small>
          </div>
          <button
            class="switch"
            class:on={st.presentationMode}
            role="switch"
            aria-checked={st.presentationMode}
            aria-label={tr("presentationMode")}
            onclick={() => set({ presentationMode: !st.presentationMode })}><i></i></button
          >
        </div>
      {/if}
      {#if sender}
        <div class="row">
          <div class="lbl">
            <b>{tr("autoConnect")}</b>
            <small>{tr("autoConnectHint")}</small>
          </div>
          <button class="switch" class:on={st.autoConnect} role="switch" aria-checked={st.autoConnect} aria-label={tr("autoConnect")} onclick={() => set({ autoConnect: !st.autoConnect })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("allowInput")}</b>
            <small>{tr("allowInputHint")}</small>
          </div>
          <button class="switch" class:on={st.allowInput} role="switch" aria-checked={st.allowInput} aria-label={tr("allowInput")} onclick={() => set({ allowInput: !st.allowInput })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("audioToPeer")}</b>
            <small>{tr("audioToPeerHint")}</small>
          </div>
          <button class="switch" class:on={st.audioToPeer} role="switch" aria-checked={st.audioToPeer} aria-label={tr("audioToPeer")} onclick={() => set({ audioToPeer: !st.audioToPeer })}
            ><i></i></button
          >
        </div>
      {/if}
      <div class="row">
        <div class="lbl">
          <b>{tr("wizReopen")}</b>
          <small>{tr("wizReopenHint")}</small>
        </div>
        <button class="btn" onclick={() => { store.wizard = true; store.view = "main"; }}>{tr("wizOpen")}</button>
      </div>
    {:else if store.section === "display"}
      {#if sender}
        <div class="row">
          <div class="lbl">
            <b>{tr("displayModeTitle")}</b>
            <small>{mode === "extend" ? tr("modeExtendHint") : tr("modeMirrorHint")}</small>
          </div>
          <div class="seg" role="radiogroup" aria-label={tr("displayModeTitle")}>
            <button class:on={mode === "extend"} role="radio" aria-checked={mode === "extend"} onclick={() => set({ displayMode: "extend" })}>{tr("modeExtend")}</button>
            <button class:on={mode === "mirror"} role="radio" aria-checked={mode === "mirror"} onclick={() => set({ displayMode: "mirror" })}>{tr("modeMirror")}</button>
          </div>
        </div>
        {#if mode === "extend"}
          {#if vd.state === "none"}
            <div class="row">
              <div class="lbl"><small class="tone-warn">{tr("extendNoDriver")}</small></div>
              <button class="btn" onclick={installDriver}>{tr("installDriver")}</button>
            </div>
          {:else}
            <div class="row">
              <div class="lbl">
                <b>{vd.monitor || tr("vdMonitorUnknown")}</b>
                <small>{vd.state === "on" && ext.width > 0 ? trf("extendVdOn", { w: ext.width, h: ext.height }) : tr("extendVdOff")}</small>
                {#if addable && ext.wanted}
                  <small class="tone-warn">{trf("addModeHint", { w: ext.wanted.width, h: ext.wanted.height, cw: ext.width, ch: ext.height })}</small>
                {/if}
              </div>
              {#if addable && ext.wanted}
                <button class="btn" onclick={addMode} disabled={adding}>{trf("addMode", { w: ext.wanted.width, h: ext.wanted.height })}</button>
              {/if}
            </div>
          {/if}
        {:else}
          <div class="row col">
            <div class="lbl"><b>{tr("mirrorMonitor")}</b></div>
            <MonitorPicker kind="capture" />
          </div>
        {/if}
        <div class="row">
          <div class="lbl">
            <b>{tr("presetTitle")}</b>
            <small>{tr("presetHint")}</small>
          </div>
          <div class="seg">
            {#each PRESETS as p (p.id)}
              <button class:on={preset === p.id} onclick={() => set({ codec: p.codec, maxFps: p.maxFps, maxBitrateMbps: p.maxBitrateMbps })}>{tr(p.key)}</button>
            {/each}
            <button class:on={preset === "custom"} disabled aria-disabled="true">{tr("presetCustom")}</button>
          </div>
        </div>
        <div class="row">
          <div class="lbl"><b>{tr("resolutionCap")}</b></div>
          <div class="seg">
            {#each RESOLUTIONS as r, i (r.label)}
              <button class:on={resIdx === i} onclick={() => set({ maxWidth: r.w, maxHeight: r.h })}>{r.w ? r.label : tr("noCap")}</button>
            {/each}
          </div>
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("adaptiveResolution")}</b>
            <small>{tr("adaptiveResolutionHint")}</small>
          </div>
          <button
            class="switch"
            class:on={st.adaptiveResolution}
            role="switch"
            aria-checked={st.adaptiveResolution}
            aria-label={tr("adaptiveResolution")}
            onclick={() => set({ adaptiveResolution: !st.adaptiveResolution })}><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl"><b>{tr("fpsCap")}</b></div>
          <div class="seg">
            {#each FPS_CHOICES as f (f)}
              <button class:on={st.maxFps === f} onclick={() => set({ maxFps: f })}>{f} fps</button>
            {/each}
          </div>
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("bitrateCap")}</b>
            <small>{tr("bitrateHint")}</small>
          </div>
          <div class="seg">
            {#each BITRATE_CHOICES as b (b)}
              <button class:on={bitrate === b} onclick={() => set({ maxBitrateMbps: b })}>{b} Mbps</button>
            {/each}
          </div>
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("codecMode")}</b>
            <small>{tr("codecSharpHint")}</small>
            {#if !app.caps.sharpText}<small class="tone-warn">{tr("sharpUnsupported")}</small>{/if}
          </div>
          <div class="seg">
            {#each CODEC_CHOICES as c (c.id)}
              <button class:on={st.codec === c.id} onclick={() => set({ codec: c.id })}>{tr(c.key)}</button>
            {/each}
          </div>
        </div>
      {:else if receiver}
        <div class="row col">
          <div class="lbl"><b>{tr("presentMonitor")}</b></div>
          <MonitorPicker kind="present" />
        </div>
        {#if screenMon}
          <div class="row col">
            <div class="lbl">
              <b>{tr("screenSize")}</b>
              <small>{tr("screenSizeHint")}</small>
              {#if screenPick && screenPick.size > 0}
                <small class="tone-ok">{trf("screenSizeLarger", { a: `${screenPick.w}×${screenPick.h}`, b: Math.round((Math.min(screenMon.width, screenMon.height) / screenPick.size - 1) * 100) })}</small>
              {/if}
            </div>
            <div class="seg">
              {#each screenChoices as c (c.size)}
                <button class:on={st.screenSize === c.size} onclick={() => set({ screenSize: c.size })}
                  >{c.size === 0 ? `${tr("screenSizeOwn")} · ${c.w}×${c.h}` : `${c.w}×${c.h}`}</button
                >
              {/each}
            </div>
          </div>
        {/if}
        {#if !app.caps.sharpText}<p class="hint tone-warn">{tr("sharpUnsupported")}</p>{/if}
      {/if}
    {:else if store.section === "network"}
      {#if sender}
        <div class="row">
          <div class="lbl">
            <b>{tr("fec")}</b>
            <small>{tr("fecHint")}</small>
          </div>
          <div class="seg">
            {#each FEC_CHOICES as f (f.id)}
              <button class:on={st.fec === f.id} onclick={() => set({ fec: f.id })}>{tr(f.key)}</button>
            {/each}
          </div>
        </div>
      {/if}
      <div class="row">
        <div class="lbl">
          <b>{tr("port")}</b>
          <small class:tone-bad={port === null}>
            {port === null ? tr("portInvalid") : trf("portHint", { a: port, b: port + 2 })}
          </small>
        </div>
        <input class="field port" class:bad={port === null} inputmode="numeric" maxlength="5" value={portText} oninput={(e) => onPort(e.currentTarget.value)} />
      </div>
      <p class="note well hint"><Icon name="shield" size={14} /> <span>{tr("firewallNote")}</span></p>
      {#if sender || receiver}
        <div class="row col">
          <div class="lbl">
            <b>{tr("linkTestTitle")}</b>
            <small>{sender ? tr("linkTestHint") : tr("linkTestHintReceiver")}</small>
          </div>
          <LinkTest />
        </div>
      {/if}
    {:else if store.section === "update"}
      <div class="row">
        <div class="lbl">
          <b>{tr("version")} {update.status?.current ?? app.version}</b>
          {#if checkLine}<small class={checkLine.tone}>{checkLine.text}</small>{/if}
        </div>
        <button class="btn check" disabled={update.check === "checking"} onclick={() => update.checkNow()}>
          {#if update.check === "checking"}<span class="spin" aria-hidden="true"></span>{/if}
          {update.check === "checking" ? tr("updateChecking") : tr("updateCheck")}
        </button>
      </div>
      <div class="row">
        <div class="lbl">
          <b>{tr("autoCheckUpdates")}</b>
          <small>{tr("autoCheckHint")}</small>
        </div>
        <button
          class="switch"
          class:on={st.autoCheckUpdates}
          role="switch"
          aria-checked={st.autoCheckUpdates}
          aria-label={tr("autoCheckUpdates")}
          onclick={() => set({ autoCheckUpdates: !st.autoCheckUpdates })}><i></i></button
        >
      </div>
      <!-- Needs the check: greyed out (its own choice is kept) while the automatic check is off, like PulseTray. -->
      <div class="row">
        <div class="lbl" class:dim={!st.autoCheckUpdates}>
          <b>{tr("autoInstallUpdates")}</b>
          <small>{tr("autoInstallHint")}</small>
        </div>
        <button
          class="switch"
          class:on={st.autoInstallUpdates}
          role="switch"
          aria-checked={st.autoInstallUpdates}
          aria-label={tr("autoInstallUpdates")}
          disabled={!st.autoCheckUpdates}
          onclick={() => set({ autoInstallUpdates: !st.autoInstallUpdates })}><i></i></button
        >
      </div>
    {:else}
      {#if sender}
        <div class="row">
          <div class="lbl">
            <b>{tr("highPriority")}</b>
            <small>{tr("highPriorityHint")}</small>
          </div>
          <button class="switch" class:on={st.highPriority} role="switch" aria-checked={st.highPriority} aria-label={tr("highPriority")} onclick={() => set({ highPriority: !st.highPriority })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("softwareEncode")}</b>
            <small>{tr("softwareEncodeHint")}</small>
            {#if !app.caps.softwareEncoder}<small class="tone-warn">{tr("softwareEncodeMissing")}</small>{/if}
            {#if app.caps.encoderFallback && !st.softwareEncode}<small class="tone-warn">{tr("encoderFallback")}</small>{/if}
          </div>
          <button
            class="switch"
            class:on={st.softwareEncode}
            role="switch"
            aria-checked={st.softwareEncode}
            aria-label={tr("softwareEncode")}
            disabled={!app.caps.softwareEncoder && !st.softwareEncode}
            onclick={() => set({ softwareEncode: !st.softwareEncode })}><i></i></button
          >
        </div>
      {/if}
      {#if receiver}
        <div class="row">
          <div class="lbl">
            <b>{tr("allowTearing")}</b>
            <small>{tr("allowTearingHint")}</small>
          </div>
          <button class="switch" class:on={st.allowTearing} role="switch" aria-checked={st.allowTearing} aria-label={tr("allowTearing")} onclick={() => set({ allowTearing: !st.allowTearing })}
            ><i></i></button
          >
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("softwareDecode")}</b>
            <small>{tr("softwareDecodeHint")}</small>
          </div>
          <button
            class="switch"
            class:on={st.softwareDecode}
            role="switch"
            aria-checked={st.softwareDecode}
            aria-label={tr("softwareDecode")}
            onclick={() => set({ softwareDecode: !st.softwareDecode })}><i></i></button
          >
        </div>
      {/if}
      <div class="row">
        <div class="lbl">
          <b>{tr("diagTitle")}</b>
          <small>{tr("diagHint")}</small>
          {#if diag.text}<small class={diag.ok ? "tone-ok path" : "tone-bad"}>{diag.text}</small>{/if}
        </div>
        <button class="btn" onclick={exportDiagnostics} disabled={diag.busy}>{tr("diagButton")}</button>
      </div>
      <dl class="info">
        <dt>{tr("fingerprint")}</dt>
        <dd class="mono">{fingerprint(app.identity.fingerprint)}<small class="muted">{tr("fingerprintHint")}</small></dd>
        <dt>{tr("gpu")}</dt>
        <dd>{app.caps.gpu || tr("none")}</dd>
        {#if sender}
          <dt>{tr("encoders")}</dt>
          <dd>{app.caps.encoders.length ? app.caps.encoders.join(", ") : tr("none")}</dd>
        {/if}
        {#if receiver}
          <dt>{tr("decoders")}</dt>
          <dd>{app.caps.decoders.length ? app.caps.decoders.join(", ") : tr("none")}</dd>
        {/if}
        <dt>{tr("codecSharp")}</dt>
        <dd>{app.caps.sharpText ? "✓" : "—"}</dd>
        <dt>{tr("version")}</dt>
        <dd>{app.version}</dd>
      </dl>
      <HistoryList />
    {/if}
  </section>
  {#if store.section === "update" && update.offer}
    <UpdateCard leave={() => (store.view = "main")} />
  {/if}
</div>

<style>
  .settings {
    display: flex;
    flex-direction: column;
    gap: 16px;
    max-width: 760px;
    margin: 0 auto;
  }
  .tabs {
    align-self: flex-start;
  }
  .tabs button {
    padding: 6px 14px;
    font-size: 13px;
  }
  .card {
    gap: 4px;
    padding: 8px 18px;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px 16px;
    padding: 12px 0;
    border-bottom: 1px solid color-mix(in srgb, var(--lo) 55%, transparent);
  }
  .row:last-of-type {
    border-bottom: 0;
  }
  .row.col {
    flex-direction: column;
    align-items: stretch;
  }
  /* in a column the 200 px basis would become a 200 px tall label */
  .row.col .lbl {
    flex: none;
  }
  /* "Ekran Boyutu": the choices under their text, from the left, as wide as they are */
  .row.col > .seg {
    align-self: flex-start;
    justify-content: flex-start;
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 2px;
    flex: 1 1 200px;
    min-width: 0;
  }
  .lbl b {
    font-weight: 600;
  }
  .lbl small {
    font-size: 12px;
    color: var(--muted);
    line-height: 1.35;
  }
  .lbl small.tone-bad {
    color: var(--bad-text);
  }
  .lbl small.tone-warn {
    color: var(--warn-text);
  }
  .lbl small.tone-ok {
    color: var(--ok-text);
  }
  .lbl.dim {
    opacity: 0.55;
  }
  .check {
    gap: 8px;
  }
  .spin {
    width: 12px;
    height: 12px;
    border-radius: 50%;
    border: 2px solid var(--accent);
    border-right-color: transparent;
    animation: spin 0.7s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .row > .seg {
    flex: 0 1 auto;
    justify-content: flex-end;
  }
  .field.name {
    width: 220px;
    max-width: 100%;
  }
  .field.port {
    width: 100px;
  }
  .note {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin: 6px 0 12px;
  }
  .note :global(svg) {
    flex: none;
    margin-top: 2px;
    color: var(--accent-text);
  }
  .info {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 9px 18px;
    padding: 14px 0;
    align-items: baseline;
  }
  dt {
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
  }
  dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  dd small {
    font-size: 11.5px;
    font-family: "Segoe UI Variable", "Segoe UI", system-ui, sans-serif;
  }
  .mono {
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 12px;
  }
  .path {
    overflow-wrap: anywhere;
  }
</style>
