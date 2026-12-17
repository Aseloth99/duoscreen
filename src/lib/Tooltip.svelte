<script lang="ts">
  import { tipState } from "./tip.svelte";
</script>

{#if tipState.show && tipState.text}
  <div class="tip" class:below={tipState.below} style:left="{tipState.x}px" style:top="{tipState.y}px" role="tooltip">
    {tipState.text}
  </div>
{/if}

<style>
  .tip {
    position: fixed;
    z-index: 100;
    max-width: 300px;
    padding: 6px 10px;
    border-radius: 9px;
    font-size: 12px;
    line-height: 1.35;
    background: var(--bg);
    color: var(--text);
    box-shadow:
      0 0 0 1px color-mix(in srgb, var(--lo) 70%, transparent),
      0 6px 18px rgba(0, 0, 0, 0.25);
    pointer-events: none;
    transform: translate(-50%, -100%);
    white-space: pre-line;
  }
  .tip.below {
    transform: translate(-50%, 0);
  }
</style>
