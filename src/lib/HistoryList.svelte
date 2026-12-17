<script lang="ts">
  // "Son Oturumlar": the last sessions, newest first (sessions.json, kept by the backend; numbers only).
  import type { SessionRecord } from "./api";
  import { call } from "./backend";
  import { duration, mbps, ms, resolution, when } from "./format";
  import { loss, tr, tx } from "./tr";
  import { store } from "./store.svelte";

  const SHOWN = 8;
  let records = $state<SessionRecord[]>([]);
  let all = $state(false);
  const lang = $derived(store.lang);
  const shown = $derived(all ? records : records.slice(0, SHOWN));

  async function load() {
    try {
      records = await call<SessionRecord[]>("session_history");
    } catch {
      records = [];
    }
  }
  async function clear() {
    records = await call<SessionRecord[]>("clear_session_history");
  }
  // on opening, and again when the phase changes (a session that just ended shows up)
  $effect(() => {
    void store.app?.session.phase;
    load();
  });
</script>

<div class="history">
  <div class="head">
    <div class="lbl">
      <b>{tr("historyTitle")}</b>
      <small>{tr("historyHint")}</small>
    </div>
    {#if records.length}<button class="btn sm" onclick={clear}>{tr("historyClear")}</button>{/if}
  </div>
  {#if !records.length}
    <p class="hint">{tr("historyEmpty")}</p>
  {:else}
    <ul>
      {#each shown as r (r.started + r.role)}
        <li class="well">
          <div class="top">
            <span class="peer">{r.role === "sender" ? "→" : "←"} {r.peerName}</span>
            <span class="muted">{when(r.started, lang)} · {duration(r.seconds)}</span>
          </div>
          <div class="nums muted">
            {[r.codec, resolution(r.width, r.height), `${r.fps.toFixed(0)} fps`, ms(r.latencyMs)].filter(Boolean).join(" · ")} ·
            {tr("loss")} {loss(r.lossPct)} · {mbps(r.mbps)}
            {#if r.end}<span class="tone-bad"> · {tx(r.end)}</span>{/if}
          </div>
        </li>
      {/each}
    </ul>
    {#if records.length > SHOWN}
      <button class="btn sm more" onclick={() => (all = !all)}>{all ? tr("historyLess") : tr("historyAll")}</button>
    {/if}
  {/if}
</div>

<style>
  .history {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px 0 4px;
  }
  .head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .lbl small,
  .hint {
    color: var(--muted);
    font-size: 12px;
    margin: 0;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  li {
    padding: 8px 12px;
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-size: 12.5px;
  }
  .top {
    display: flex;
    justify-content: space-between;
    gap: 10px;
  }
  .peer {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .muted {
    color: var(--muted);
  }
  .nums {
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  .more {
    align-self: flex-start;
  }
</style>
