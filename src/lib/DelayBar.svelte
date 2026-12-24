<script lang="ts">
  /** Where the picture's delay comes from: one bar in four parts, each named with its time, and what holds it up. */
  import type { LinkStats, Session } from "./api";
  import { delayParts, delayReason } from "./delay";
  import { ms } from "./format";
  import { tr } from "./tr";
  import { tip } from "./tip.svelte";

  let { link, session }: { link: LinkStats; session: Session } = $props();

  const parts = $derived(delayParts(link.stages));
  const reason = $derived(delayReason(link, session));
  const text = (v: number) => (v > 0 ? ms(v) : "0 ms");
</script>

{#if parts.length}
  <div class="delay">
    <span class="lab">{tr("delayTitle")}</span>
    <div class="bar" aria-hidden="true">
      {#each parts as p (p.id)}
        {#if p.ms > 0}<i class={p.id} style:flex-grow={p.share} use:tip={`${tr(p.key)}: ${text(p.ms)}. ${tr(p.tip)}`}></i>{/if}
      {/each}
    </div>
    <ul>
      {#each parts as p (p.id)}
        <li use:tip={tr(p.tip)}><i class={p.id}></i><span>{tr(p.key)}</span> <b>{text(p.ms)}</b></li>
      {/each}
    </ul>
    {#if reason}
      <p class="hint" class:strong={reason.tone === "warn"}>{tr(reason.key)}</p>
    {/if}
  </div>
{/if}

<style>
  /* four fixed colours in the order the picture goes through the parts (checked for colour blindness on both grounds) */
  .delay {
    --prepare: #257de0;
    --network: #f47230;
    --decode: #00b894;
    --show: #f2a600;
    display: flex;
    flex-direction: column;
    gap: 7px;
  }
  :global(:root[data-theme="dark"]) .delay {
    --prepare: #338ced;
    --network: #e76624;
    --decode: #00a888;
    --show: #d28e05;
  }
  .lab {
    font-size: 11px;
    color: var(--muted);
  }
  .bar {
    display: flex;
    gap: 2px;
    height: 12px;
  }
  .bar i {
    min-width: 3px;
    flex-basis: 0;
    transition: flex-grow 0.4s ease;
  }
  .bar i:first-child {
    border-radius: 4px 0 0 4px;
  }
  .bar i:last-child {
    border-radius: 0 4px 4px 0;
  }
  .prepare {
    background: var(--prepare);
  }
  .network {
    background: var(--network);
  }
  .decode {
    background: var(--decode);
  }
  .show {
    background: var(--show);
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 3px 14px;
    font-size: 12px;
  }
  li {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }
  li i {
    width: 9px;
    height: 9px;
    border-radius: 3px;
    flex: none;
  }
  li span {
    flex: 1;
    min-width: 0;
    color: var(--muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  li b {
    font-weight: 650;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .strong {
    color: var(--text);
  }
  @media (prefers-reduced-motion: reduce) {
    .bar i {
      transition: none;
    }
  }
</style>
