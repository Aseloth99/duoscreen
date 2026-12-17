<script lang="ts">
  /**
   * Windows treats the network as "Public": its firewall blocks incoming connections there, so the receiver is not
   * found or the session cannot start. Both roles show it; the button only opens the Windows network settings.
   */
  import Icon from "./Icon.svelte";
  import { tr, trf } from "./tr";
  import { store } from "./store.svelte";
  import { call } from "./backend";
  import { publicNetwork } from "./options";

  const pub = $derived(publicNetwork(store.app?.networks ?? [], store.settings?.hiddenNetworkWarnings ?? []));

  // "Bir Daha Gösterme": this network's warning stays closed (remembered in the settings)
  function hide() {
    if (!pub || !store.settings) return;
    store.update({ hiddenNetworkWarnings: [...store.settings.hiddenNetworkWarnings, pub.name].slice(-16) });
  }

  async function open() {
    try {
      await call("open_windows_settings", { page: "network" });
    } catch (e) {
      store.lastError = String(e);
    }
  }
</script>

{#if pub}
  <div class="banner" role="alert">
    <span class="wicon"><Icon name="shield" size={18} /></span>
    <div class="txt">
      <b>{tr("netPublicTitle")}</b>
      <p>{trf("netPublicText", { name: pub.name })}</p>
    </div>
    <div class="acts">
      <button class="btn sm" onclick={open}>{tr("netOpen")}</button>
      <button class="btn sm" onclick={hide}>{tr("netHide")}</button>
    </div>
  </div>
{/if}

<style>
  .banner {
    display: flex;
    gap: 10px;
    align-items: center;
    padding: 12px 14px;
    border-radius: 16px;
    background: color-mix(in srgb, var(--warn) 16%, var(--bg));
    box-shadow:
      var(--raised-sm),
      inset 0 0 0 1px color-mix(in srgb, var(--warn) 45%, transparent);
  }
  .txt {
    flex: 1;
    min-width: 0;
  }
  .acts {
    display: flex;
    flex-direction: column;
    gap: 6px;
    flex: none;
  }
  .banner b {
    color: var(--warn-text);
  }
  .banner p {
    font-size: 12px;
    margin-top: 2px;
    line-height: 1.4;
  }
  .wicon {
    color: var(--warn-text);
    display: grid;
    flex: none;
  }
  .btn {
    flex: none;
  }
</style>
