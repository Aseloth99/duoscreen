<script lang="ts">
  /** The second PC: waits for the main PC, shows who is paired and where the picture opens. */
  import Icon from "./Icon.svelte";
  import Dialog from "./Dialog.svelte";
  import StatusCard from "./StatusCard.svelte";
  import LinkCard from "./LinkCard.svelte";
  import MonitorPicker from "./MonitorPicker.svelte";
  import NetworkBanner from "./NetworkBanner.svelte";
  import FilesCard from "./FilesCard.svelte";
  import CodeConnect from "./CodeConnect.svelte";
  import type { TrustedDevice } from "./api";
  import { fingerprint } from "./format";
  import { tr, trf } from "./tr";
  import { tip } from "./tip.svelte";
  import { store } from "./store.svelte";

  const app = $derived(store.app!);
  const s = $derived(app.session);
  const streaming = $derived(s.phase === "streaming");
  const waiting = $derived(s.phase === "idle" || s.phase === "searching");
  /** This PC's addresses, so the user can type one into "Pair by Address" on the sender. */
  const addrs = $derived((app.identity.addrs ?? []).filter(Boolean));
  const shownOn = $derived.by(() => {
    const id = store.settings?.presentMonitor ?? "";
    const m = app.monitors.find((x) => (id ? x.id === id : x.primary)) ?? app.monitors[0];
    return m?.name ?? tr("presentAuto");
  });
  let forgetting = $state<TrustedDevice | null>(null);

  async function forget() {
    const d = forgetting;
    forgetting = null;
    if (d) await store.run("forget_device", { id: d.id });
  }
</script>

<div class="stack">
  <NetworkBanner />
  <div class="cols">
    <div class="col">
      {#if waiting}
        <section class="card wait">
          <span class="pic"><Icon name="extra" size={34} /></span>
          <h2>{tr("waitingTitle")}</h2>
          <p class="hint">{tr("waitingHint")}</p>
          <div class="me well">
            <div>
              <span class="lab">{tr("thisPcName")}</span>
              <b>{app.identity.name}</b>
            </div>
            {#if addrs.length}
              <div>
                <span class="lab">{tr("thisPcAddress")}</span>
                <b>{addrs.join(", ")}</b>
              </div>
            {/if}
          </div>
        </section>
      {:else}
        <StatusCard hint={streaming ? (s.streamHidden ? tr("hiddenHint") : trf("streamingHintReceiver", { monitor: shownOn })) : ""}>
          {#snippet actions()}
            {#if streaming && s.streamHidden}
              <button class="btn big primary" onclick={() => store.run("show_stream")}>
                <Icon name="expand" size={15} />
                {tr("reopenStream")}
              </button>
            {/if}
            {#if s.phase !== "pairing"}
              <button class="btn" onclick={() => store.run("disconnect")}>
                <Icon name="stop" size={14} />
                {tr("endSession")}
              </button>
            {/if}
          {/snippet}
        </StatusCard>
        {#if streaming}
          {#if app.session.remoteInput}
            <p class="esc hint"><kbd>Shift</kbd>+<kbd>Esc</kbd> {tr("controlHint")}</p>
          {:else}
            <p class="esc hint"><kbd>Esc</kbd> {tr("escHint")}</p>
          {/if}
          <p class="esc hint"><kbd>F2</kbd> {tr("statsHint")}</p>
        {/if}
      {/if}
      {#if streaming}
        <LinkCard link={app.link} session={s} live={true} />
      {/if}
      {#if waiting || app.code.active || app.code.stage}
        <CodeConnect />
      {/if}
    </div>
    <div class="col">
      <section class="card">
        <span class="card-title"><Icon name="monitor" size={15} /> {tr("showOn")}</span>
        <MonitorPicker kind="present" />
      </section>
      <section class="card">
        <span class="card-title"><Icon name="shield" size={15} /> {tr("trustedTitle")}</span>
        {#if app.trusted.length === 0}
          <div class="empty well">
            <b>{tr("noTrusted")}</b>
            <p class="hint">{tr("noTrustedHint")}</p>
          </div>
        {:else}
          <ul>
            {#each app.trusted as d (d.id)}
              <li>
                <span class="ico"><Icon name="monitor" size={17} /></span>
                <div class="who">
                  <span class="name">{d.name}</span>
                  <span class="muted addr">{d.lastAddr}</span>
                </div>
                {#if s.peerId === d.id && streaming}<span class="badge accent">{tr("streamingBadge")}</span>{/if}
                <button class="icon-btn sm" {@attach tip(() => tr("forget"))} aria-label={tr("forget")} onclick={() => (forgetting = d)}>
                  <Icon name="trash" size={14} />
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </section>
      {#if !waiting}
        <FilesCard />
      {/if}
      <p class="fp hint" {@attach tip(() => tr("fingerprintHint"))}>
        <Icon name="key" size={13} />
        {fingerprint(app.identity.fingerprint)}
      </p>
    </div>
  </div>

  {#if forgetting}
    <Dialog title={tr("forgetTitle")} icon="trash" onClose={() => (forgetting = null)}>
      <p>{trf("forgetText", { name: forgetting.name })}</p>
      {#snippet actions()}
        <button class="btn" onclick={() => (forgetting = null)}>{tr("cancel")}</button>
        <button class="btn danger" onclick={forget}>{tr("forget")}</button>
      {/snippet}
    </Dialog>
  {/if}
</div>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 18px;
    min-width: 0;
  }
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 1.08fr) minmax(0, 1fr);
    gap: 18px;
    align-items: start;
  }
  .col {
    display: flex;
    flex-direction: column;
    gap: 18px;
    min-width: 0;
  }
  @container main (max-width: 680px) {
    .cols {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .wait {
    align-items: center;
    text-align: center;
    padding: 22px 20px;
    gap: 10px;
  }
  .wait h2 {
    font-size: 17px;
    font-weight: 650;
  }
  .pic {
    width: 66px;
    height: 66px;
    border-radius: 20px;
    display: grid;
    place-items: center;
    color: var(--accent);
    box-shadow: var(--inset);
  }
  .me {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: 6px 22px;
    width: 100%;
    margin-top: 4px;
  }
  .me div {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .lab {
    font-size: 11px;
    color: var(--muted);
  }
  .me b {
    font-size: 14px;
    overflow-wrap: anywhere;
  }
  .esc {
    display: flex;
    gap: 8px;
    align-items: baseline;
    padding: 0 6px;
  }
  kbd {
    font-family: inherit;
    font-size: 11px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 5px;
    box-shadow: var(--raised-sm);
    color: var(--text);
  }
  ul {
    list-style: none;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  li {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 10px 8px 12px;
    border-radius: 13px;
    box-shadow: var(--inset-sm);
  }
  .ico {
    color: var(--accent-2);
    display: grid;
  }
  .who {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .name {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .addr {
    font-size: 11.5px;
  }
  .icon-btn.sm {
    width: 28px;
    height: 28px;
    border-radius: 9px;
  }
  .empty {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .fp {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 6px;
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 11px;
  }
</style>
