<script lang="ts">
  /**
   * First run: no role yet. Two big cards, one per role; the choice can be changed later in Settings. In the setup
   * wizard after Geri, `selected` marks the role already chosen and `onpicked` moves the wizard on (also when the
   * same card is pressed again: nothing changes then, the wizard just goes on).
   */
  import Icon from "./Icon.svelte";
  import { tr } from "./tr";
  import { store } from "./store.svelte";
  import type { Role } from "./api";

  let { selected = "none", onpicked = null }: { selected?: Role; onpicked?: (() => void) | null } = $props();

  let busy = $state(false);
  async function pick(role: "sender" | "receiver") {
    busy = true;
    await store.run("set_role", { role });
    busy = false;
    onpicked?.();
  }
</script>

<section class="welcome">
  <div class="head">
    <h2>{tr("welcomeTitle")}</h2>
    <p class="hint">{tr("welcomeSub")}</p>
  </div>
  <div class="roles">
    <button class="role card" class:on={selected === "sender"} aria-pressed={selected === "sender"} disabled={busy} onclick={() => pick("sender")}>
      <span class="pic"><Icon name="share" size={34} /></span>
      <span class="name">{tr("roleSender")}</span>
      <span class="hint">{tr("roleSenderDesc")}</span>
    </button>
    <button class="role card" class:on={selected === "receiver"} aria-pressed={selected === "receiver"} disabled={busy} onclick={() => pick("receiver")}>
      <span class="pic second"><Icon name="extra" size={34} /></span>
      <span class="name">{tr("roleReceiver")}</span>
      <span class="hint">{tr("roleReceiverDesc")}</span>
    </button>
  </div>
  <p class="hint foot"><Icon name="info" size={14} /> {tr("welcomeHint")}</p>
</section>

<style>
  .welcome {
    display: flex;
    flex-direction: column;
    gap: 22px;
    padding: 18px 6px 8px;
    /* inside the wizard's flex column, auto side margins alone shrink this to its content and the
       two role cards then wrap into one tall column that needs scrolling: take the full width */
    width: 100%;
    box-sizing: border-box;
    max-width: 680px;
    margin: 0 auto;
  }
  .head {
    text-align: center;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  h2 {
    font-size: 20px;
    font-weight: 650;
  }
  .roles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
    gap: 20px;
  }
  .role {
    align-items: center;
    text-align: center;
    padding: 24px 20px 22px;
    gap: 10px;
    cursor: pointer;
    transition:
      box-shadow 0.15s,
      transform 0.15s;
  }
  .role:hover:not(:disabled) {
    transform: translateY(-1px);
  }
  .role:hover:not(:disabled) .name {
    color: var(--accent-text);
  }
  /* the role already chosen (the wizard after Geri) */
  .role.on {
    box-shadow:
      var(--raised),
      inset 0 0 0 2px var(--accent);
  }
  .role.on .name {
    color: var(--accent-text);
  }
  .role:active:not(:disabled) {
    box-shadow: var(--inset);
  }
  .role:disabled {
    opacity: 0.6;
    cursor: default;
  }
  .pic {
    width: 72px;
    height: 72px;
    border-radius: 22px;
    display: grid;
    place-items: center;
    color: var(--accent-2);
    box-shadow: var(--inset);
    margin-bottom: 4px;
  }
  .pic.second {
    color: var(--accent);
  }
  .name {
    font-size: 15px;
    font-weight: 650;
    transition: color 0.15s;
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    text-align: center;
  }
</style>
