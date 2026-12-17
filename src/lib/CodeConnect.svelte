<script lang="ts">
  /** "Kodla Bağlan": for networks where the two computers do not see each other (school, dorm, café). One shows a
   * 9-digit code (10 minutes), the other types it; they find each other through a public relay that only carries
   * their encrypted address lists, then connect directly. Pairing (the 6-digit code) still confirms who is who. */
  import Icon from "./Icon.svelte";
  import { codeDigits, codeTimeLeft, groupCode } from "./format";
  import { tr, trf, tx } from "./tr";
  import { store } from "./store.svelte";

  const app = $derived(store.app!);
  const c = $derived(app.code);
  let typed = $state("");
  let showDetail = $state(false);
  let busy = $state(false);
  const digits = $derived(codeDigits(typed));
  const shown = $derived(c.active && c.mine && c.code !== "");
  const failed = $derived(c.stage === "failed" && c.hint !== "");
  const expired = $derived(c.stage === "expired");
  /** Attempts go on: a stage line with a pulsing dot (green once connected). */
  const working = $derived(c.active && c.stage !== "");

  const stageText = $derived.by(() => {
    switch (c.stage) {
      case "starting":
        return tr("codeStageStarting");
      case "published":
        return c.peerName ? tr("codeStageWaitingAgain") : c.mine ? tr("codeStagePublished") : tr("codeStageSearching");
      case "found":
        return trf("codeStageFound", { name: c.peerName });
      case "trying":
        return tr("codeStageTrying");
      case "connected":
        return trf("codeStageConnected", { name: c.peerName });
      default:
        return "";
    }
  });

  async function act(cmd: "code_new" | "code_join" | "code_cancel", args?: Record<string, unknown>) {
    busy = true;
    showDetail = false;
    await store.run(cmd, args);
    busy = false;
  }
  function onInput(e: Event) {
    const el = e.currentTarget as HTMLInputElement;
    typed = groupCode(el.value);
    el.value = typed;
  }
  function join() {
    if (digits) void act("code_join", { code: digits });
  }
</script>

<section class="card code">
  <span class="card-title"><Icon name="globe" size={15} /> {tr("codeTitle")}</span>
  <p class="hint">{tr("codeWhen")}</p>

  {#if shown}
    <div class="shown well">
      <span class="digits" aria-live="polite">{c.code}</span>
      {#if c.expiresAt > 0}
        <span class="left hint"><Icon name="clock" size={12} /> {trf("codeExpiresIn", { time: codeTimeLeft(c.expiresAt, store.now) })}</span>
      {/if}
    </div>
    <p class="hint">{tr("codeHowShow")}</p>
  {/if}

  {#if working && stageText && !failed}
    <div class="stage">
      <span class="dot" class:dot-ok={c.stage === "connected"} class:pulse={c.stage !== "connected"}></span>
      <span>{stageText}</span>
    </div>
  {/if}

  {#if failed || expired}
    <div class="fail well" role="alert">
      <span class="tone-warn"><Icon name="warning" size={16} /></span>
      <div class="ftext">
        <b>{tr(expired ? "codeExpiredTitle" : "codeFailedTitle")}</b>
        <span>{expired ? tr("codeExpiredText") : tx(c.hint)}</span>
        {#if c.detail && !expired}
          <button class="link-btn" onclick={() => (showDetail = !showDetail)}>
            {tr("errDetail")}
            <Icon name={showDetail ? "up" : "down"} size={12} />
          </button>
          {#if showDetail}<code>{c.detail}</code>{/if}
        {/if}
      </div>
    </div>
  {/if}

  {#if c.active}
    {#if c.stage !== "connected"}<p class="hint">{tr("codeFirstPairing")}</p>{/if}
    <div class="row">
      {#if c.mine}
        <button class="btn sm" onclick={() => act("code_new")} disabled={busy}>
          <Icon name="update" size={13} />
          {tr("codeNew")}
        </button>
      {/if}
      <button class="btn sm" onclick={() => act("code_cancel")} disabled={busy}>
        <Icon name="x" size={13} />
        {tr("codeCancel")}
      </button>
    </div>
  {:else}
    <div class="row">
      <button class="btn sm primary" onclick={() => act("code_new")} disabled={busy}>
        <Icon name="key" size={13} />
        {tr(expired && c.mine ? "codeNew" : "codeShow")}
      </button>
      <span class="hint or">{tr("codeOr")}</span>
    </div>
    <label class="join">
      <span class="lab">{tr("codeInputLabel")}</span>
      <span class="inrow">
        <input
          class="field digits-in"
          class:bad={typed.replace(/\D/g, "").length === 9 && !digits}
          inputmode="numeric"
          autocomplete="off"
          spellcheck="false"
          maxlength="11"
          placeholder={tr("codePlaceholder")}
          value={typed}
          oninput={onInput}
          onkeydown={(e) => e.key === "Enter" && join()}
        />
        <button class="btn sm" onclick={join} disabled={busy || !digits}>
          <Icon name="link" size={13} />
          {tr(failed && !c.mine ? "codeRetry" : "codeConnect")}
        </button>
      </span>
    </label>
  {/if}

  <p class="privacy hint">
    <Icon name="shield" size={12} />
    <span>{tr("codePrivacy")}</span>
  </p>
</section>

<style>
  .code {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .shown {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    padding: 14px 12px;
  }
  .digits {
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 28px;
    font-weight: 700;
    letter-spacing: 0.08em;
    color: var(--accent-text);
    user-select: text;
    font-variant-numeric: tabular-nums;
  }
  .left {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-variant-numeric: tabular-nums;
  }
  .stage {
    display: flex;
    align-items: center;
    gap: 8px;
    font-weight: 600;
    font-size: 13px;
  }
  .dot {
    width: 9px;
    height: 9px;
    border-radius: 50%;
    flex: none;
    background: var(--accent);
    box-shadow: 0 0 7px var(--accent);
  }
  .dot-ok {
    background: var(--ok);
    box-shadow: 0 0 7px var(--ok);
  }
  .pulse {
    animation: pulse 1.4s ease-in-out infinite;
  }
  @keyframes pulse {
    50% {
      opacity: 0.35;
    }
  }
  .fail {
    display: flex;
    gap: 10px;
    align-items: flex-start;
  }
  .ftext {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    font-size: 12.5px;
    line-height: 1.4;
  }
  .ftext b {
    color: var(--warn-text);
  }
  .link-btn {
    align-self: flex-start;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    background: none;
    padding: 0;
    font-size: 12px;
    color: var(--accent-text);
  }
  code {
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 11px;
    color: var(--muted);
    overflow-wrap: anywhere;
    user-select: text;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .or {
    margin-left: 2px;
  }
  .join {
    display: flex;
    flex-direction: column;
    gap: 5px;
  }
  .lab {
    font-size: 12px;
    color: var(--muted);
  }
  .inrow {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .digits-in {
    flex: 1;
    max-width: 200px;
    font-family: "Cascadia Mono", Consolas, monospace;
    font-size: 15px;
    letter-spacing: 0.06em;
    font-variant-numeric: tabular-nums;
  }
  .privacy {
    display: flex;
    gap: 6px;
    align-items: flex-start;
    font-size: 11.5px;
  }
  .privacy :global(svg) {
    flex: none;
    margin-top: 2px;
  }
</style>
