<script lang="ts">
  /** Settings > Genel > Görünüm: language, theme, design and colour, the same in every app. */
  import Icon from "./Icon.svelte";
  import type { Accent, Design, LangPref, ThemeMode } from "./api";
  import type { Key, Lang } from "./i18n";
  import { ACCENTS, ACCENT_ORDER, DESIGNS, LANG_PREFS, THEME_MODES, langChoiceLabel } from "./prefs";
  import { tip } from "./tip.svelte";
  import { tr } from "./tr";

  interface Look {
    language: LangPref;
    theme: ThemeMode;
    design: Design;
    accent: Accent;
  }
  let {
    look,
    shown,
    systemLang,
    onpick,
  }: {
    look: Look;
    /** The theme on the screen now ("system" decided). */
    shown: "dark" | "light";
    systemLang: Lang;
    onpick: (change: Partial<Look>) => void;
  } = $props();

  const THEME_KEY: Record<ThemeMode, Key> = { system: "themeSystem", dark: "themeDark", light: "themeLight" };
  const DESIGN_KEY: Record<Design, Key> = { neumorphic: "designNeu", glass: "designGlass" };
</script>

<section class="card">
  <h3 class="card-title"><Icon name="palette" size={15} />{tr("groupLook")}</h3>
  <div class="row">
    <div class="lbl"><b>{tr("language")}</b></div>
    <div class="seg">
      {#each LANG_PREFS as l (l)}
        <button class={{ on: look.language === l }} onclick={() => onpick({ language: l })}>{langChoiceLabel(l, tr("langAuto"), systemLang)}</button>
      {/each}
    </div>
  </div>
  <div class="row">
    <div class="lbl"><b>{tr("theme")}</b></div>
    <div class="seg">
      {#each THEME_MODES as m (m)}
        <button class={{ on: look.theme === m }} onclick={() => onpick({ theme: m })}>
          <Icon name={m === "system" ? "monitor" : m === "dark" ? "moon" : "sun"} size={13} />&nbsp;{tr(THEME_KEY[m])}
        </button>
      {/each}
    </div>
  </div>
  <div class="row col">
    <div class="lbl">
      <b>{tr("design")}</b>
      <small>{tr("designHint")}</small>
    </div>
    <div class="designs" role="radiogroup" aria-label={tr("design")}>
      {#each DESIGNS as d (d)}
        <button class={[`design ${d}`, { on: look.design === d }]} role="radio" aria-checked={look.design === d} onclick={() => onpick({ design: d })}>
          <span class="mini {d}" aria-hidden="true">
            <i class="m-card"><i class="m-cap"></i><i class="m-cap"></i><i class="m-line"></i></i>
            <i class="m-card small"><i class="m-line"></i></i>
          </span>
          <span class="dname">{#if look.design === d}<Icon name="check" size={13} />{/if}{tr(DESIGN_KEY[d])}</span>
        </button>
      {/each}
    </div>
  </div>
  <div class="row col">
    <div class="lbl"><b>{tr("accent")}</b></div>
    <div class="swatches" role="radiogroup" aria-label={tr("accent")}>
      {#each ACCENT_ORDER as a (a)}
        <button
          class={["sw", { on: look.accent === a }]}
          role="radio"
          aria-checked={look.accent === a}
          aria-label={tr(`accent_${a}` as Key)}
          {@attach tip(() => tr(`accent_${a}` as Key))}
          style:--c={ACCENTS[a][shown].accent}
          onclick={() => onpick({ accent: a })}
        >{#if look.accent === a}<Icon name="check" size={14} />{/if}</button>
      {/each}
    </div>
  </div>
</section>

<style>
  .card {
    gap: 2px;
  }
  .card-title {
    margin-bottom: 4px;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px 16px;
    padding: 10px 0;
  }
  .row.col {
    flex-direction: column;
    flex-wrap: nowrap;
    align-items: stretch;
  }
  .row.col .lbl {
    flex: none;
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 2px;
    flex: 1 1 200px;
    min-width: 0;
  }
  .lbl b {
    font-weight: 600;
  }
  .lbl small {
    font-size: 12px;
    color: var(--muted);
    line-height: 1.4;
  }
  .seg button {
    display: inline-flex;
    align-items: center;
  }

  /* the two designs, drawn small */
  .designs {
    display: flex;
    gap: 14px;
    flex-wrap: wrap;
  }
  .design {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 8px 8px 10px;
    border-radius: 16px;
    box-shadow: var(--raised-sm);
    background: var(--bg);
    transition: box-shadow 0.15s;
  }
  .design.on {
    box-shadow:
      var(--inset-sm),
      inset 0 0 0 2px color-mix(in srgb, var(--accent) 65%, transparent);
  }
  .dname {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    font-size: 12.5px;
    font-weight: 600;
  }
  .design.on .dname {
    color: var(--accent-text);
  }
  .mini {
    position: relative;
    display: flex;
    gap: 8px;
    align-items: flex-start;
    width: 150px;
    height: 78px;
    padding: 12px;
    border-radius: 11px;
    overflow: hidden;
  }
  .mini.neumorphic {
    background: var(--mini-bg);
  }
  .mini.glass {
    background:
      radial-gradient(70px 60px at 0% 0%, rgba(120, 168, 255, 0.55), transparent 70%),
      radial-gradient(70px 60px at 100% 100%, rgba(108, 222, 190, 0.5), transparent 70%),
      radial-gradient(60px 50px at 100% 0%, rgba(190, 154, 255, 0.45), transparent 70%),
      var(--mini-bg);
  }
  .card {
    --mini-bg: #e0e0e0;
    --mini-hi: #ffffff;
    --mini-lo: #bdbdbd;
  }
  :global(:root[data-theme="dark"]) .card {
    --mini-bg: #2a2a2a;
    --mini-hi: #363636;
    --mini-lo: #1b1b1b;
  }
  .m-card {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    align-content: flex-start;
    width: 78px;
    height: 54px;
    padding: 7px;
    border-radius: 8px;
  }
  .m-card.small {
    width: 36px;
    height: 36px;
  }
  .mini.neumorphic .m-card {
    background: var(--mini-bg);
    box-shadow:
      3px 3px 6px var(--mini-lo),
      -3px -3px 6px var(--mini-hi);
  }
  .mini.glass .m-card {
    background: linear-gradient(150deg, rgba(255, 255, 255, 0.55), rgba(255, 255, 255, 0.22));
    box-shadow:
      inset 0 0 0 1px rgba(255, 255, 255, 0.6),
      0 4px 10px -4px rgba(0, 0, 0, 0.3);
  }
  :global(:root[data-theme="dark"]) .mini.glass .m-card {
    background: linear-gradient(150deg, rgba(255, 255, 255, 0.14), rgba(255, 255, 255, 0.05));
    box-shadow:
      inset 0 0 0 1px rgba(255, 255, 255, 0.14),
      0 4px 10px -4px rgba(0, 0, 0, 0.6);
  }
  .m-cap {
    width: 16px;
    height: 14px;
    border-radius: 4px;
    background: var(--accent);
    opacity: 0.85;
  }
  .m-line {
    width: 100%;
    height: 5px;
    border-radius: 3px;
    background: color-mix(in srgb, var(--text) 28%, transparent);
  }

  .swatches {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
  }
  .sw {
    width: 34px;
    height: 34px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    background: var(--c);
    color: #141414;
    box-shadow:
      var(--raised-sm),
      inset 0 0 0 3px color-mix(in srgb, white 25%, transparent);
    transition: transform 0.12s;
  }
  .sw:hover {
    transform: scale(1.08);
  }
  .sw.on {
    box-shadow:
      0 0 0 3px var(--bg),
      0 0 0 5px var(--c);
  }
</style>
