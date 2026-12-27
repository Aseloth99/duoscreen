<script lang="ts" generics="Id extends string">
  /** The settings' frame: a side menu of pages, and beside it the open one (`children`), which scrolls. */
  import type { Snippet } from "svelte";
  import Icon from "./Icon.svelte";
  import type { Key } from "./i18n";
  import { tr } from "./tr";

  let {
    pages,
    open,
    version,
    onopen,
    children,
  }: {
    pages: readonly { id: Id; key: Key; icon: string }[];
    open: Id;
    /** The small line under the menu: "TransferTCP 2.3.0". */
    version: string;
    onopen: (id: Id) => void;
    children: Snippet;
  } = $props();
</script>

<div class="settings">
  <nav class="side" aria-label={tr("settings")}>
    {#each pages as p (p.id)}
      <button class={{ on: open === p.id }} aria-current={open === p.id ? "page" : undefined} onclick={() => onopen(p.id)}>
        <Icon name={p.icon} size={16} hued />
        <span>{tr(p.key)}</span>
      </button>
    {/each}
    <span class="grow"></span>
    <p class="ver">{version}</p>
  </nav>
  <div class="pages">{@render children()}</div>
</div>

<style>
  .settings {
    flex: 1;
    min-height: 0;
    display: flex;
    gap: 18px;
    padding: 6px 22px 0;
  }
  .side {
    flex: none;
    width: 196px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 8px;
    margin-bottom: 18px;
    border-radius: 18px;
    box-shadow: var(--inset-sm);
  }
  .side button {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 38px;
    padding: 0 12px;
    border-radius: 11px;
    background: transparent;
    color: var(--muted);
    font-weight: 600;
    text-align: left;
    transition:
      color 0.15s,
      box-shadow 0.15s;
  }
  .side button:hover:not(.on) {
    color: var(--text);
  }
  .side button.on {
    color: var(--text);
    background: var(--bg);
    box-shadow: var(--raised-sm);
  }
  .ver {
    font-size: 11.5px;
    color: var(--muted);
    padding: 6px 12px;
  }
  .grow {
    flex: 1;
  }
  .pages {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 18px;
    /* the soft shadows of the cards need room on every side of what scrolls */
    margin: -6px -16px 0 -14px;
    padding: 8px 16px 24px 14px;
  }
</style>
