<script lang="ts">
  /**
   * Pick a monitor: the one to mirror (sender, "Yansıt"; "" = the main screen; the virtual display is extended in
   * "Genişlet", never mirrored) or the one the picture is shown on (receiver; "" = the primary monitor).
   */
  import Icon from "./Icon.svelte";
  import { sortedMonitors } from "./options";
  import { tr } from "./tr";
  import { store } from "./store.svelte";

  let { kind }: { kind: "capture" | "present" } = $props();

  const monitors = $derived(sortedMonitors((store.app?.monitors ?? []).filter((m) => kind === "present" || !m.virtual)));
  const value = $derived(kind === "capture" ? (store.settings?.captureMonitor ?? "") : (store.settings?.presentMonitor ?? ""));
  const autoPick = $derived(monitors.find((m) => m.primary) ?? monitors[0] ?? null);
  /** The receiver's "" means the primary monitor: that row is shown as picked. */
  const picked = $derived(kind === "present" && value === "" ? (monitors.find((m) => m.primary)?.id ?? "") : value);

  function set(id: string) {
    store.update(kind === "capture" ? { captureMonitor: id } : { presentMonitor: id });
  }
</script>

<div class="list" role="radiogroup">
  {#if kind === "capture"}
    <button class="opt" class:on={value === ""} role="radio" aria-checked={value === ""} onclick={() => set("")}>
      <span class="radio"><i></i></span>
      <span class="txt">
        <b>{tr("monitorAuto")}</b>
        <small class="muted">{tr("monitorAutoHint")}{autoPick ? ` · ${autoPick.name}` : ""}</small>
      </span>
    </button>
  {/if}
  {#each monitors as m (m.id)}
    <button class="opt" class:on={picked === m.id} role="radio" aria-checked={picked === m.id} onclick={() => set(m.id)}>
      <span class="radio"><i></i></span>
      <span class="ico"><Icon name="monitor" size={16} /></span>
      <span class="txt">
        <b>{m.name}</b>
        <small class="muted">{m.width}×{m.height} · {m.hz} Hz</small>
      </span>
      <span class="badges">
        {#if m.virtual}<span class="badge accent">{tr("virtualBadge")}</span>{/if}
        {#if m.primary}<span class="badge">{tr("primaryBadge")}</span>{/if}
      </span>
    </button>
  {:else}
    <p class="hint">{tr("noMonitors")}</p>
  {/each}
</div>

<style>
  .list {
    display: flex;
    flex-direction: column;
    gap: 7px;
    min-width: 0;
  }
  .opt {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 12px;
    border-radius: 12px;
    text-align: left;
    background: transparent;
    box-shadow: var(--inset-sm);
    min-width: 0;
  }
  .opt.on {
    background: var(--bg);
    box-shadow: var(--raised-sm);
  }
  /* on glass: tinted with the accent instead of raised */
  :global(:root[data-style="glass"]) .opt.on {
    box-shadow:
      inset 0 0 0 1px color-mix(in srgb, var(--accent) 50%, transparent),
      inset 0 0 0 999px color-mix(in srgb, var(--accent) 12%, transparent);
  }
  .opt:hover:not(.on) {
    background: color-mix(in srgb, var(--text) 4%, transparent);
  }
  .radio {
    width: 16px;
    height: 16px;
    border-radius: 50%;
    box-shadow: var(--inset-sm);
    display: grid;
    place-items: center;
    flex: none;
  }
  .radio i {
    width: 8px;
    height: 8px;
    border-radius: 50%;
  }
  .on .radio i {
    background: var(--accent);
    box-shadow: 0 0 6px color-mix(in srgb, var(--accent) 60%, transparent);
  }
  .ico {
    color: var(--muted);
    display: grid;
    flex: none;
  }
  .txt {
    display: flex;
    flex-direction: column;
    min-width: 0;
    flex: 1;
  }
  .txt b {
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .txt small {
    font-size: 11.5px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .badges {
    display: flex;
    gap: 5px;
    flex-wrap: wrap;
    justify-content: flex-end;
    flex: none;
    max-width: 50%;
  }
</style>
