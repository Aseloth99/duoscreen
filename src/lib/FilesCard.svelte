<script lang="ts">
  /**
   * "Dosya Aktarımı": the window is a drop target (Rust gets the dropped files from Windows and sends them; this card
   * only lights up while files are held over the window), plus "Dosya Seç…" / "Klasör Seç…" for the same, the
   * transfer on its way with "İptal", and how the last one ended with "Klasörü Aç" for files that came in.
   */
  import { onMount } from "svelte";
  import Icon from "./Icon.svelte";
  import { onDragOver } from "./backend";
  import { outcomeDetail, outcomeTitle, progressDetail, progressPct, progressTitle, sendBlock } from "./files";
  import { tr } from "./tr";
  import { store } from "./store.svelte";

  const app = $derived(store.app!);
  const f = $derived(app.files);
  const block = $derived(sendBlock(app));
  const receiver = $derived(app.settings.role === "receiver");
  let over = $state(false);

  onMount(() => {
    const off = onDragOver((v) => (over = v));
    return () => void off.then((fn) => fn());
  });
</script>

<section class="card files">
  <span class="card-title"><Icon name="send" size={15} /> {tr("filesTitle")}</span>

  {#if f.active}
    {@const a = f.active}
    <div class="run">
      <div class="line">
        <span class="ico" class:in={a.incoming}><Icon name={a.incoming ? "download" : "send"} size={16} /></span>
        <b class="name">{progressTitle(a, store.lang)}</b>
      </div>
      <div class="bar well" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={progressPct(a)}>
        <i class:busy={a.preparing} style:width="{a.preparing ? 100 : Math.max(3, progressPct(a))}%"></i>
      </div>
      <div class="line">
        <span class="hint nums">{progressDetail(a, store.lang)}</span>
        <button class="btn sm" onclick={() => store.run("cancel_transfer")}>
          <Icon name="x" size={13} />
          {tr("filesCancel")}
        </button>
      </div>
    </div>
  {:else}
    <div class="drop well" class:over class:off={block !== ""}>
      <span class="big"><Icon name="file" size={26} /></span>
      <b>{tr("filesDrop")}</b>
      <span class="hint">{block ? tr(block) : tr("filesDropHint")}</span>
    </div>
    <div class="actions">
      <button class="btn sm" disabled={block !== ""} onclick={() => store.run("pick_files", { folders: false })}>
        <Icon name="file" size={14} />
        {tr("filesPick")}
      </button>
      <button class="btn sm" disabled={block !== ""} onclick={() => store.run("pick_files", { folders: true })}>
        <Icon name="folder" size={14} />
        {tr("filesPickFolder")}
      </button>
      <button class="btn sm" onclick={() => store.run("open_received_folder")}>
        <Icon name="folder" size={14} />
        {tr("filesOpenFolder")}
      </button>
    </div>
  {/if}

  {#if f.last && !f.active}
    {@const o = f.last}
    <div class="last" class:bad={!o.ok}>
      <span class="ico" class:in={o.incoming}><Icon name={o.ok ? "check" : "warning"} size={15} /></span>
      <div class="txt">
        <b class:tone-bad={!o.ok}>{outcomeTitle(o, store.lang)}</b>
        <span class="hint">{outcomeDetail(o, f.folder, store.lang)}</span>
      </div>
    </div>
  {/if}
  {#if receiver && !f.active}
    <p class="hint">{tr("filesDropHintReceiver")}</p>
  {/if}
</section>

<style>
  .drop {
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
    gap: 4px;
    padding: 16px 14px;
    border: 1.5px dashed color-mix(in srgb, var(--muted) 45%, transparent);
    transition:
      border-color 0.15s,
      background 0.15s;
  }
  .drop.over {
    border-color: var(--accent);
    background: color-mix(in srgb, var(--accent) 12%, transparent);
  }
  .drop.off {
    opacity: 0.7;
  }
  .big {
    display: grid;
    color: var(--accent-text);
    margin-bottom: 2px;
  }
  .drop.off .big {
    color: var(--muted);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .run {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .line {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .name {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .nums {
    flex: 1;
    min-width: 0;
    font-variant-numeric: tabular-nums;
  }
  .ico {
    display: grid;
    flex: none;
    color: var(--accent-2);
  }
  .ico.in {
    color: var(--accent-text);
  }
  .bar {
    height: 10px;
    padding: 2px;
    overflow: hidden;
  }
  .bar i {
    display: block;
    height: 100%;
    border-radius: 6px;
    background: var(--accent);
    transition: width 0.3s ease;
  }
  .bar i.busy {
    opacity: 0.45;
    animation: breathe 1.2s ease-in-out infinite;
  }
  @keyframes breathe {
    50% {
      opacity: 0.2;
    }
  }
  .last {
    display: flex;
    gap: 8px;
    align-items: flex-start;
  }
  .last .ico {
    margin-top: 1px;
    color: var(--ok-text);
  }
  .last.bad .ico {
    color: var(--bad-text);
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    overflow-wrap: anywhere;
  }
</style>
