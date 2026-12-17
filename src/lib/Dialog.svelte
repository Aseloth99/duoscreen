<script lang="ts">
  /** The family's own dialog (never a native message box): a themed card over a dimmed page; Esc closes it. */
  import type { Snippet } from "svelte";
  import Icon from "./Icon.svelte";
  import { tr } from "./tr";

  let {
    title,
    icon = "",
    onClose,
    children,
    actions,
    wide = false,
    backdropCloses = true,
  }: {
    title: string;
    icon?: string;
    onClose: () => void;
    children: Snippet;
    actions?: Snippet;
    wide?: boolean;
    /** A stray click beside the dialog closes it; off for dialogs whose "close" is a decision (pairing). */
    backdropCloses?: boolean;
  } = $props();

  function key(e: KeyboardEvent) {
    if (e.key === "Escape") onClose();
  }
</script>

<svelte:window onkeydown={key} />

<div class="backdrop" role="presentation" onmousedown={(e) => backdropCloses && e.target === e.currentTarget && onClose()}>
  <div class="dialog card" class:wide role="dialog" aria-modal="true" aria-label={title}>
    <div class="dhead">
      {#if icon}<span class="dicon"><Icon name={icon} size={18} /></span>{/if}
      <h3>{title}</h3>
      <button class="win-x" aria-label={tr("close")} onclick={onClose}><Icon name="x" size={15} /></button>
    </div>
    <div class="dbody">{@render children()}</div>
    {#if actions}<div class="dactions">{@render actions()}</div>{/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: grid;
    place-items: center;
    padding: 20px;
    background: color-mix(in srgb, var(--lo) 55%, transparent);
    backdrop-filter: blur(1.5px);
  }
  .dialog {
    width: min(420px, 100%);
    max-height: calc(100vh - 40px);
    overflow: auto;
    padding: 18px 20px;
    gap: 14px;
    box-shadow:
      0 0 0 1px color-mix(in srgb, var(--lo) 60%, transparent),
      0 14px 40px rgba(0, 0, 0, 0.3);
  }
  .dialog.wide {
    width: min(480px, 100%);
  }
  .dhead {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .dicon {
    color: var(--accent-text);
    display: grid;
  }
  h3 {
    flex: 1;
    font-size: 15px;
    font-weight: 650;
    min-width: 0;
  }
  .win-x {
    width: 28px;
    height: 28px;
    border-radius: 8px;
    display: grid;
    place-items: center;
    background: transparent;
    color: var(--muted);
  }
  .win-x:hover {
    color: var(--text);
    background: color-mix(in srgb, var(--text) 8%, transparent);
  }
  .dbody {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .dactions {
    display: flex;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: 10px;
  }
</style>
