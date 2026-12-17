<script lang="ts">
  /**
   * "Bağlantıyı Test Et" (Settings > Network and the setup wizard's last step). The sharing computer picks a paired
   * extra display and runs about ten seconds of measurements over the encrypted connection; the extra display
   * shows the same result. The verdict names the link, says why in plain words (the numbers and the limits they
   * crossed) and which computer is most likely the weak side, and recommends a quality: the preset plus what the
   * numbers ask for (error correction, bitrate, frames; `recommend` in options.ts). Before "Öneriyi Uygula" the
   * sender sees the settings now and the recommended ones side by side, the changed rows marked.
   */
  import type { LinkTestResult } from "./api";
  import Icon from "./Icon.svelte";
  import { ms, mbps, when } from "./format";
  import {
    CODEC_CHOICES,
    FEC_CHOICES,
    LINK_KIND_KEY as KIND,
    PRESETS,
    QUALITY_FIELDS,
    REASON_KEY,
    limitingLink as limiting,
    presetOf,
    qualityChanges,
    recommend,
    recommendationInUse,
    weakSide,
    type Quality,
  } from "./options";
  import { loss, tr, trf, tx } from "./tr";
  import { store } from "./store.svelte";
  import type { Key } from "./i18n";

  const app = $derived(store.app!);
  const sender = $derived(app.settings.role === "sender");
  const lt = $derived(app.linkTest);
  const trusted = $derived(app.trusted);
  let chosen = $state("");
  const target = $derived(trusted.find((t) => t.id === chosen) ?? trusted[0]);

  const GRADE: Record<LinkTestResult["grade"], Key> = { excellent: "ltGradeExcellent", good: "ltGradeGood", fair: "ltGradeFair", poor: "ltGradePoor" };
  const ADVICE: Record<LinkTestResult["grade"], Key> = { excellent: "ltAdviceExcellent", good: "ltAdviceGood", fair: "ltAdviceFair", poor: "ltAdvicePoor" };
  const TONE: Record<LinkTestResult["grade"], string> = { excellent: "tone-ok", good: "tone-ok", fair: "tone-warn", poor: "tone-bad" };

  const preset = $derived(lt.result ? PRESETS.find((p) => p.id === lt.result!.preset) : undefined);
  const rec = $derived(lt.result ? recommend(lt.result) : null);
  const inUse = $derived(!!rec && !!store.settings && recommendationInUse(store.settings, rec));
  const changes = $derived(rec && store.settings ? qualityChanges(store.settings, rec) : null);
  const weak = $derived(lt.result && (lt.result.grade === "fair" || lt.result.grade === "poor") ? weakSide(lt.result, app.identity.name) : null);
  const onWifi = $derived(!!lt.result && [lt.result.linkLocal, lt.result.linkRemote].some((k) => k !== "ethernet"));
  const ROW: Record<(typeof QUALITY_FIELDS)[number], Key> = { codec: "codecMode", maxFps: "fpsCap", maxBitrateMbps: "bitrateCap", fec: "fec" };

  /** One setting as the Settings page names it. */
  function value(field: (typeof QUALITY_FIELDS)[number], q: Quality): string {
    switch (field) {
      case "codec":
        return tr(CODEC_CHOICES.find((c) => c.id === q.codec)?.key ?? "codecAuto");
      case "maxFps":
        return `${q.maxFps} fps`;
      case "maxBitrateMbps":
        return `${q.maxBitrateMbps} Mbps`;
      default:
        return tr(FEC_CHOICES.find((c) => c.id === q.fec)?.key ?? "fecAuto");
    }
  }
  function presetName(id: string): string {
    return tr(PRESETS.find((p) => p.id === id)?.key ?? "presetCustom");
  }
  /** The reasons in plain words, with the numbers ("%4.0 paket kaybı (%2 üstü orta sayılır)"). */
  function reasons(r: LinkTestResult): string {
    const vars = { p99: ms(r.rttP99Ms), p50: ms(r.rttP50Ms), loss: loss(r.lossPct), speed: mbps(r.throughputMbps), jitter: ms(r.jitterMs) };
    return (r.reasons ?? [])
      .filter((k) => k in REASON_KEY)
      .map((k) => trf(REASON_KEY[k], vars))
      .join(", ");
  }

  async function start() {
    if (target) await store.run("test_link", { id: target.id });
  }
  function apply() {
    if (rec) store.update({ codec: rec.codec, maxFps: rec.maxFps, maxBitrateMbps: rec.maxBitrateMbps, fec: rec.fec });
  }
</script>

<div class="lt">
  {#if sender}
    {#if trusted.length === 0}
      <p class="hint">{tr("linkTestNone")}</p>
    {:else}
      <div class="go">
        {#if trusted.length > 1}
          <select class="field" value={target?.id} onchange={(e) => (chosen = e.currentTarget.value)} disabled={lt.running} aria-label={tr("linkTestTitle")}>
            {#each trusted as t (t.id)}
              <option value={t.id}>{t.name}</option>
            {/each}
          </select>
        {/if}
        <button class="btn primary" disabled={lt.running || !target} onclick={start}>
          <Icon name="wifi" size={15} />
          {lt.result ? tr("linkTestAgain") : tr("linkTestRun")}
        </button>
      </div>
    {/if}
  {:else if !lt.running && !lt.result}
    <p class="hint">{tr("linkTestHintReceiver")}</p>
  {/if}

  {#if lt.running}
    <div class="run" aria-live="polite">
      <span class="hint">{trf("linkTestRunning", { name: lt.peerName })}</span>
      <div class="bar well" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.round(lt.progress * 100)}>
        <i style:width="{Math.max(4, lt.progress * 100)}%"></i>
      </div>
    </div>
  {:else if lt.error}
    <p class="hint tone-bad" role="alert">{trf("linkTestFailed", { error: tx(lt.error) })}</p>
  {/if}

  {#if lt.result && !lt.running}
    {@const r = lt.result}
    {@const why = reasons(r)}
    {@const recName = rec ? (rec.adjusted ? trf("ltPresetAdjusted", { preset: presetName(rec.preset) }) : presetName(rec.preset)) : r.preset}
    <div class="res well" aria-live="polite">
      <p class="verdict {TONE[r.grade]}">
        {trf(rec?.adjusted ? "ltVerdictAdjusted" : "ltVerdict", { link: tr(KIND[limiting(r)]), grade: tr(GRADE[r.grade]), preset: preset ? tr(preset.key) : r.preset })}
      </p>
      {#if why}
        <p class="why">{trf("ltWhy", { reasons: why })}</p>
      {/if}
      {#if weak}
        <p class="why"><b>{trf(weak.key, { name: weak.name, link: tr(KIND[weak.link]) })}</b></p>
      {/if}
      <p class="hint">{tr(ADVICE[r.grade])}</p>
      {#if weak && onWifi}
        <p class="hint">{tr("ltWhyVaries")}</p>
      {/if}
      <dl>
        <dt>{tr("ltRtt")}</dt>
        <dd>{ms(r.rttP50Ms)} / {ms(r.rttP99Ms)}</dd>
        <dt>{tr("jitter")}</dt>
        <dd>{ms(r.jitterMs)}</dd>
        <dt>{tr("loss")}</dt>
        <dd>{loss(r.lossPct)}</dd>
        <dt>{tr("ltSpeed")}</dt>
        <dd>{mbps(r.throughputMbps)}</dd>
        <dt>{tr("ltConnection")}</dt>
        <dd>{trf("ltConnectionValue", { local: tr(KIND[r.linkLocal] ?? "linkUnknown"), peer: r.peerName, remote: tr(KIND[r.linkRemote] ?? "linkUnknown") })}</dd>
        {#if r.path}
          <dt>{tr("pathRow")}</dt>
          <dd>{tr(r.path === "codeDirect" ? "pathCodeDirect" : r.path === "codeLocal" ? "pathCodeLocal" : "pathLan")}</dd>
        {/if}
      </dl>
      {#if rec}
        <table class="cmp">
          <thead>
            <tr>
              <th></th>
              {#if sender && store.settings}<th>{tr("ltNow")}</th>{/if}
              <th>{tr("recommended")}</th>
            </tr>
          </thead>
          <tbody>
            <tr class:changed={sender && !inUse}>
              <th>{tr("presetTitle")}</th>
              {#if sender && store.settings}
                {@const now = presetOf(store.settings)}
                <td>{now === "custom" ? tr("presetCustom") : presetName(now)}</td>
              {/if}
              <td>{recName}</td>
            </tr>
            {#each QUALITY_FIELDS as f (f)}
              <tr class:changed={sender && changes?.[f]}>
                <th>{tr(ROW[f])}</th>
                {#if sender && store.settings}<td>{value(f, store.settings)}</td>{/if}
                <td>{value(f, rec)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
      <div class="foot">
        <small class="hint">{trf("linkTestWith", { name: r.peerName, when: when(r.at, store.lang) })}</small>
        {#if sender && rec}
          {#if inUse}
            <small class="tone-ok"><Icon name="check" size={13} /> {tr("ltApplied")}</small>
          {:else}
            <button class="btn sm" onclick={apply}>{tr("ltApply")}</button>
          {/if}
        {:else if rec}
          <small class="hint">{tr("ltApplyOnSender")}</small>
        {/if}
      </div>
      {#if sender && rec && !inUse && app.session.phase !== "idle"}
        <small class="hint">{tr("ltApplyHint")}</small>
      {/if}
    </div>
  {/if}
</div>

<style>
  .lt {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }
  .go {
    display: flex;
    gap: 10px;
    align-items: center;
    flex-wrap: wrap;
  }
  .go select {
    min-width: 180px;
  }
  .run {
    display: flex;
    flex-direction: column;
    gap: 6px;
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
  .res {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .verdict {
    font-weight: 650;
    font-size: 14px;
  }
  .why {
    font-size: 13px;
    line-height: 1.45;
  }
  .why b {
    font-weight: 600;
  }
  /* now / recommended: the rows that change are marked */
  .cmp {
    border-collapse: collapse;
    font-size: 13px;
    width: 100%;
  }
  .cmp th,
  .cmp td {
    text-align: left;
    padding: 3px 10px 3px 0;
    font-variant-numeric: tabular-nums;
  }
  .cmp thead th {
    font-size: 11.5px;
    font-weight: 600;
    color: var(--muted);
  }
  .cmp tbody th {
    font-weight: 400;
    color: var(--muted);
  }
  .cmp td {
    font-weight: 600;
  }
  .cmp tr.changed td:last-child {
    color: var(--accent-text);
  }
  dl {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 4px 16px;
    font-size: 13px;
  }
  dt {
    color: var(--muted);
  }
  dd {
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    min-width: 0;
  }
  .foot {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  .foot small {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 12px;
  }
</style>
