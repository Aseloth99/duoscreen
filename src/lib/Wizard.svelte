<script lang="ts">
  /**
   * The setup wizard: opens by itself on the first run, again from Settings > General. Short and skippable:
   * role -> pairing -> (sender) virtual screen -> firewall -> connection test. The virtual screen step says the
   * driver is there (DuoScreen turns its screen on for each session) or explains how to get it (VirtualHelper). Every step after
   * the first has Geri (back to the step before, the role step included); the step logic is in wizard.ts.
   */
  import Icon from "./Icon.svelte";
  import Welcome from "./Welcome.svelte";
  import PeerList from "./PeerList.svelte";
  import VirtualHelper from "./VirtualHelper.svelte";
  import NetworkBanner from "./NetworkBanner.svelte";
  import LinkTest from "./LinkTest.svelte";
  import { tr, trf } from "./tr";
  import { store } from "./store.svelte";
  import type { Key } from "./i18n";
  import { publicNetwork } from "./options";
  import { backFrom, nextFrom, startStep, wizardSteps, type Step } from "./wizard";

  const app = $derived(store.app!);
  const role = $derived(app.settings.role);
  const steps = $derived(wizardSteps(role));
  const TITLE: Record<Step, Key> = { role: "wizRole", pair: "wizPair", virtual: "wizVirtual", firewall: "wizFirewall", test: "wizTest" };
  // reopened from Settings with a role already chosen: start at pairing
  let i = $state(startStep(store.app?.settings.role ?? "none"));
  // dev only (vite + mock, for screenshots): open a given step straight from the URL
  if (import.meta.env.DEV && typeof window !== "undefined" && !("__TAURI_INTERNALS__" in window)) {
    const q = new URLSearchParams(window.location.search);
    if (q.has("wizstep")) i = Math.max(0, Number(q.get("wizstep")) || 0);
  }
  const step = $derived(steps[Math.min(i, steps.length - 1)]);
  const last = $derived(i >= steps.length - 1);
  // the role step moves on when a card is pressed (also the role already chosen, after Geri): not by itself, or
  // Geri from pairing would bounce straight back
  function picked() {
    i = nextFrom(0, wizardSteps(store.app?.settings.role ?? "none"), store.app?.settings.role ?? "none");
  }
  // the most recently paired computer
  const paired = $derived(app.trusted.reduce<(typeof app.trusted)[number] | null>((a, t) => (!a || t.pairedAt > a.pairedAt ? t : a), null));
  const publicNet = $derived(publicNetwork(app.networks ?? [], store.settings?.hiddenNetworkWarnings ?? []) !== null);
  const anyPublic = $derived(app.networks?.some((n) => n.category === "public") ?? false);
  /** A driver is there: "Genişlet" turns the virtual screen on by itself for each session. */
  const vdOn = $derived(app.virtualDisplay.state !== "none" || store.settings?.displayMode === "mirror");
  const addrs = $derived((app.identity.addrs ?? []).filter(Boolean));

  function close() {
    store.wizard = false;
    store.view = "main";
  }
</script>

<section class="wiz" aria-label={tr("wizTitle")}>
  <header>
    <div class="steps" aria-hidden="true">
      {#each steps as s, n (s)}
        <span class="dot" class:on={n === i} class:done={n < i}></span>
      {/each}
    </div>
    <span class="hint">{trf("wizStep", { n: i + 1, total: steps.length })}</span>
    {#if role !== "none"}
      <button class="btn sm skip" onclick={close}>{tr("wizSkip")}</button>
    {/if}
  </header>

  {#if step !== "role"}
    <h2 id="wiz-title">{tr(TITLE[step])}</h2>
  {/if}

  <div class="body">
    {#if step === "role"}
      <Welcome selected={role} onpicked={picked} />
    {:else if step === "pair"}
      <p class="hint lead">
        {role === "receiver" ? trf("wizPairReceiver", { name: app.settings.deviceName, role: tr("roleSender") }) : trf("wizPairSender", { role: tr("roleReceiver") })}
      </p>
      {#if role === "sender"}
        <PeerList />
      {:else if addrs.length}
        <p class="hint lead">{tr("address")}: <b class="addr">{addrs.join(" · ")}</b></p>
      {/if}
      <p class="state" aria-live="polite">
        {#if paired}
          <span class="tone-ok"><Icon name="check" size={15} /> {trf("wizPaired", { name: paired.name })}</span>
        {:else}
          <span class="hint"><span class="spin"></span> {tr("wizWaitingPair")}</span>
        {/if}
      </p>
    {:else if step === "virtual"}
      {#if vdOn}
        <p class="state"><span class="tone-ok"><Icon name="check" size={15} /> {tr("wizVdOn")}</span></p>
      {:else}
        <VirtualHelper />
      {/if}
    {:else if step === "firewall"}
      <div class="well fw">
        <Icon name="shield" size={22} />
        <p>{tr("wizFirewallText")}</p>
      </div>
      {#if publicNet}
        <NetworkBanner />
      {:else if app.networks?.length && !anyPublic}
        <p class="state"><span class="tone-ok"><Icon name="check" size={15} /> {tr("wizFirewallOk")}</span></p>
      {/if}
    {:else}
      {#if role === "sender"}
        <p class="hint lead">{tr("linkTestHint")}</p>
      {/if}
      <LinkTest />
    {/if}
  </div>

  {#if step !== "role" || role !== "none"}
    <footer>
      {#if i > 0}
        <button class="btn" data-back onclick={() => (i = backFrom(i))}><Icon name="back" size={14} /> {tr("wizBack")}</button>
      {:else}
        <span></span>
      {/if}
      {#if last}
        <button class="btn primary" onclick={close}>{tr("wizFinish")}</button>
      {:else}
        <button class="btn primary" onclick={() => (i = nextFrom(i, steps, role))}>{tr("wizNext")}</button>
      {/if}
    </footer>
  {/if}
</section>

<style>
  .wiz {
    display: flex;
    flex-direction: column;
    gap: 14px;
    max-width: 680px;
    width: 100%;
    margin: 0 auto;
    padding: 4px 4px 8px;
  }
  header {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .steps {
    display: flex;
    gap: 6px;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--muted) 35%, transparent);
    transition:
      width 0.2s,
      background 0.2s;
  }
  .dot.done {
    background: color-mix(in srgb, var(--accent) 55%, transparent);
  }
  .dot.on {
    width: 22px;
    border-radius: 4px;
    background: var(--accent);
  }
  .skip {
    margin-left: auto;
  }
  h2 {
    font-size: 19px;
    font-weight: 650;
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-height: 220px;
  }
  .lead {
    font-size: 13px;
  }
  .state {
    font-size: 13px;
  }
  .addr {
    color: var(--text);
    font-variant-numeric: tabular-nums;
  }
  .state span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .fw {
    display: flex;
    gap: 12px;
    align-items: flex-start;
    font-size: 13px;
    line-height: 1.45;
    color: var(--text);
  }
  .fw :global(svg) {
    flex: none;
    color: var(--accent-text);
    margin-top: 2px;
  }
  footer {
    display: flex;
    justify-content: space-between;
    gap: 10px;
  }
  .spin {
    display: inline-block;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    border: 2px solid color-mix(in srgb, var(--accent) 25%, transparent);
    border-top-color: var(--accent);
    animation: wizspin 0.9s linear infinite;
  }
  @keyframes wizspin {
    to {
      transform: rotate(360deg);
    }
  }
</style>
