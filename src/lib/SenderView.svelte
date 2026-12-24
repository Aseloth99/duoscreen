<script lang="ts">
  /** The main PC: what is being shared, how good the link is, and the extra displays around. */
  import Icon from "./Icon.svelte";
  import StatusCard from "./StatusCard.svelte";
  import LinkCard from "./LinkCard.svelte";
  import PeerList from "./PeerList.svelte";
  import VirtualHelper from "./VirtualHelper.svelte";
  import NetworkBanner from "./NetworkBanner.svelte";
  import FilesCard from "./FilesCard.svelte";
  import CodeConnect from "./CodeConnect.svelte";
  import { peerRows, sessionActive, startTarget } from "./options";
  import { warningKey } from "./link";
  import { tr } from "./tr";
  import { store } from "./store.svelte";

  const app = $derived(store.app!);
  const s = $derived(app.session);
  const active = $derived(sessionActive(s));
  const target = $derived(startTarget(peerRows(app.peers, app.trusted, s)));
  const warn = $derived(s.phase === "streaming" ? warningKey(app.link.warning) : null);
  /** No virtual display driver and "Yansıt" not chosen: the helper explains (mirroring for now / driver needed). */
  const needVirtual = $derived((store.settings?.displayMode ?? "auto") !== "mirror" && app.virtualDisplay?.state === "none");
  let busy = $state(false);

  async function toggle() {
    busy = true;
    if (active) await store.run("disconnect");
    else if (target.id) await store.run("connect_device", { id: target.id });
    busy = false;
  }
</script>

<div class="stack">
  <NetworkBanner />
  {#if needVirtual}
    <VirtualHelper />
  {/if}
  <div class="cols">
    <div class="col">
      {#if warn}
        <div class="banner" role="alert">
          <span class="wicon"><Icon name="warning" size={18} /></span>
          <div>
            <b>{tr("warnTitle")}</b>
            <p>{tr(warn)}</p>
          </div>
        </div>
      {/if}
      <StatusCard>
        {#snippet actions()}
          {#if active}
            <button class="btn big" onclick={toggle} disabled={busy}>
              <Icon name="stop" size={15} />
              {tr("stopSharing")}
            </button>
          {:else}
            <button class="btn big primary" onclick={toggle} disabled={busy || !target.id || s.phase === "pairing"}>
              <Icon name="play" size={15} />
              {tr("startSharing")}
            </button>
            {#if !target.id && target.reason}<span class="hint">{tr(target.reason)}</span>{/if}
          {/if}
        {/snippet}
      </StatusCard>
      <LinkCard link={app.link} session={s} live={s.phase === "streaming"} />
    </div>
    <div class="col">
      <PeerList />
      {#if !active || app.code.active || app.code.stage}
        <CodeConnect />
      {/if}
      <FilesCard />
    </div>
  </div>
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
  .banner {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 12px 14px;
    border-radius: 16px;
    background: color-mix(in srgb, var(--warn) 16%, var(--bg));
    box-shadow:
      var(--raised-sm),
      inset 0 0 0 1px color-mix(in srgb, var(--warn) 45%, transparent);
  }
  .banner b {
    color: var(--warn-text);
  }
  .banner p {
    font-size: 12px;
    margin-top: 2px;
    line-height: 1.4;
  }
  .wicon {
    color: var(--warn-text);
    display: grid;
    flex: none;
    margin-top: 1px;
  }
</style>
