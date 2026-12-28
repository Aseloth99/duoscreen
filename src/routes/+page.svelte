<script lang="ts">
  import { onMount } from "svelte";
  import "../app.css";
  import "../glass.css";
  import TitleBar from "#lib/TitleBar.svelte";
  import Wizard from "#lib/Wizard.svelte";
  import SenderView from "#lib/SenderView.svelte";
  import ReceiverView from "#lib/ReceiverView.svelte";
  import SettingsView from "#lib/SettingsView.svelte";
  import PairingDialog from "#lib/PairingDialog.svelte";
  import Tooltip from "#lib/Tooltip.svelte";
  import { store, SECTIONS, type Section } from "#lib/store.svelte.ts";
  import { onOpenSettings } from "#lib/backend.ts";
  import { update, type CheckResult } from "#lib/update.svelte.ts";
  import { tr } from "#lib/tr.ts";
  import { applyLook } from "#lib/prefs.ts";
  import { calm } from "#lib/calm.ts";
  import { mouseBack, noBrowserMenu } from "#lib/pagekeys.ts";

  onMount(() => {
    calm();
    noBrowserMenu();
    mouseBack();
    // Dev only (vite + mock, for screenshots): open a view / section straight from the URL.
    if (import.meta.env.DEV && !("__TAURI_INTERNALS__" in window)) {
      const q = new URLSearchParams(window.location.search);
      if (q.get("view") === "settings") store.view = "settings";
      if (q.get("wizard")) store.wizard = true;
      const sec = q.get("section");
      if (sec && (SECTIONS as readonly string[]).includes(sec)) store.section = sec as Section;
      const check = q.get("check");
      if (check === "upToDate" || check === "failed" || check === "dev") update.check = check as CheckResult;
      if (q.get("audit")) setTimeout(() => import("#lib/devaudit.ts").then((m) => m.runAudit()), 1200);
    }
    void store.init();
    // The update on offer and how it is going; the tray's "Güncelle · vX" opens Settings > Updates.
    void update.start(() => {
      if (store.app?.firstRun) return;
      store.view = "settings";
      store.section = "update";
    });
    void onOpenSettings(() => {
      if (store.app?.firstRun) return;
      store.wizard = false;
      store.view = "settings";
    });
    measure();
  });

  $effect(() => {
    applyLook(document.documentElement, store.theme, store.design, store.accent);
    document.documentElement.lang = store.lang;
  });

  /** Maximized (or as tall as the screen): the window's rounded corners and shadow go. */
  let docked = $state(false);
  function measure() {
    docked = window.innerHeight >= window.screen.availHeight - 2;
  }

  async function leaveSettings() {
    await store.flush();
    store.view = "main";
  }
  const app = $derived(store.app);
  const settingsOpen = $derived(store.view === "settings" && !!app && !app.firstRun && !store.wizard);
  // the first run opens the setup wizard; it stays open after the role is picked until it is finished or skipped
  $effect(() => {
    if (app?.firstRun) store.wizard = true;
  });
</script>

<svelte:window onresize={measure} />

<div class={["shell", "main-window", { docked }]}>
  {#if settingsOpen}
    <TitleBar title={tr("settings")} onBack={leaveSettings} />
  {:else}
    <TitleBar />
  {/if}
  <main class={{ paged: settingsOpen }}>
    {#if !app || !store.settings}
      <div class="loading"><span class="spin big"></span></div>
    {:else if app.firstRun || store.wizard}
      <Wizard />
    {:else if settingsOpen}
      <SettingsView />
    {:else if app.settings.role === "receiver"}
      <ReceiverView />
    {:else}
      <SenderView />
    {/if}
    {#if store.lastError}
      <p class="cmd-err hint tone-bad">{store.lastError}</p>
    {/if}
  </main>
</div>
{#if app}
  <PairingDialog />
{/if}
<Tooltip />

<style>
  /* A transparent window: the page draws the rounded corners and the shadow itself (Windows 10 has neither for a
     frameless window). The margin is where the window is resized, like the invisible border of a normal window. */
  :global(html),
  :global(body) {
    background: transparent !important;
  }
  .shell {
    position: relative;
    margin: var(--win-margin);
    height: calc(100vh - 2 * var(--win-margin));
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--bg);
    border-radius: var(--win-radius);
    box-shadow:
      inset 0 0 0 1px color-mix(in srgb, var(--lo) 70%, transparent),
      var(--win-shadow);
  }
  main {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    container: main / inline-size;
    /* room for the cards' shadows so they are not clipped by the scroll area */
    padding: 8px 20px 24px;
  }
  /* the settings scroll beside their menu */
  main.paged {
    display: flex;
    flex-direction: column;
    overflow: hidden;
    padding: 0;
  }
  .loading {
    display: grid;
    place-items: center;
    height: 60%;
  }
  .spin.big {
    width: 24px;
    height: 24px;
    border-width: 3px;
  }
  .cmd-err {
    margin-top: 14px;
    text-align: center;
  }
</style>
