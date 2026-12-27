<script lang="ts">
  import { frame, tipState } from "./tip.svelte";

  // centred on its element, but never over the window's edge
  let width = $state(0);
  const left = $derived.by(() => {
    const f = frame();
    const half = width / 2 + 8;
    return Math.round(Math.max(f.left + half, Math.min(tipState.x, f.right - half)));
  });
</script>

{#if tipState.show && tipState.text}
  <div class={["tip", { below: tipState.below }]} style:left="{left}px" style:top="{tipState.y}px" bind:offsetWidth={width} role="tooltip">
    {tipState.text}
  </div>
{/if}

<style>
  .tip {
    position: fixed;
    z-index: 100;
    width: max-content;
    max-width: 300px;
    padding: 6px 10px;
    border-radius: 9px;
    font-size: 12px;
    line-height: 1.35;
    background: var(--pop, var(--bg));
    color: var(--text);
    box-shadow: var(
      --pop-shadow,
      0 0 0 1px color-mix(in srgb, var(--lo) 70%, transparent),
      0 6px 18px rgba(0, 0, 0, 0.25)
    );
    animation: appear 0.12s;
    pointer-events: none;
    transform: translate(-50%, -100%);
    white-space: pre-line;
  }
  .tip.below {
    transform: translate(-50%, 0);
  }
  @keyframes appear {
    from {
      opacity: 0;
    }
  }
</style>
