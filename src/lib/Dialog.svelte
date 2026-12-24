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
    size = "",
    backdropCloses = true,
  }: {
    title: string;
    icon?: string;
    /** Without it the dialog has no × and Esc does nothing: only its buttons end it (a question). */
    onClose?: () => void;
    children: Snippet;
    actions?: Snippet;
    /** "wide" for lists, "big" for pictures. */
    size?: "" | "wide" | "big";
    /** A stray click beside the dialog closes it; off for dialogs whose "close" is a decision (a welcome). */
    backdropCloses?: boolean;
  } = $props();

  let box = $state<HTMLElement>();
  function key(e: KeyboardEvent) {
    if (e.key === "Escape") {
      // an open list in the dialog closes first (it hears the key after this)
      if (box?.querySelector("[aria-haspopup][aria-expanded='true']")) return;
      e.stopPropagation();
      onClose?.();
    } else if (e.key === "Tab" && box) {
      // the keyboard stays in the dialog
      const all = [...box.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled), textarea, [tabindex='0']")].filter((x) => x.offsetParent);
      const [first, last] = [all[0], all[all.length - 1]];
      if (first && (!box.contains(document.activeElement) || document.activeElement === (e.shiftKey ? first : last))) {
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
      }
    }
  }
</script>

<svelte:window onkeydowncapture={key} />

<div class="backdrop" role="presentation" onmousedown={(e) => backdropCloses && e.target === e.currentTarget && onClose?.()}>
  <div class={["dialog card", size]} bind:this={box} role="dialog" aria-modal="true" aria-label={title}>
    <div class="dhead">
      {#if icon}<span class="dicon"><Icon name={icon} size={18} /></span>{/if}
      <h3>{title}</h3>
      {#if onClose}<button class="win-x" aria-label={tr("close")} onclick={onClose}><Icon name="x" size={15} /></button>{/if}
    </div>
    <div class="dbody">{@render children()}</div>
    {#if actions}<div class="dactions">{@render actions()}</div>{/if}
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: var(--win-margin, 0); /* the visible window, not its transparent frame */
    border-radius: var(--win-radius, 0);
    z-index: 50;
    display: grid;
    place-items: center;
    padding: 20px;
    background: var(--scrim, color-mix(in srgb, var(--lo) 55%, transparent)); /* (blurred by app.css, where the page can be) */
    animation: appear 0.14s;
  }
  .dialog {
    width: min(420px, 100%);
    max-height: calc(100vh - 40px);
    overflow: auto;
    padding: 18px 20px;
    gap: 14px;
    background: var(--pop, var(--bg));
    box-shadow: var(
      --pop-shadow,
      0 0 0 1px color-mix(in srgb, var(--lo) 60%, transparent),
      0 14px 40px rgba(0, 0, 0, 0.3)
    );
    animation: rise 0.2s cubic-bezier(0.2, 0.9, 0.3, 1);
  }
  .dialog.wide {
    width: min(480px, 100%);
  }
  .dialog.big {
    width: min(780px, 100%);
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
  @keyframes appear {
    from {
      opacity: 0;
    }
  }
  @keyframes rise {
    from {
      opacity: 0;
      transform: translateY(6px) scale(0.985);
    }
  }
</style>
