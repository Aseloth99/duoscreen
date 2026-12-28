<script lang="ts">
  import { frame, tipState } from "./tip.svelte";
  import { tipText, tipTop } from "./tiptext";

  // centred on its element, but never over the window's edge
  let width = $state(0);
  let height = $state(0);
  const at = $derived.by(() => {
    const f = frame();
    const half = width / 2 + 8;
    const left = Math.max(f.left + half, Math.min(tipState.x, f.right - half)) - width / 2;
    return { left: Math.round(left), top: Math.round(tipTop(tipState, height, { top: f.top + 8, bottom: f.bottom - 8 }, 6)) };
  });
</script>

{#if tipState.show && tipState.text}
  <div class="tip" style:left="{at.left}px" style:top="{at.top}px" bind:offsetWidth={width} bind:offsetHeight={height} role="tooltip">
    {tipText(tipState.text)}
  </div>
{/if}

<style>
  .tip {
    position: fixed;
    z-index: 100;
    width: max-content;
    max-width: min(300px, calc(100vw - 32px));
    max-height: calc(100vh - 32px);
    overflow: hidden;
    box-sizing: border-box;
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
    white-space: pre-line;
    overflow-wrap: anywhere;
  }
  @keyframes appear {
    from {
      opacity: 0;
    }
  }
</style>
