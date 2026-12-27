import { html } from "./html.ts";
import { layout } from "./layout.ts";

export interface AwayModel {
  origin: string;
  repoUrl: string;
}

export function renderAway(model: AwayModel): string {
  const nav = html`<ul class="nav-links">
      <li><a href="/">Home</a></li>
      <li class="nav-wide"><a href="/#install">Install</a></li>
      <li><a href="${model.repoUrl}">GitHub</a></li>
    </ul>`;

  const main = html`<section class="away-hero" aria-labelledby="away-title">
  <div class="wrap away-wrap">
    <p class="caps away-kicker">Away from home</p>
    <h1 id="away-title">Reach Velvet away from home.</h1>
    <p class="away-lede">Velvet runs on your computer at home. Turn on Tailscale on both devices to reach it from a hotel or a friend’s place. Your address stays in this browser; nothing about your home is stored on getvelvet.tv.</p>
  </div>
</section>

<section class="away-main">
  <div class="wrap away-wrap">
    <div class="away-card" data-away>
      <noscript>
        <div class="away-noscript">
          <p class="caps away-card-kicker">Open directly</p>
          <p>Type this into your browser’s address bar, using your home computer’s Tailscale address:</p>
          <p class="away-literal"><code>http://100.101.102.103:7420/remote</code></p>
        </div>
      </noscript>

      <div class="away-panel" data-away-handoff hidden>
        <p class="caps away-card-kicker">From Velvet Remote</p>
        <h2 class="away-card-title" data-away-handoff-title>Save this Velvet?</h2>
        <p class="away-card-note" data-away-handoff-note>This browser will remember your home address locally so you can reach it later from getvelvet.tv/away. Nothing is sent to getvelvet.tv.</p>
        <dl class="away-summary">
          <div>
            <dt class="caps">Name</dt>
            <dd data-away-handoff-name></dd>
          </div>
          <div>
            <dt class="caps">Away address</dt>
            <dd class="away-mono" data-away-handoff-away></dd>
          </div>
          <div data-away-handoff-home-row hidden>
            <dt class="caps">Home Wi-Fi</dt>
            <dd class="away-mono" data-away-handoff-home></dd>
          </div>
          <div data-away-handoff-current-row hidden>
            <dt class="caps">Currently saved</dt>
            <dd class="away-mono" data-away-handoff-current></dd>
          </div>
        </dl>
        <div class="away-actions">
          <button type="button" class="button button-primary" data-away-handoff-save>Save</button>
          <button type="button" class="button" data-away-handoff-cancel>Not now</button>
        </div>
      </div>

      <div class="away-panel" data-away-returned hidden>
        <p class="caps away-card-kicker">Check the connection</p>
        <h2 class="away-card-title">Didn’t open?</h2>
        <p class="away-card-note">Your browser connects straight to your home computer, so this page can’t test it. Check these four things:</p>
        <ol class="steps away-checklist">
          <li>Tailscale is switched on for this device.</li>
          <li>It’s signed in to the same account as your home computer.</li>
          <li>Your home computer is awake.</li>
          <li>You’ve finished the hotel Wi-Fi sign-in.</li>
        </ol>
        <div class="away-actions">
          <button type="button" class="button button-primary" data-away-retry>Try again</button>
          <button type="button" class="away-text-btn" data-away-returned-edit>Change address</button>
        </div>
      </div>

      <div class="away-panel" data-away-saved hidden>
        <p class="caps away-card-kicker">Saved on this device</p>
        <h2 class="away-saved-name" data-away-saved-name>Velvet Brain</h2>
        <p class="away-mono away-saved-addr" data-away-saved-url></p>
        <p class="away-prep-line">Switch Tailscale on first.</p>
        <div class="away-actions">
          <a class="button button-primary" data-away-saved-open href="#" rel="noreferrer noopener">Open Velvet</a>
          <a class="button" data-away-saved-home href="#" rel="noreferrer noopener" hidden>Open at home</a>
        </div>
        <div class="away-subactions">
          <button type="button" class="away-text-btn" data-away-change>Change</button>
          <span class="dot" aria-hidden="true">·</span>
          <button type="button" class="away-text-btn" data-away-forget>Forget</button>
        </div>
      </div>

      <form class="away-panel away-form" data-away-form novalidate hidden>
        <h2 class="away-card-title">Open your Velvet</h2>
        <label class="away-label" for="away-input">Your home computer’s Tailscale address</label>
        <div class="away-input-row">
          <input
            type="text"
            id="away-input"
            class="away-input"
            data-away-input
            inputmode="url"
            autocomplete="off"
            autocapitalize="off"
            autocorrect="off"
            spellcheck="false"
            enterkeyhint="go"
            placeholder="100.101.102.103"
            aria-describedby="away-input-hint away-feedback"
          >
          <button type="submit" class="button button-primary away-submit">Open Velvet</button>
        </div>
        <p class="away-hint" id="away-input-hint">Find it in the Tailscale app by tapping your home computer and copying its address, or check <code>login.tailscale.com/admin/machines</code>.</p>
        <p class="away-feedback" id="away-feedback" data-away-feedback role="alert" hidden></p>
        <label class="away-remember">
          <input type="checkbox" data-away-remember checked>
          <span>Remember on this device</span>
        </label>
      </form>
    </div>

    <div class="away-steps-box">
      <h2 class="away-subhead">First-time setup</h2>
      <ol class="steps">
        <li>Install Tailscale on the home computer that runs Velvet.</li>
        <li>Install Tailscale on this device and sign in to the same account.</li>
        <li>Paste your home computer’s address above, or open <code>http://&lt;tailscale-address&gt;:7420/remote</code> directly.</li>
      </ol>
      <p class="panel-note">If Tailscale isn’t on your home computer yet, this has to wait until someone is home. Velvet never opens your home to the internet by itself.</p>
    </div>

    <div class="away-disclosures">
      <details class="screen-disclosure" name="away">
        <summary>On a hotel TV</summary>
        <div class="screen-disclosure-body">
          <ol class="steps">
            <li>Connect your Fire TV or Google TV stick to the hotel Wi-Fi and finish any browser sign-in page first.</li>
            <li>Install and turn on the <strong>Tailscale</strong> app on the stick, signed in to the same account.</li>
            <li>Open Velvet TV, go to <strong>Settings › Remote &amp; Brain › Brain address</strong>, and enter <code>http://100.x.y.z:7420</code>.</li>
          </ol>
          <p class="panel-note">Some streaming providers allow one location at a time, so pause anything playing at home first. Watching in your phone or laptop browser uses Watch Here through your home Brain, remuxing the container without re-encoding video and downmixing surround audio when the browser needs it.</p>
        </div>
      </details>

      <details class="screen-disclosure" name="away">
        <summary>Ask your home AI agent</summary>
        <div class="screen-disclosure-body">
          <p>If an AI agent already runs on your home computer, ask it this:</p>
          <div class="cmd">
            <pre id="cmd-away-agent" tabindex="0" aria-label="Prompt for your home AI agent" data-copy-text="Check velvet-brain doctor --json and give me my Velvet away-from-home link."><code><span class="cmd-line">Check velvet-brain doctor --json and give me my Velvet away-from-home link.</span></code></pre>
            <button type="button" class="copy" data-copy="cmd-away-agent" aria-label="Copy: Prompt for your home AI agent">Copy</button>
          </div>
        </div>
      </details>

      <details class="screen-disclosure" name="away">
        <summary>HTTPS and a shorter address</summary>
        <div class="screen-disclosure-body">
          <p>Want HTTPS with no <code>:7420</code> port? On your home computer, expose Velvet privately to your tailnet with Tailscale Serve, then tell Velvet its HTTPS address:</p>
          <div class="cmd">
            <pre id="cmd-away-serve" tabindex="0" aria-label="Configure Tailscale Serve for Velvet" data-copy-text="tailscale serve --bg 7420&#10;velvet-brain config set brain.tailscale_url https://<machine>.<tailnet>.ts.net"><code><span class="cmd-line">tailscale serve --bg 7420</span><span class="cmd-line">velvet-brain config set brain.tailscale_url https://&lt;machine&gt;.&lt;tailnet&gt;.ts.net</span></code></pre>
            <button type="button" class="copy" data-copy="cmd-away-serve" aria-label="Copy: Configure Tailscale Serve for Velvet">Copy</button>
          </div>
        </div>
      </details>

      <details class="screen-disclosure" name="away">
        <summary>What this page knows</summary>
        <div class="screen-disclosure-body">
          <p>Nothing leaves this browser. The address you save stays in local storage on this device, and links from Velvet Remote pass it in the <code>#</code> fragment, which browsers never send to getvelvet.tv.</p>
        </div>
      </details>
    </div>
  </div>
</section>`;

  return layout({
    title: "Away from home · Velvet",
    description:
      "Reach your home Velvet server from a hotel or anywhere else with Tailscale. No cloud account, and nothing stored on getvelvet.tv.",
    path: "/away",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-away",
    nav,
    main,
  });
}
