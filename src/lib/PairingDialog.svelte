<script lang="ts">
  /**
   * Pairing: both PCs show the same 6-digit code (derived from the key exchange); the user confirms on both. A code
   * that differs means someone is in between, so "Cancel" is the safe answer. After it closes, the result stays for
   * a few seconds (or until closed).
   */
  import Dialog from "./Dialog.svelte";
  import Icon from "./Icon.svelte";
  import type { Key } from "./i18n";
  import { pairCode, secondsLeft } from "./format";
  import { tr, trf } from "./tr";
  import { store } from "./store.svelte";

  const p = $derived(store.app!.pairing);
  const left = $derived(secondsLeft(p.expiresAt, store.now));
  let dismissed = $state("");
  let sending = $state(false);

  const RESULT_KEY: Record<string, Key> = {
    done: "resultDone",
    rejected: "resultRejected",
    timeout: "resultTimeout",
    mismatch: "resultMismatch",
  };
  /** A finished pairing is shown once per (peer, result, deadline). */
  const resultId = $derived(`${p.peerId}|${p.result}|${p.expiresAt}`);
  const showResult = $derived(!p.active && !!p.result && dismissed !== resultId);

  $effect(() => {
    if (!showResult) return;
    const id = resultId;
    const timer = setTimeout(() => (dismissed = id), 6000);
    return () => clearTimeout(timer);
  });

  async function answer(accept: boolean) {
    sending = true;
    await store.run("confirm_pairing", { accept });
    sending = false;
  }
</script>

{#if p.active}
  <Dialog title={tr("pairingTitle")} icon="shield" backdropCloses={false} onClose={() => answer(false)}>
    <p class="who">{p.incoming ? trf("pairingIncoming", { name: p.peerName }) : trf("pairingWith", { name: p.peerName })}</p>
    <div class="code well" aria-label={pairCode(p.code)}>{pairCode(p.code)}</div>
    <p class="q">{tr("codeQuestion")}</p>
    {#if p.localConfirmed}
      <p class="wait hint"><span class="spin"></span>{tr("waitingOther")}</p>
    {/if}
    {#snippet actions()}
      <span class="left hint">{p.expiresAt > 0 ? trf("closesIn", { s: left }) : ""}</span>
      <button class="btn" onclick={() => answer(false)} disabled={sending}>{tr("cancel")}</button>
      <button class="btn primary" onclick={() => answer(true)} disabled={sending || p.localConfirmed}>
        <Icon name="check" size={15} />
        {tr("codesMatch")}
      </button>
    {/snippet}
  </Dialog>
{:else if showResult}
  <Dialog title={tr("pairingTitle")} icon={p.result === "done" ? "check" : "warning"} onClose={() => (dismissed = resultId)}>
    <p class:tone-ok={p.result === "done"} class:tone-warn={p.result !== "done"} class="res">{tr(RESULT_KEY[p.result] ?? "resultTimeout")}</p>
    {#snippet actions()}
      <button class="btn" onclick={() => (dismissed = resultId)}>{tr("close")}</button>
    {/snippet}
  </Dialog>
{/if}

<style>
  .who {
    font-weight: 600;
  }
  .code {
    text-align: center;
    font-size: 40px;
    font-weight: 700;
    letter-spacing: 0.08em;
    font-variant-numeric: tabular-nums;
    padding: 14px 10px;
    color: var(--accent-text);
    font-family: "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif;
  }
  .q {
    text-align: center;
    font-weight: 600;
  }
  .wait {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
  }
  .spin {
    width: 13px;
    height: 13px;
    border-radius: 50%;
    border: 2px solid color-mix(in srgb, var(--accent) 30%, transparent);
    border-top-color: var(--accent);
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .left {
    margin-right: auto;
    align-self: center;
    font-variant-numeric: tabular-nums;
  }
  .res {
    font-weight: 600;
  }
</style>
