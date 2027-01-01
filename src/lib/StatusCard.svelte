<script lang="ts">
  /** What the session is doing now: the phase, the other PC, the codec and the picture size; errors in plain words. */
  import type { Snippet } from "svelte";
  import type { Key } from "./i18n";
  import type { SessionPath } from "./api";
  import Icon from "./Icon.svelte";
  import { phaseKey, phaseTone } from "./link";
  import { elapsed, gbitText, resolution } from "./format";
  import { tr, trf, tx } from "./tr";
  import { tip } from "./tip.svelte";
  import { store } from "./store.svelte";
  import { call } from "./backend";
  import ScreenPlace from "./ScreenPlace.svelte";

  let { hint = "", actions }: { hint?: string; actions?: Snippet } = $props();

  const app = $derived(store.app!);
  const s = $derived(app.session);
  const role = $derived(app.settings.role);
  const tone = $derived(phaseTone(s.phase));
  const fps = $derived(app.link.fps > 0 ? Math.round(app.link.fps) : 0);
  /** A bad link lowered the stream's size: "1080p (bağlantı için düşürüldü)" (by the shorter side, like 1080p). */
  const reduced = $derived(s.reducedWidth > 0 && s.reducedHeight > 0 && s.phase === "streaming");
  let showDetail = $state(false);

  const defaultHint: Partial<Record<string, Key>> = {
    searching: "phaseSearchingHint",
    connecting: "phaseConnectingHint",
    paused: "phasePausedHint",
  };
  const shownHint = $derived(hint || (defaultHint[s.phase] ? tr(defaultHint[s.phase]!) : ""));
  /** "Pil Tasarrufu: 30 fps: ..." with whose battery and why (an older receiver only says that it saves). */
  const powerText = $derived.by(() => {
    const local = s.powerSaving === "local";
    const fps = s.powerFps > 0 ? s.powerFps : 30;
    if (s.powerReason === "low") return trf(local ? "powerSavingLocalLow" : "powerSavingRemoteLow", { fps });
    if (s.powerReason === "saver") return trf(local ? "powerSavingLocalSaver" : "powerSavingRemoteSaver", { fps });
    return local ? tr("powerSavingLocal") : tr("powerSavingRemote");
  });
  const live = $derived(s.phase === "streaming" || s.phase === "paused");
  /** How the two computers reach each other ("Kodla Bağlan" or the network). */
  const PATH_KEY: Record<Exclude<SessionPath, "">, Key> = { lan: "pathLan", codeLocal: "pathCodeLocal", codeDirect: "pathCodeDirect" };
  const pres = $derived(app.presentation);
  /** Extending: where the other screen stands is chosen here, and its own size added when the driver does not offer it. */
  const extending = $derived(role === "sender" && live && s.sourceVirtual && !!app.extend);
  const ext = $derived(app.extend);
  let adding = $state(false);
  async function addMode() {
    adding = true;
    await store.run("add_virtual_mode");
    adding = false;
  }
  async function openQuiet() {
    try {
      await call("open_windows_settings", { page: "quiet" });
    } catch (e) {
      store.lastError = String(e);
    }
  }
</script>

<section class="card status">
  <div class="phase">
    <span class="dot dot-{tone}" class:pulse={s.phase === "connecting" || s.phase === "searching"}></span>
    <h2 class="tone-{tone === 'muted' ? 'text' : tone}">{tr(phaseKey(s.phase, role))}</h2>
    {#if s.phase === "streaming" && s.since > 0}
      <span class="time hint"><Icon name="clock" size={13} /> {elapsed(s.since, store.now)}</span>
    {/if}
  </div>

  {#if s.phase === "error"}
    <div class="error well">
      <span class="tone-bad"><Icon name="warning" size={16} /></span>
      <div class="etext">
        <b>{tr("errTitle")}</b>
        <span>{tx(s.error || "errUnknown")}</span>
        {#if s.errorDetail}
          <button class="link-btn" onclick={() => (showDetail = !showDetail)} {@attach tip(() => s.errorDetail)}>
            {tr("errDetail")}
            <Icon name={showDetail ? "up" : "down"} size={12} />
          </button>
          {#if showDetail}<code>{s.errorDetail}</code>{/if}
        {/if}
      </div>
    </div>
  {:else if shownHint}
    <p class="hint">{shownHint}</p>
  {/if}

  {#if s.peerName && s.phase !== "idle"}
    <dl class="facts">
      <dt>{tr("connectedTo")}</dt>
      <dd>
        <span class="peer">{s.peerName}</span>
        {#if s.peerAddr && s.peerAddr !== s.peerName}<span class="muted addr">{s.peerAddr}</span>{/if}
      </dd>
      {#if role === "sender" && s.sourceName}
        <dt>{tr("sharedScreen")}</dt>
        <dd>
          {#if s.sourceVirtual}
            <span class="peer">{s.sourceWidth > 0 ? trf("extendScreen", { w: s.sourceWidth, h: s.sourceHeight }) : tr("extendScreenNoSize")}</span>
            {#if app.extend?.attachedByApp}<span class="muted addr" {@attach tip(() => tr("extendAttachedNote"))}>{s.sourceName}</span>{/if}
          {:else}
            <span class="peer">{trf("mirroredScreen", { name: s.sourceName })}</span>
          {/if}
        </dd>
      {/if}
      {#if s.powerSaving && s.phase === "streaming"}
        <dt>{tr("powerSaving")}</dt>
        <dd>{powerText}</dd>
      {/if}
      {#if s.path && live}
        <dt>{tr("pathRow")}</dt>
        {#if s.path === "codeDirect"}
          <dd {@attach tip(() => tr("pathDirectTip"))}>{tr(PATH_KEY[s.path])}</dd>
        {:else}
          <dd>{tr(PATH_KEY[s.path])}</dd>
        {/if}
      {/if}
      {#if s.cableMbps > 0 && live}
        <dt>{tr("cableRow")}</dt>
        <dd class="tone-ok" {@attach tip(() => tr("cableTip"))}>{trf("cableOn", { speed: gbitText(s.cableMbps, store.lang) })}</dd>
      {/if}
      {#if s.audio && live}
        <dt>{tr("audioRow")}</dt>
        <dd>{role === "sender" ? tr("audioOnSender") : tr("audioOnReceiver")}</dd>
      {/if}
      {#if pres?.active && live}
        <dt>{tr("presentRow")}</dt>
        <dd>
          {#if pres.windows === "hint"}
            <span class="tone-warn">{tr("presentHint")}</span>
            <button class="link-btn present-open" onclick={openQuiet}>{tr("presentOpen")}</button>
          {:else if pres.windows === "held"}
            {tr("presentHeld")}
          {:else}
            {tr("presentOwn")}
          {/if}
        </dd>
      {/if}
      {#if s.remoteInput && s.phase === "streaming"}
        <dt>{tr("remoteInput")}</dt>
        <dd class="tone-warn">{role === "sender" ? tr("remoteInputOnSender") : tr("remoteInputOnReceiver")}</dd>
      {/if}
      {#if s.clipboard && s.phase === "streaming"}
        <dt>{tr("clipboardRow")}</dt>
        <dd>{tr("clipboardOn")}</dd>
      {/if}
      {#if s.touch && s.phase === "streaming"}
        <dt>{tr("touchRow")}</dt>
        <dd class="tone-warn">{role === "sender" ? tr("touchOnSender") : tr("touchOnReceiver")}</dd>
      {/if}
      {#if s.pen && s.phase === "streaming"}
        <dt>{tr("penRow")}</dt>
        <dd class="tone-warn">{role === "sender" ? tr("penOnSender") : tr("penOnReceiver")}</dd>
      {/if}
      {#if s.files && s.phase === "streaming"}
        <dt>{tr("filesRow")}</dt>
        <dd>{tr("filesOn")}</dd>
      {/if}
      {#if s.codec}
        <dt>{tr("codec")}</dt>
        <dd>{s.codec}</dd>
      {/if}
      {#if s.width > 0}
        <dt>{tr("resolution")}</dt>
        {#if reduced}
          <dd class="tone-warn" {@attach tip(() => trf("resolutionReducedTip", { now: resolution(s.reducedWidth, s.reducedHeight), full: resolution(s.width, s.height) }))}>
            {trf("resolutionReduced", { p: Math.min(s.reducedWidth, s.reducedHeight) })}{fps ? ` · ${fps} fps` : ""}
          </dd>
        {:else}
          <dd>{resolution(s.width, s.height)}{fps ? ` · ${fps} fps` : ""}</dd>
        {/if}
      {/if}
      {#if role === "sender" && s.encoder}
        <dt>{tr("encoder")}</dt>
        <dd class="small">
          {s.encoder}
          {#if s.encoderSoftware && app.caps.encoderFallback}<small class="tone-warn enc-note">{tr("encoderFallback")}</small>{/if}
        </dd>
      {/if}
      {#if role === "receiver" && s.decoder}
        <dt>{tr("decoder")}</dt>
        <dd class="small">{s.decoder}</dd>
      {/if}
    </dl>
    {#if s.codecNote}
      <p class="note hint"><Icon name="info" size={13} /> <span>{tx(s.codecNote)}</span></p>
    {/if}
    {#if extending && ext.wanted && !ext.exact && ext.width > 0}
      {@const want = { w: ext.wanted.width, h: ext.wanted.height }}
      <p class="note hint">
        <Icon name="info" size={13} />
        <span
          >{trf("addModeShort", want)}
          <button class="link-btn inline" onclick={addMode} disabled={adding} {@attach tip(() => trf("addModeHint", { ...want, cw: ext.width, ch: ext.height }))}>{trf("addMode", want)}</button></span
        >
      </p>
    {/if}
    {#if extending}
      <div class="place">
        <div class="ptext">
          <b>{tr("placeTitle")}</b>
          <small class="muted">{tr("placeHint")}</small>
        </div>
        <ScreenPlace />
      </div>
    {/if}
  {/if}

  {#if actions}
    <div class="actions">{@render actions()}</div>
  {/if}
</section>

<style>
  .phase {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  h2 {
    font-size: 17px;
    font-weight: 650;
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tone-text {
    color: var(--text);
  }
  .dot {
    width: 11px;
    height: 11px;
    border-radius: 50%;
    flex: none;
    background: var(--muted);
  }
  .dot-ok {
    background: var(--ok);
    box-shadow: 0 0 8px var(--ok);
  }
  .dot-warn {
    background: var(--warn);
    box-shadow: 0 0 8px var(--warn);
  }
  .dot-bad {
    background: var(--bad);
    box-shadow: 0 0 8px var(--bad);
  }
  .pulse {
    animation: pulse 1.4s ease-in-out infinite;
  }
  @keyframes pulse {
    50% {
      opacity: 0.35;
    }
  }
  .time {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .facts {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 5px 14px;
    align-items: baseline;
  }
  dt {
    font-size: 12px;
    color: var(--muted);
    white-space: nowrap;
  }
  dd {
    margin: 0;
    font-weight: 600;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .enc-note {
    display: block;
    margin-top: 2px;
  }
  dd.small {
    font-weight: 500;
    font-size: 12px;
  }
  .addr {
    font-weight: 400;
    font-size: 12px;
    margin-left: 6px;
  }
  .note {
    display: flex;
    gap: 6px;
    align-items: flex-start;
  }
  .note :global(svg) {
    flex: none;
    margin-top: 2px;
  }
  .error {
    display: flex;
    gap: 10px;
    align-items: flex-start;
  }
  .etext {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .link-btn {
    align-self: flex-start;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    background: none;
    padding: 0;
    font-size: 12px;
    color: var(--accent-text);
  }
  .link-btn.inline {
    display: inline;
    font-weight: 600;
  }
  .place {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
  }
  .ptext {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .present-open {
    margin-left: 6px;
    font-weight: 600;
    white-space: nowrap;
  }
  code {
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 11px;
    color: var(--muted);
    overflow-wrap: anywhere;
    user-select: text;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
    align-items: center;
    margin-top: 4px;
  }
</style>
