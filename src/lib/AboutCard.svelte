<script lang="ts">
  /** Settings > Hakkında: what the app is, its version, where it lives and its licence. `children`: a line of the app's own. */
  import type { Snippet } from "svelte";
  import { call } from "./backend";
  import Icon from "./Icon.svelte";
  import { tr, trf } from "./tr";

  let { name, icon, version, children }: { name: string; icon: string; version: string; children?: Snippet } = $props();
</script>

<section class="card about">
  <span class="biglogo" aria-hidden="true"><Icon name={icon} size={34} /></span>
  <h2>{name}</h2>
  <p class="sub">{tr("appSub")}</p>
  <p class="muted">{trf("aboutVersion", { v: version })}</p>
  <p class="desc">{tr("aboutText")}</p>
  {@render children?.()}
  <button class="btn" onclick={() => call("open_link", { url: "https://macik.com.tr" })}><Icon name="globe" size={15} />{tr("aboutWebsite")}</button>
  <p class="hint">{tr("aboutLicense")}</p>
</section>

<style>
  .about {
    align-items: center;
    text-align: center;
    gap: 8px;
    padding: 28px 18px;
  }
  .biglogo {
    width: 64px;
    height: 64px;
    border-radius: 20px;
    display: grid;
    place-items: center;
    color: var(--accent-text);
    box-shadow: var(--raised);
    margin-bottom: 6px;
  }
  h2 {
    font-size: 20px;
  }
  .sub {
    font-weight: 600;
    color: var(--accent-text);
  }
  .desc {
    max-width: 460px;
    line-height: 1.5;
  }
</style>
