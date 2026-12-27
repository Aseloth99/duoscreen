<script lang="ts">
  /** Link quality: a four-bar signal indicator with the grade in words, the numbers behind it and the last minute. */
  import type { LinkStats, Session } from "./api";
  import { GRADE_BARS, gradeKey, gradeTone, jitterTone, lossTone, rttTone } from "./link";
  import { tr, loss, pc, ms, mbps } from "./tr";
  import { tip } from "./tip.svelte";
  import Spark from "./Spark.svelte";
  import DelayBar from "./DelayBar.svelte";

  let { link, session, live }: { link: LinkStats; session: Session; live: boolean } = $props();

  const grade = $derived(live ? link.grade : "unknown");
  const bars = $derived(GRADE_BARS[grade]);
  const tone = $derived(gradeTone(grade));
  const toneColor: Record<string, string> = { ok: "var(--ok)", warn: "var(--warn)", bad: "var(--bad)", muted: "var(--muted)" };
</script>

<section class="card link">
  <div class="head">
    <span class="card-title">{tr("linkQuality")}</span>
    {#if live}
    <span class="grade tone-{tone}">
      <span class="bars" aria-hidden="true">
        {#each [1, 2, 3, 4] as i (i)}
          <i class:lit={i <= bars} style:height="{5 + i * 3}px" style:--c={toneColor[tone]}></i>
        {/each}
      </span>
      {tr(gradeKey(grade))}
    </span>
    {/if}
  </div>

  {#if live}
    <div class="nums">
      <div class="num" {@attach tip(() => tr("rttTip"))}>
        <span class="lab">{tr("rtt")}</span>
        <b class="tone-{rttTone(link.rttMs)}">{ms(link.rttMs)}</b>
      </div>
      <div class="num" {@attach tip(() => tr("jitterTip"))}>
        <span class="lab">{tr("jitter")}</span>
        <b class="tone-{jitterTone(link.jitterMs)}">{ms(link.jitterMs)}</b>
      </div>
      <div class="num" {@attach tip(() => tr("lossTip"))}>
        <span class="lab">{tr("loss")}</span>
        <b class="tone-{lossTone(link.lossPct)}">{loss(link.lossPct)}</b>
      </div>
      <div class="num" {@attach tip(() => tr("bitrateTip"))}>
        <span class="lab">{tr("bitrate")}</span>
        <b>{mbps(link.bitrateMbps)}</b>
        {#if link.targetMbps > 0}<small>{tr("target")} {link.targetMbps.toFixed(0)}</small>{/if}
      </div>
      <div class="num">
        <span class="lab">{tr("frameRate")}</span>
        <b>{link.fps > 0 ? `${link.fps.toFixed(0)} fps` : "—"}</b>
        {#if link.targetFps > 0 && link.targetFps !== Math.round(link.fps)}<small>{tr("target")} {link.targetFps}</small>{/if}
      </div>
      <div class="num" {@attach tip(() => tr("latencyTip"))}>
        <span class="lab">{tr("latency")}</span>
        <b>{ms(link.latencyMs)}</b>
      </div>
    </div>
    <div class="sparks">
      <Spark values={link.history.rttMs} color="var(--accent-2)" minMax={10} label={tr("rtt")} value={ms(link.rttMs)} />
      <Spark values={link.history.bitrateMbps} color="var(--accent)" minMax={5} label={tr("bitrate")} value={mbps(link.bitrateMbps)} />
    </div>
    <DelayBar {link} {session} />
    <div class="counters hint">
      <span>{tr("fecInUse")} <b>{pc(link.fecPct.toFixed(0))}</b></span>
      <span>{tr("recovered")} <b>{link.recovered}</b></span>
      <span>{tr("retransmits")} <b>{link.retransmits}</b></span>
      <span>{tr("keyframes")} <b>{link.keyframes}</b></span>
      {#if link.lateMinute > 0}<span class:tone-warn={link.lateMinute >= 3} {@attach tip(() => tr("lateTip"))}>{tr("late")} <b>{link.lateMinute}</b></span>{/if}
      {#if link.residualLossPct > 0}<span class="tone-warn">{tr("residualLoss")} <b>{loss(link.residualLossPct)}</b></span>{/if}
    </div>
  {:else}
    <p class="hint">{tr("noLinkYet")}</p>
  {/if}
</section>

<style>
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }
  .grade {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-weight: 650;
    font-size: 13px;
    white-space: nowrap;
  }
  .bars {
    display: inline-flex;
    align-items: flex-end;
    gap: 3px;
    height: 17px;
  }
  .bars i {
    width: 5px;
    border-radius: 2px;
    background: color-mix(in srgb, var(--muted) 30%, transparent);
  }
  .bars i.lit {
    background: var(--c);
  }
  .nums {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 8px 12px;
  }
  .num {
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }
  .lab {
    font-size: 11px;
    color: var(--muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .num b {
    font-size: 15px;
    font-weight: 650;
    white-space: nowrap;
  }
  .num small {
    font-size: 11px;
    color: var(--muted);
  }
  .sparks {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
    padding: 8px 10px 6px;
    border-radius: 12px;
    box-shadow: var(--inset-sm);
  }
  .counters {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
    font-size: 11.5px;
  }
  .counters b {
    color: var(--text);
    font-weight: 600;
  }
</style>
