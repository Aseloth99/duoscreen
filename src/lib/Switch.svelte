<script lang="ts">
  /** An on/off setting: the label (and its hint) with the family's inset switch. Click anywhere on the row. */
  import { tip } from "./tip.svelte";

  let {
    checked,
    label,
    hint = "",
    tipText = "",
    disabled = false,
    inline = false,
    onchange,
  }: {
    checked: boolean;
    label: string;
    hint?: string;
    tipText?: string;
    disabled?: boolean;
    /** Switch first and no hint line (the editors' option rows). */
    inline?: boolean;
    onchange: (on: boolean) => void;
  } = $props();
</script>

<label class={["row", { inline, disabled }]} {@attach tip(() => tipText || undefined)}>
  {#if inline}
    <button type="button" class={["switch", { on: checked }]} role="switch" aria-checked={checked} aria-label={label} {disabled} onclick={() => onchange(!checked)}><i></i></button>
    <span class="label">{label}</span>
  {:else}
    <span class="text">
      <span class="label">{label}</span>
      {#if hint}<span class="hint">{hint}</span>{/if}
    </span>
    <button type="button" class={["switch", { on: checked }]} role="switch" aria-checked={checked} aria-label={label} {disabled} onclick={() => onchange(!checked)}><i></i></button>
  {/if}
</label>

<style>
  .row {
    display: flex;
    align-items: center;
    gap: 14px;
    min-height: 40px;
    cursor: pointer;
  }
  .row.inline {
    gap: 10px;
    min-height: 32px;
  }
  .row.disabled {
    cursor: default;
  }
  .row.disabled .label {
    opacity: 0.5;
  }
  .text {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .label {
    font-weight: 600;
    font-size: 13px;
  }
  .hint {
    font-size: 12px;
    color: var(--muted);
    line-height: 1.4;
  }
</style>
