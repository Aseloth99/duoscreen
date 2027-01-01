<script lang="ts">
  /**
   * "Ekranın Yeri": a small map of the desk. This computer stands in the middle, the other one on one of its four sides;
   * a click on another side puts it there at once, and it comes back there the next time.
   */
  import Icon from "./Icon.svelte";
  import type { Key } from "./i18n";
  import type { ExtendSide } from "./api";
  import { tr } from "./tr";
  import { tip } from "./tip.svelte";
  import { store } from "./store.svelte";

  const SIDES: { id: ExtendSide; label: Key }[] = [
    { id: "left", label: "placeLeft" },
    { id: "right", label: "placeRight" },
    { id: "above", label: "placeAbove" },
    { id: "below", label: "placeBelow" },
  ];
  const now = $derived(store.app?.extend?.side ?? "right");
  /** The side just clicked: shown at once, Windows takes a moment to rearrange the screens. */
  let going = $state<ExtendSide | "">("");
  const shown = $derived(going || now);
  let buttons = $state<Partial<Record<ExtendSide, HTMLButtonElement>>>({});

  async function go(side: ExtendSide) {
    if (going || side === now) return;
    going = side;
    await store.run("set_extend_side", { side });
    going = "";
  }
  /** The arrow keys go where they point, like the map. */
  function key(e: KeyboardEvent) {
    const side = ({ ArrowLeft: "left", ArrowRight: "right", ArrowUp: "above", ArrowDown: "below" } as Record<string, ExtendSide>)[e.key];
    if (!side) return;
    e.preventDefault();
    buttons[side]?.focus();
    go(side);
  }
</script>

<div class="map" role="radiogroup" aria-label={tr("placeTitle")} tabindex="-1" onkeydown={key}>
  <span class="me" {@attach tip(() => tr("placeMe"))}><Icon name="monitor" size={20} /></span>
  {#each SIDES as s (s.id)}
    <button
      bind:this={buttons[s.id]}
      class="spot {s.id}"
      class:on={shown === s.id}
      role="radio"
      aria-checked={shown === s.id}
      aria-label={tr(s.label)}
      tabindex={shown === s.id ? 0 : -1}
      onclick={() => go(s.id)}
      {@attach tip(() => tr(s.label))}><Icon name="laptop" size={17} /></button
    >
  {/each}
</div>

<style>
  .map {
    flex: none;
    display: grid;
    grid-template-columns: repeat(3, auto);
    gap: 5px;
    padding: 7px;
    border-radius: 14px;
    box-shadow: var(--inset-sm);
    outline: none;
  }
  .me,
  .spot {
    display: grid;
    place-items: center;
    width: 44px;
    height: 30px;
    border-radius: 8px;
  }
  .me {
    grid-area: 2 / 2;
    color: var(--text);
    box-shadow: var(--raised-sm);
  }
  .left {
    grid-area: 2 / 1;
  }
  .right {
    grid-area: 2 / 3;
  }
  .above {
    grid-area: 1 / 2;
  }
  .below {
    grid-area: 3 / 2;
  }
  .spot {
    padding: 0;
    color: var(--muted);
    background: transparent;
    border: 1px dashed color-mix(in srgb, var(--muted) 45%, transparent);
    transition:
      color 0.15s,
      background-color 0.15s,
      border-color 0.15s;
  }
  /* The laptop is drawn only where it stands, and faintly where the pointer would put it. */
  .spot :global(svg) {
    opacity: 0;
    transition: opacity 0.15s;
  }
  .spot:hover:not(.on),
  .spot:focus-visible:not(.on) {
    border-color: var(--accent-text);
  }
  .spot:hover:not(.on) :global(svg),
  .spot:focus-visible:not(.on) :global(svg) {
    opacity: 0.55;
  }
  .spot.on {
    color: var(--accent-text);
    background: color-mix(in srgb, var(--accent) 16%, transparent);
    border: 1px solid color-mix(in srgb, var(--accent) 55%, transparent);
    cursor: default;
  }
  .spot.on :global(svg) {
    opacity: 1;
  }
</style>
