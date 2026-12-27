<script lang="ts">
  /** The sender's extra displays: found on the network or paired before; pair, connect, forget; pair by address. */
  import Icon from "./Icon.svelte";
  import Dialog from "./Dialog.svelte";
  import { peerRows, type PeerRow } from "./options";
  import { parseAddress } from "./format";
  import { tr, trf } from "./tr";
  import { tip } from "./tip.svelte";
  import { store } from "./store.svelte";
  import { call } from "./backend";

  const app = $derived(store.app!);
  const rows = $derived(peerRows(app.peers, app.trusted, app.session));
  const pairingBusy = $derived(app.pairing.active || app.session.phase === "pairing");

  let addrOpen = $state(false);
  let addr = $state("");
  const parsed = $derived(parseAddress(addr));
  let forgetting = $state<PeerRow | null>(null);
  /** "Uyandır": per device, what the last press did (shown under its name for a while). */
  let woke = $state<Record<string, { ok: boolean; text: string }>>({});
  async function wake(r: PeerRow) {
    try {
      await call<number>("wake_device", { id: r.id });
      woke[r.id] = { ok: true, text: tr("wakeSent") };
    } catch (e) {
      woke[r.id] = { ok: false, text: trf("wakeFailed", { error: String(e) }) };
    }
    setTimeout(() => delete woke[r.id], 30_000);
  }

  async function pairAddress() {
    if (!parsed) return;
    addrOpen = false;
    await store.run("pair_address", { addr: parsed });
    addr = "";
  }
  async function forget() {
    const r = forgetting;
    forgetting = null;
    if (r) await store.run("forget_device", { id: r.id });
  }
  function focus(el: HTMLInputElement) {
    el.focus();
  }
</script>

<section class="card peers">
  <div class="head">
    <span class="card-title"><Icon name="extra" size={15} /> {tr("peersTitle")}</span>
    <button class="btn sm" onclick={() => (addrOpen = true)} disabled={pairingBusy}>
      <Icon name="plus" size={13} />
      {tr("pairByAddress")}
    </button>
  </div>

  {#if rows.length === 0}
    <div class="empty well">
      <span class="pic"><Icon name="wifi" size={26} /></span>
      <b>{tr("noPeersTitle")}</b>
      <p class="hint">{tr("noPeersHint")}</p>
    </div>
  {:else}
    <ul>
      {#each rows as r (r.id)}
        <li class:offline={!r.online}>
          <span class="ico"><Icon name="laptop" size={18} /></span>
          <div class="who">
            <div class="name-row">
              <span class="name">{r.name}</span>
              {#if r.current && app.session.phase === "streaming"}
                <span class="badge accent">{tr("streamingBadge")}</span>
              {:else if r.busy}
                <span class="badge warn">{tr("busyBadge")}</span>
              {/if}
              {#if !r.online}
                <span class="badge">{tr("offlineBadge")}</span>
              {:else if r.paired}
                <span class="badge ok">{tr("pairedBadge")}</span>
              {:else}
                <span class="badge accent">{tr("newBadge")}</span>
              {/if}
            </div>
            <span class="addr muted">{r.addr}</span>
            {#if woke[r.id] && !r.online}<span class="wake-note {woke[r.id].ok ? 'tone-ok' : 'tone-bad'}">{woke[r.id].text}</span>{/if}
          </div>
          <div class="acts">
            {#if !r.paired}
              <button class="btn sm" disabled={pairingBusy || r.busy || !r.online} onclick={() => store.run("pair_device", { id: r.id })}>
                {tr("pair")}
              </button>
            {:else if !r.current && (r.online || !r.canWake)}
              <button class="btn sm" disabled={!r.online || r.busy || pairingBusy} onclick={() => store.run("connect_device", { id: r.id })}>
                {tr("connect")}
              </button>
            {/if}
            {#if r.canWake && !r.online}
              <button class="btn sm" {@attach tip(() => tr("wakeHint"))} onclick={() => wake(r)}>{tr("wake")}</button>
            {/if}
            {#if r.paired}
              <button class="icon-btn sm" {@attach tip(() => tr("forget"))} aria-label={tr("forget")} onclick={() => (forgetting = r)}>
                <Icon name="trash" size={14} />
              </button>
            {/if}
          </div>
        </li>
      {/each}
    </ul>
  {/if}
</section>

{#if addrOpen}
  <Dialog title={tr("addressTitle")} icon="link" onClose={() => (addrOpen = false)}>
    <p class="hint">{tr("addressHint")}</p>
    <input
      class="field"
      class:bad={addr.trim() !== "" && !parsed}
      placeholder={tr("addressPlaceholder")}
      bind:value={addr}
      use:focus
      spellcheck="false"
      onkeydown={(e) => e.key === "Enter" && pairAddress()}
    />
    {#if addr.trim() !== "" && !parsed}<p class="hint tone-bad">{tr("addressInvalid")}</p>{/if}
    {#snippet actions()}
      <button class="btn" onclick={() => (addrOpen = false)}>{tr("cancel")}</button>
      <button class="btn primary" disabled={!parsed} onclick={pairAddress}>{tr("pair")}</button>
    {/snippet}
  </Dialog>
{/if}

{#if forgetting}
  <Dialog title={tr("forgetTitle")} icon="trash" onClose={() => (forgetting = null)}>
    <p>{trf("forgetText", { name: forgetting.name })}</p>
    {#snippet actions()}
      <button class="btn" onclick={() => (forgetting = null)}>{tr("cancel")}</button>
      <button class="btn danger" onclick={forget}>{tr("forget")}</button>
    {/snippet}
  </Dialog>
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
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
    padding: 9px 10px 9px 12px;
    border-radius: 13px;
    box-shadow: var(--inset-sm);
    min-width: 0;
  }
  li.offline .name,
  li.offline .ico {
    opacity: 0.6;
  }
  .ico {
    color: var(--accent-2);
    display: grid;
    flex: none;
  }
  .who {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .name-row {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-width: 0;
  }
  .name {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 100%;
  }
  .wake-note {
    display: block;
    font-size: 12px;
    margin-top: 2px;
  }
  .addr {
    font-size: 11.5px;
  }
  .acts {
    display: flex;
    gap: 8px;
    align-items: center;
    flex: none;
  }
  .icon-btn.sm {
    width: 28px;
    height: 28px;
    border-radius: 9px;
  }
  .empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
    gap: 6px;
    padding: 18px 16px;
  }
  .pic {
    color: var(--muted);
    display: grid;
  }
</style>
