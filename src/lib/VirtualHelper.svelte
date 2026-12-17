<script lang="ts">
  /**
   * Sender without a virtual display driver while "Genişlet" is chosen (or never chosen): says plainly that the
   * main screen is mirrored for now (or, with "Genişlet" chosen, that sharing waits for the driver), with
   * "Sürücüyü Kur" (the driver's official releases page; the user installs it) and "Yansıt" (mirroring on purpose:
   * the card goes). With a driver there is nothing to do: DuoScreen turns the virtual screen on for each session.
   */
  import Icon from "./Icon.svelte";
  import { tr } from "./tr";
  import { store } from "./store.svelte";
  import { call } from "./backend";

  const explicit = $derived(store.settings?.displayMode === "extend");

  async function installDriver() {
    try {
      await call("open_windows_settings", { page: "vdd" });
    } catch (e) {
      store.lastError = String(e);
    }
  }
  /** "Yansıt": mirroring chosen on purpose (Settings > Display can undo it). */
  function mirror() {
    store.update({ displayMode: "mirror" });
  }
</script>

<section class="card vd" class:off={explicit} aria-live="polite">
  <div class="head">
    <span class="ico"><Icon name={explicit ? "warning" : "monitor"} size={18} /></span>
    <h3>{tr("vdTitleNone")}</h3>
  </div>
  <p class="hint">{explicit ? tr("extendNoDriver") : tr("vdNoneText")}</p>
  <ul class="opts">
    <li>{tr("vdOptMirror")}</li>
    <li>{tr("vdOptDriver")}</li>
    <li>{tr("vdOptPlug")}</li>
  </ul>
  <div class="actions">
    <button class="btn" onclick={mirror}>{tr("modeMirror")}</button>
    <button class="btn primary" onclick={installDriver}>
      <Icon name="monitor" size={15} />
      {tr("installDriver")}
    </button>
  </div>
</section>

<style>
  .vd {
    gap: 10px;
  }
  /* "Genişlet" chosen and no driver: sharing waits for it, it must not be missed */
  .vd.off {
    box-shadow:
      var(--raised),
      inset 0 0 0 1px color-mix(in srgb, var(--warn) 55%, transparent);
  }
  .vd.off h3 {
    color: var(--warn-text);
  }
  .head {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  .ico {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    flex: none;
    border-radius: 10px;
    color: var(--warn-text);
    box-shadow: var(--raised-sm);
  }
  h3 {
    font-size: 15px;
    font-weight: 650;
    min-width: 0;
  }
  .opts {
    margin: 0;
    padding-left: 20px;
    display: flex;
    flex-direction: column;
    gap: 5px;
    font-size: 12.5px;
    line-height: 1.45;
  }
  .opts li::marker {
    color: var(--muted);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 10px;
  }
</style>
