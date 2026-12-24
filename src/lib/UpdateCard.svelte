<script lang="ts">
  /**
   * The update on offer (Settings > Updates, opened by the title-bar indicator and the tray's "Güncelle · vX"):
   * versions, download size, the release notes per version, then "Daha Sonra" / "Güncelle". "Güncelle" downloads with
   * a progress bar and a Cancel button, then installs and restarts the app, but never while it is in the middle of
   * something (a transfer, a session, unsaved edits: `Shell::moment`): the update then waits ("Güncelleme Bekliyor")
   * until that is over, or until "Şimdi Kur".
   * A failure stays here with "Tekrar Dene"; the old version keeps running. Like PulseTray's update screen.
   */
  import Icon from "./Icon.svelte";
  import { update } from "./update.svelte";
  import { store } from "./store.svelte";
  import { tr, trf } from "./tr";
  import { errorText, percent, progressText, splitNotes } from "./updates";
  import { size } from "./format";

  /** Back to the main view ("Daha Sonra"). */
  let { leave }: { leave: () => void } = $props();

  const u = $derived(update.status!);
  const offer = $derived(update.offer!);
  const st = $derived(update.phase);
  /** The notes as plain text, one block per version this PC does not have yet (never put on the page as markup). */
  const notes = $derived(splitNotes(offer.notes, u.current));

  /** "Güncelle" was pressed and the backend has not answered yet (the card reacts at once). */
  let pressed = $state(false);
  let pressedTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    void st; // any change of state means the backend heard us
    pressed = false;
    clearTimeout(pressedTimer);
  });
  async function press() {
    if (pressed) return;
    pressed = true;
    clearTimeout(pressedTimer);
    pressedTimer = setTimeout(() => (pressed = false), 5000);
    if (!(await update.go())) pressed = false;
  }

  /** "Daha Sonra": this version no longer installs by itself (the indicator and the tray row stay; "Güncelle" always
   * works), and the window goes back to the main view, like PulseTray's update screen. */
  function later() {
    void update.later();
    leave();
  }

  const downloading = $derived(st === "downloading" || (pressed && st === "idle"));
  const installing = $derived(st === "installing");
  /** Downloaded, but something holds the install back. */
  const heldBySession = $derived(st === "ready" && u.waitingFor === "session");
  const pct = $derived(st === "downloading" ? percent(u.done, u.total) : null);
  const progress = $derived(st === "downloading" ? progressText(u.done, u.total, update.speed, store.lang) : "");
</script>

<section class="card upd" aria-live="polite">
  <div class="head">
    <span class="ico"><Icon name="download" size={20} /></span>
    <div class="ver">
      <b>{trf("updateFrom", { from: u.current, to: offer.version })}</b>
      {#if offer.size}<small>{trf("updateSize", { size: size(offer.size, store.lang) })}</small>{/if}
    </div>
    {#if offer.mandatory}<span class="badge warn">{tr("updateMandatory")}</span>{/if}
  </div>

  <div class="notes-wrap">
    <h3>{tr("updateNotes")}</h3>
    <!-- Plain text only: never {@html} (the notes come from a server). Focusable so the keyboard can scroll it. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="notes well" tabindex="0" role="region" aria-label={tr("updateNotes")}>
      {#each notes as n, i (i)}
        <div class="block">
          {#if n.version && notes.length > 1}<h4>{"v" + n.version}</h4>{/if}
          {#if n.text}<p>{n.text}</p>{/if}
        </div>
      {:else}
        <p class="muted">{tr("updateNoNotes")}</p>
      {/each}
    </div>
  </div>

  {#if downloading}
    <div class="status">
      <div class="line">
        <span>{tr("updateDownloading")}</span>
        <span class="num">{progress}</span>
      </div>
      <div class={["bar", { indet: pct === null }]} role="progressbar" aria-label={tr("updateDownloading")} aria-valuemin="0" aria-valuemax="100" aria-valuenow={pct ?? undefined}>
        <i style:width={pct === null ? undefined : `${pct}%`}></i>
      </div>
      {#if u.waitingFor === "session"}<p class="hint">{tr("updateWaitSessionSoon")}</p>{/if}
    </div>
  {:else if installing}
    <div class="status inst">
      <span class="spin" aria-hidden="true"></span>
      <span>{tr("updateInstalling")}</span>
    </div>
  {:else if st === "failed"}
    <p class="well msg tone-bad" role="alert">{errorText(u.phase.error ?? "", store.lang)}</p>
  {:else if heldBySession}
    <div class="well msg wait">
      <span class="wico"><Icon name="clock" size={16} /></span>
      <div>
        <p>{trf("updateWaitSession", { v: offer.version })}</p>
        <small class="muted">{tr("updateInstallNowHint")}</small>
      </div>
    </div>
  {:else if st === "ready" && u.waitingFor === "window"}
    <p class="ok tone-ok">{trf("updateWaitWindow", { v: offer.version })}</p>
  {/if}

  {#if !installing}
    <div class="actions">
      {#if downloading}
        <button class="btn" disabled={st !== "downloading"} onclick={() => update.cancel()}>{tr("updateCancel")}</button>
      {:else if heldBySession}
        <button class="btn" onclick={later}>{tr("updateLater")}</button>
        <button class="btn" onclick={() => update.installNow()}>{tr("updateInstallNow")}</button>
      {:else}
        <button class="btn" onclick={later}>{tr("updateLater")}</button>
        <button class="btn primary" disabled={pressed} onclick={press}>
          {st === "failed" ? tr("updateRetry") : tr("updateNow")}
        </button>
      {/if}
    </div>
  {/if}
</section>

<style>
  .upd {
    gap: 14px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 12px;
    min-width: 0;
  }
  .ico {
    flex: none;
    width: 38px;
    height: 38px;
    border-radius: 12px;
    display: grid;
    place-items: center;
    color: var(--accent);
    box-shadow: var(--inset-sm);
  }
  .ver {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ver b {
    font-size: 16px;
    font-weight: 700;
    overflow-wrap: anywhere;
  }
  .ver small {
    font-size: 12px;
    color: var(--muted);
  }
  .notes-wrap {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  h3 {
    font-size: 12px;
    font-weight: 700;
    color: var(--muted);
  }
  .notes {
    max-height: 190px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 10px;
    font-size: 12.5px;
    line-height: 1.5;
    user-select: text;
    -webkit-user-select: text;
    outline: none;
  }
  .notes:focus-visible {
    outline: 2px solid color-mix(in srgb, var(--accent-text) 70%, transparent);
    outline-offset: 1px;
  }
  .block {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  h4 {
    font-size: 12px;
    font-weight: 700;
    color: var(--accent-text);
  }
  .block p {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .status {
    display: flex;
    flex-direction: column;
    gap: 7px;
    font-size: 12px;
  }
  .status.inst {
    flex-direction: row;
    align-items: center;
    gap: 9px;
    font-weight: 600;
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    gap: 2px 10px;
    font-weight: 600;
  }
  .num {
    color: var(--muted);
    font-weight: 500;
    font-variant-numeric: tabular-nums;
    overflow-wrap: anywhere;
  }
  .bar {
    height: 10px;
    border-radius: 6px;
    box-shadow: var(--inset-sm);
    overflow: hidden;
  }
  .bar i {
    display: block;
    height: 100%;
    border-radius: 6px;
    background: var(--accent);
    transition: width 0.25s linear;
  }
  .bar.indet i {
    width: 35%;
    animation: slide 1.1s ease-in-out infinite alternate;
  }
  @keyframes slide {
    from {
      transform: translateX(0);
    }
    to {
      transform: translateX(185%);
    }
  }
  .spin {
    flex: none;
    width: 13px;
    height: 13px;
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
  .msg {
    font-size: 12.5px;
    line-height: 1.45;
    overflow-wrap: anywhere;
  }
  .msg.tone-bad {
    font-weight: 600;
  }
  .wait {
    display: flex;
    gap: 10px;
    align-items: flex-start;
  }
  .wait p {
    font-weight: 600;
  }
  .wait small {
    display: block;
    margin-top: 3px;
    font-size: 12px;
    line-height: 1.4;
  }
  .wico {
    flex: none;
    margin-top: 1px;
    color: var(--warn);
  }
  .ok {
    font-size: 12.5px;
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 10px;
  }
</style>
