<script lang="ts">
  /** Settings in six pages behind a side menu; changes apply at once and are saved a moment later (store.update). */
  import AboutCard from "./AboutCard.svelte";
  import Dialog from "./Dialog.svelte";
  import HistoryList from "./HistoryList.svelte";
  import Icon from "./Icon.svelte";
  import LinkTest from "./LinkTest.svelte";
  import LookCard from "./LookCard.svelte";
  import MonitorPicker from "./MonitorPicker.svelte";
  import ScreenPlace from "./ScreenPlace.svelte";
  import SettingsFrame from "./SettingsFrame.svelte";
  import Switch from "./Switch.svelte";
  import UpdateCard from "./UpdateCard.svelte";
  import { update } from "./update.svelte";
  import type { Key } from "./i18n";
  import type { Settings } from "./api";
  import { store, type Section } from "./store.svelte";
  import { BITRATE_CHOICES, CODEC_CHOICES, FEC_CHOICES, FPS_CHOICES, PRESETS, RESOLUTIONS, ROLE_CHOICES, nearestChoice, presetOf, presentMonitorOf, resolutionIndex, screenSizeChoices } from "./options";
  import { fingerprint, parsePort } from "./format";
  import { tr, trf } from "./tr";
  import { call } from "./backend";

  const PAGES: { id: Section; key: Key; icon: string }[] = [
    { id: "general", key: "secGeneral", icon: "gear" },
    { id: "display", key: "secDisplay", icon: "monitor" },
    { id: "network", key: "secNetwork", icon: "wifi" },
    { id: "advanced", key: "secAdvanced", icon: "sliders" },
    { id: "update", key: "secUpdates", icon: "update" },
    { id: "about", key: "secAbout", icon: "info" },
  ];

  const app = $derived(store.app!);
  const st = $derived(store.settings!);
  const sender = $derived(st.role === "sender");
  const receiver = $derived(st.role === "receiver");

  function set(patch: Partial<Settings>) {
    store.update(patch);
  }

  // ---------------------------------------------------------------- this computer

  let nameText = $state(store.settings?.deviceName ?? "");
  const nameOk = $derived(nameText.trim().length >= 1 && nameText.trim().length <= 40);
  function onName(v: string) {
    nameText = v;
    if (nameOk) set({ deviceName: v.trim() });
  }
  async function setRole(role: "sender" | "receiver") {
    if (role === st.role) return;
    await store.flush();
    await store.run("set_role", { role });
  }
  const autostartFailed = $derived(app.settings.autostart !== app.autostartActive);

  let asking = $state(false);
  let wasReset = $state(false);
  async function reset() {
    asking = false;
    await store.flush();
    await store.run("reset_settings");
    wasReset = store.lastError === "";
  }

  // ---------------------------------------------------------------- picture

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
  const resIdx = $derived(resolutionIndex(st.maxWidth, st.maxHeight));
  const bitrate = $derived(nearestChoice(BITRATE_CHOICES, st.maxBitrateMbps));
  const preset = $derived(presetOf(st));

  // ---------------------------------------------------------------- network, diagnostics

  let portText = $state(String(store.settings?.basePort ?? 39500));
  const port = $derived(parsePort(portText));
  function onPort(v: string) {
    portText = v;
    const p = parsePort(v);
    if (p !== null) set({ basePort: p });
  }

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

  // ---------------------------------------------------------------- updates

  /** The line under the version: what the last check found, or that this PC was just updated. */
  const checkLine = $derived.by((): { text: string; tone: string } | null => {
    const u = update.status;
    switch (update.check) {
      case "checking":
        return { text: tr("checking"), tone: "" };
      case "upToDate":
        return { text: "✓  " + trf("upToDate", { v: u?.current ?? app.version }), tone: "tone-ok" };
      case "failed":
        return { text: "✕  " + tr("checkFailed"), tone: "tone-bad" };
      case "dev":
        return { text: tr("devBuild"), tone: "" };
      case "offer":
        return u?.offer ? { text: trf("offerFound", { v: u.offer.version }), tone: "tone-ok" } : null;
    }
    if (u?.dev) return { text: tr("devBuild"), tone: "" };
    if (u?.updatedFrom && !u.offer) return { text: "✓  " + trf("updatedNote", { from: u.updatedFrom, to: u.current }), tone: "tone-ok" };
    return null;
  });
</script>

<SettingsFrame pages={PAGES} open={store.section} version="DuoScreen {app.version}" onopen={(id) => (store.section = id)}>
  {#if store.section === "general"}
    <section class="card">
      <h3 class="card-title"><Icon name="laptop" size={15} />{tr("groupThisPc")}</h3>
      <div class="row">
        <div class="lbl"><b>{tr("role")}</b><small>{tr("roleChangeHint")}</small></div>
        <div class="seg">
          {#each ROLE_CHOICES as r (r.id)}
            <button class={{ on: st.role === r.id }} onclick={() => setRole(r.id)}>{tr(r.key)}</button>
          {/each}
        </div>
      </div>
      <div class="row">
        <div class="lbl"><b>{tr("deviceName")}</b><small>{tr("deviceNameHint")}</small></div>
        <input class={["field name", { bad: !nameOk }]} maxlength="40" value={nameText} oninput={(e) => onName(e.currentTarget.value)} spellcheck="false" aria-label={tr("deviceName")} />
      </div>
      <div class="row">
        <div class="lbl"><b>{tr("wizReopen")}</b><small>{tr("wizReopenHint")}</small></div>
        <button class="btn" onclick={() => ((store.wizard = true), (store.view = "main"))}>{tr("wizOpen")}</button>
      </div>
    </section>
    <LookCard
      look={{ language: st.lang, theme: st.theme, design: store.design, accent: store.accent }}
      shown={store.theme}
      systemLang={store.systemLang}
      onpick={({ language, design, ...same }) => set({ ...same, ...(language && { lang: language }), ...(design && { style: design }) })}
    />
    <section class="card">
      <h3 class="card-title"><Icon name="rocket" size={15} />{tr("groupStart")}</h3>
      <Switch checked={app.settings.autostart} label={tr("startAtLogin")} hint={tr("autostartHint")} onchange={(enabled) => store.run("set_autostart", { enabled })} />
      {#if autostartFailed}<p class="note tone-bad">{tr("autostartFailed")}</p>{/if}
      <Switch checked={st.hotkey} label={tr("hotkey")} hint={sender ? tr("hotkeyHintSender") : tr("hotkeyHintReceiver")} onchange={(hotkey) => set({ hotkey })} />
      {#if st.hotkey && app.hotkeyTaken}<p class="note tone-warn">{tr("hotkeyTaken")}</p>{/if}
      {#if sender}
        <Switch checked={st.autoConnect} label={tr("autoConnect")} hint={tr("autoConnectHint")} onchange={(autoConnect) => set({ autoConnect })} />
      {/if}
    </section>
    <section class="card">
      <h3 class="card-title"><Icon name="link" size={15} />{tr("groupSession")}</h3>
      <Switch checked={st.clipboard} label={tr("clipboard")} hint={tr("clipboardHint")} onchange={(clipboard) => set({ clipboard })} />
      <Switch checked={st.fileTransfer} label={tr("fileTransfer")} hint={tr("fileTransferHint")} onchange={(fileTransfer) => set({ fileTransfer })} />
      {#if sender}
        <Switch checked={st.allowInput} label={tr("allowInput")} hint={tr("allowInputHint")} onchange={(allowInput) => set({ allowInput })} />
        <Switch checked={st.audioToPeer} label={tr("audioToPeer")} hint={tr("audioToPeerHint")} onchange={(audioToPeer) => set({ audioToPeer })} />
      {/if}
      <Switch checked={st.presentationMode} label={tr("presentationMode")} hint={tr("presentationModeHint")} onchange={(presentationMode) => set({ presentationMode })} />
      <Switch checked={st.batterySaver} label={tr("batterySaver")} hint={tr("batterySaverHint")} onchange={(batterySaver) => set({ batterySaver })} />
    </section>
    <section class="card">
      <div class="row">
        <div class="lbl">
          <b>{tr("groupReset")}</b><small>{tr("resetHint")}</small>
          {#if wasReset}<small class="tone-ok">✓&nbsp; {tr("reset_done")}</small>{/if}
        </div>
        <button class="btn" onclick={() => (asking = true)}><Icon name="undo" size={15} />{tr("resetSettings")}</button>
      </div>
    </section>
  {:else if store.section === "display"}
    {#if sender}
      <section class="card">
        <h3 class="card-title"><Icon name="extra" size={15} />{tr("displayModeTitle")}</h3>
        <div class="row">
          <div class="lbl"><small>{mode === "extend" ? tr("modeExtendHint") : tr("modeMirrorHint")}</small></div>
          <div class="seg" role="radiogroup" aria-label={tr("displayModeTitle")}>
            <button class={{ on: mode === "extend" }} role="radio" aria-checked={mode === "extend"} onclick={() => set({ displayMode: "extend" })}>{tr("modeExtend")}</button>
            <button class={{ on: mode === "mirror" }} role="radio" aria-checked={mode === "mirror"} onclick={() => set({ displayMode: "mirror" })}>{tr("modeMirror")}</button>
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
            <div class="row">
              <div class="lbl"><b>{tr("placeTitle")}</b><small>{tr("placeHint")}</small></div>
              <ScreenPlace />
            </div>
          {/if}
        {:else}
          <div class="row col">
            <div class="lbl"><b>{tr("mirrorMonitor")}</b></div>
            <MonitorPicker kind="capture" />
          </div>
        {/if}
      </section>
      <section class="card">
        <h3 class="card-title"><Icon name="gauge" size={15} />{tr("groupQuality")}</h3>
        <div class="row">
          <div class="lbl"><b>{tr("presetTitle")}</b><small>{tr("presetHint")}</small></div>
          <div class="seg">
            {#each PRESETS as p (p.id)}
              <button class={{ on: preset === p.id }} onclick={() => set({ codec: p.codec, maxFps: p.maxFps, maxBitrateMbps: p.maxBitrateMbps })}>{tr(p.key)}</button>
            {/each}
            <button class={{ on: preset === "custom" }} disabled aria-disabled="true">{tr("presetCustom")}</button>
          </div>
        </div>
        <div class="row">
          <div class="lbl"><b>{tr("resolutionCap")}</b></div>
          <div class="seg">
            {#each RESOLUTIONS as r, i (r.label)}
              <button class={{ on: resIdx === i }} onclick={() => set({ maxWidth: r.w, maxHeight: r.h })}>{r.w ? r.label : tr("noCap")}</button>
            {/each}
          </div>
        </div>
        <Switch checked={st.adaptiveResolution} label={tr("adaptiveResolution")} hint={tr("adaptiveResolutionHint")} onchange={(adaptiveResolution) => set({ adaptiveResolution })} />
        <div class="row">
          <div class="lbl"><b>{tr("fpsCap")}</b></div>
          <div class="seg">
            {#each FPS_CHOICES as f (f)}
              <button class={{ on: st.maxFps === f }} onclick={() => set({ maxFps: f })}>{f} fps</button>
            {/each}
          </div>
        </div>
        <div class="row">
          <div class="lbl"><b>{tr("bitrateCap")}</b><small>{tr("bitrateHint")}</small></div>
          <div class="seg">
            {#each BITRATE_CHOICES as b (b)}
              <button class={{ on: bitrate === b }} onclick={() => set({ maxBitrateMbps: b })}>{b} Mbps</button>
            {/each}
          </div>
        </div>
        <div class="row">
          <div class="lbl">
            <b>{tr("codecMode")}</b><small>{tr("codecSharpHint")}</small>
            {#if !app.caps.sharpText}<small class="tone-warn">{tr("sharpUnsupported")}</small>{/if}
          </div>
          <div class="seg">
            {#each CODEC_CHOICES as c (c.id)}
              <button class={{ on: st.codec === c.id }} onclick={() => set({ codec: c.id })}>{tr(c.key)}</button>
            {/each}
          </div>
        </div>
      </section>
    {:else}
      <section class="card">
        <h3 class="card-title"><Icon name="monitor" size={15} />{tr("presentMonitor")}</h3>
        <div class="row col"><MonitorPicker kind="present" /></div>
        {#if !app.caps.sharpText}<p class="note tone-warn">{tr("sharpUnsupported")}</p>{/if}
      </section>
      {#if screenMon}
        <section class="card">
          <h3 class="card-title"><Icon name="expand" size={15} />{tr("screenSize")}</h3>
          <div class="row col">
            <div class="lbl">
              <small>{tr("screenSizeHint")}</small>
              {#if screenPick && screenPick.size > 0}
                <small class="tone-ok">{trf("screenSizeLarger", { a: `${screenPick.w}×${screenPick.h}`, b: Math.round((Math.min(screenMon.width, screenMon.height) / screenPick.size - 1) * 100) })}</small>
              {/if}
            </div>
            <div class="seg">
              {#each screenChoices as c (c.size)}
                <button class={{ on: st.screenSize === c.size }} onclick={() => set({ screenSize: c.size })}>{c.size === 0 ? `${tr("screenSizeOwn")} · ${c.w}×${c.h}` : `${c.w}×${c.h}`}</button>
              {/each}
            </div>
          </div>
        </section>
      {/if}
    {/if}
  {:else if store.section === "network"}
    <section class="card">
      <h3 class="card-title"><Icon name="wifi" size={15} />{tr("groupConnection")}</h3>
      {#if sender}
        <div class="row">
          <div class="lbl"><b>{tr("fec")}</b><small>{tr("fecHint")}</small></div>
          <div class="seg">
            {#each FEC_CHOICES as f (f.id)}
              <button class={{ on: st.fec === f.id }} onclick={() => set({ fec: f.id })}>{tr(f.key)}</button>
            {/each}
          </div>
        </div>
      {/if}
      <div class="row">
        <div class="lbl">
          <b>{tr("port")}</b>
          <small class={port === null ? "tone-bad" : ""}>{port === null ? tr("portInvalid") : trf("portHint", { a: port, b: port + 2 })}</small>
        </div>
        <input class={["field port", { bad: port === null }]} inputmode="numeric" maxlength="5" value={portText} oninput={(e) => onPort(e.currentTarget.value)} aria-label={tr("port")} />
      </div>
      <p class="firewall well hint"><Icon name="shield" size={14} /><span>{tr("firewallNote")}</span></p>
    </section>
    <section class="card">
      <h3 class="card-title"><Icon name="gauge" size={15} />{tr("linkTestTitle")}</h3>
      <div class="row col">
        <div class="lbl"><small>{sender ? tr("linkTestHint") : tr("linkTestHintReceiver")}</small></div>
        <LinkTest />
      </div>
    </section>
  {:else if store.section === "update"}
    {#if update.offer}
      <UpdateCard leave={() => (store.view = "main")} />
    {/if}
    <section class="card">
      <h3 class="card-title"><Icon name="update" size={15} />{tr("groupUpdates")}</h3>
      <div class="row">
        <div class="lbl">
          <b>{trf("aboutVersion", { v: update.status?.current ?? app.version })}</b>
          {#if checkLine}<small class={checkLine.tone}>{checkLine.text}</small>{/if}
        </div>
        <button class="btn" disabled={update.check === "checking"} onclick={() => update.checkNow()}>
          {#if update.check === "checking"}<span class="spin" aria-hidden="true"></span>{:else}<Icon name="refresh" size={15} />{/if}
          {update.check === "checking" ? tr("checking") : tr("checkUpdates")}
        </button>
      </div>
      <Switch checked={st.autoCheckUpdates} label={tr("autoCheck")} hint={tr("autoCheckHint")} onchange={(autoCheckUpdates) => set({ autoCheckUpdates })} />
      <Switch checked={st.autoInstallUpdates} disabled={!st.autoCheckUpdates} label={tr("autoInstall")} hint={tr("autoInstallHint")} onchange={(autoInstallUpdates) => set({ autoInstallUpdates })} />
    </section>
  {:else if store.section === "advanced"}
    <section class="card">
      <h3 class="card-title"><Icon name="sliders" size={15} />{tr("groupPerformance")}</h3>
      {#if sender}
        <Switch checked={st.highPriority} label={tr("highPriority")} hint={tr("highPriorityHint")} onchange={(highPriority) => set({ highPriority })} />
        <Switch
          checked={st.softwareEncode}
          disabled={!app.caps.softwareEncoder && !st.softwareEncode}
          label={tr("softwareEncode")}
          hint={tr("softwareEncodeHint")}
          onchange={(softwareEncode) => set({ softwareEncode })}
        />
        {#if !app.caps.softwareEncoder}<p class="note tone-warn">{tr("softwareEncodeMissing")}</p>{/if}
        {#if app.caps.encoderFallback && !st.softwareEncode}<p class="note tone-warn">{tr("encoderFallback")}</p>{/if}
      {:else}
        <Switch checked={st.allowTearing} label={tr("allowTearing")} hint={tr("allowTearingHint")} onchange={(allowTearing) => set({ allowTearing })} />
        <Switch checked={st.softwareDecode} label={tr("softwareDecode")} hint={tr("softwareDecodeHint")} onchange={(softwareDecode) => set({ softwareDecode })} />
      {/if}
    </section>
    <section class="card">
      <h3 class="card-title"><Icon name="cpu" size={15} />{tr("groupDevice")}</h3>
      <dl class="info">
        <dt>{tr("fingerprint")}</dt>
        <dd class="mono">{fingerprint(app.identity.fingerprint)}<small class="muted">{tr("fingerprintHint")}</small></dd>
        <dt>{tr("gpu")}</dt>
        <dd>{app.caps.gpu || tr("none")}</dd>
        {#if sender}
          <dt>{tr("encoders")}</dt>
          <dd>{app.caps.encoders.length ? app.caps.encoders.join(", ") : tr("none")}</dd>
        {:else}
          <dt>{tr("decoders")}</dt>
          <dd>{app.caps.decoders.length ? app.caps.decoders.join(", ") : tr("none")}</dd>
        {/if}
        <dt>{tr("codecSharp")}</dt>
        <dd>{app.caps.sharpText ? "✓" : "—"}</dd>
      </dl>
      <div class="row">
        <div class="lbl">
          <b>{tr("diagTitle")}</b><small>{tr("diagHint")}</small>
          {#if diag.text}<small class={diag.ok ? "tone-ok path" : "tone-bad"}>{diag.text}</small>{/if}
        </div>
        <button class="btn" onclick={exportDiagnostics} disabled={diag.busy}>{tr("diagButton")}</button>
      </div>
    </section>
    <section class="card"><HistoryList /></section>
  {:else}
    <AboutCard name="DuoScreen" icon="extra" version={app.version} />
  {/if}
</SettingsFrame>

{#if asking}
  <Dialog title={tr("resetSettings")} icon="undo" onClose={() => (asking = false)}>
    <p>{tr("resetAsk")}</p>
    <p class="hint">{tr("resetHint")}</p>
    {#if app.session.phase === "streaming" || app.session.phase === "paused"}<p class="note tone-warn">{tr("resetSession")}</p>{/if}
    {#snippet actions()}
      <button class="btn" onclick={() => (asking = false)}>{tr("cancel")}</button>
      <button class="btn danger" onclick={reset}>{tr("resetYes")}</button>
    {/snippet}
  </Dialog>
{/if}

<style>
  .card {
    gap: 2px;
  }
  .card-title {
    margin-bottom: 4px;
  }
  /* the on/off rows (Switch) breathe like the other rows */
  .card > :global(label.row) {
    padding: 8px 0;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px 16px;
    padding: 10px 0;
  }
  .row.col {
    flex-direction: column;
    flex-wrap: nowrap;
    align-items: stretch;
  }
  /* in a column the 200 px basis would become a 200 px tall label */
  .row.col .lbl {
    flex: none;
  }
  /* "Ekran Boyutu": the choices under their text, from the left, as wide as they are */
  .row.col > .seg {
    align-self: flex-start;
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
  .lbl small,
  .note {
    font-size: 12px;
    color: var(--muted);
    line-height: 1.4;
  }
  .lbl small.tone-ok {
    color: var(--ok-text);
  }
  .lbl small.tone-bad,
  .note.tone-bad {
    color: var(--bad-text);
  }
  .lbl small.tone-warn,
  .note.tone-warn {
    color: var(--warn-text);
  }
  .field.name {
    width: 220px;
    max-width: 100%;
  }
  .field.port {
    width: 100px;
  }
  .firewall {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin: 6px 0 4px;
  }
  .firewall :global(svg) {
    flex: none;
    margin-top: 2px;
    color: var(--accent-text);
  }
  .info {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 9px 18px;
    padding: 8px 0 12px;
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
  .path {
    overflow-wrap: anywhere;
  }
</style>
