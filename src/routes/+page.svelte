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
  import { update, type CheckResult } from "#lib/update.svelte.ts";
  import { tr } from "#lib/tr.ts";
  import { applyStyle } from "#lib/prefs.ts";
  import { calm } from "#lib/calm.ts";

  onMount(() => {
    calm();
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
  });

  $effect(() => {
    document.documentElement.dataset.theme = store.theme;
    document.documentElement.lang = store.lang;
  });
  // Neumorfik or Cam: the attribute glass.css keys on (Neumorfik has none). Every theme works with both.
  $effect(() => {
    applyStyle(document.documentElement, store.style);
  });

  async function leaveSettings() {
    await store.flush();
    store.view = "main";
  }
  const app = $derived(store.app);
  // the first run opens the setup wizard; it stays open after the role is picked until it is finished or skipped
  $effect(() => {
    if (app?.firstRun) store.wizard = true;
  });
</script>

<div class="shell">
  {#if store.view === "settings" && app && !app.firstRun && !store.wizard}
    <TitleBar title={tr("settings")} onBack={leaveSettings} />
  {:else}
    <TitleBar />
  {/if}
  <main>
    {#if !app || !store.settings}
      <div class="loading"><span class="spin"></span></div>
    {:else if app.firstRun || store.wizard}
      <Wizard />
    {:else if store.view === "settings"}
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
  .shell {
    height: 100vh;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--bg);
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--lo) 70%, transparent);
  }
  main {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    container: main / inline-size;
    /* room for the cards' shadows so they are not clipped by the scroll area */
    padding: 8px 20px 24px;
  }
  .loading {
    display: grid;
    place-items: center;
    height: 60%;
  }
  .spin {
    width: 22px;
    height: 22px;
    border-radius: 50%;
    border: 3px solid color-mix(in srgb, var(--accent) 25%, transparent);
    border-top-color: var(--accent);
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .cmd-err {
    margin-top: 14px;
    text-align: center;
  }
</style>
