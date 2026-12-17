<script lang="ts">
  /** A tiny filled area chart of the last minute (one value per second, newest on the right). */
  import { sparkPaths } from "./link";

  let {
    values,
    color = "var(--accent)",
    minMax = 1,
    label = "",
    value = "",
  }: { values: readonly number[]; color?: string; minMax?: number; label?: string; value?: string } = $props();

  const W = 120;
  const H = 30;
  const p = $derived(sparkPaths(values, W, H, minMax));
</script>

<div class="spark">
  <div class="top">
    <span class="lab">{label}</span>
    <b>{value}</b>
  </div>
  <svg viewBox="0 0 {W} {H}" preserveAspectRatio="none" aria-hidden="true">
    {#if p.line}
      <path d={p.area} fill={color} opacity="0.16" />
      <path d={p.line} fill="none" stroke={color} stroke-width="1.6" vector-effect="non-scaling-stroke" stroke-linejoin="round" />
    {:else}
      <line x1="0" y1={H - 1} x2={W} y2={H - 1} stroke="var(--lo)" stroke-width="1" vector-effect="non-scaling-stroke" />
    {/if}
  </svg>
</div>

<style>
  .spark {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .top {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 6px;
  }
  .lab {
    font-size: 11px;
    color: var(--muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  b {
    font-size: 12px;
    font-weight: 650;
    white-space: nowrap;
  }
  svg {
    width: 100%;
    height: 30px;
    display: block;
  }
</style>
