<script setup lang="ts">
import GetStarted from './GetStarted.vue'
import ClosingCta from './ClosingCta.vue'
import Highlights from './Highlights.vue'
import AgentFileDiagram from './AgentFileDiagram.vue'
import SetupDiagram from './SetupDiagram.vue'
import ImageDiagram from './ImageDiagram.vue'
import PandraSymbol from './PandraSymbol.vue'

const standards = [
  'AGENTS.md',
  'Agent Skills',
  'Model Context Protocol (MCP)',
  'MCP Registry',
  'OCI Image Layout',
  'Agent Client Protocol (ACP)',
]
</script>

<template>
  <GetStarted section-id="get-started" />

  <Highlights />

  <!-- 1. Agents as code -->
  <section id="agents-as-code" class="band band-white hl-section" aria-labelledby="heading-agents-as-code">
    <div class="band-inner show show-top">
      <div class="show-text">
        <h2 id="heading-agents-as-code" class="home-section-title">Agents as code</h2>
        <p class="show-lead">
          Define instructions, skills, hooks, and MCP servers in an agent file.
          Keep agent resources together in the same agent project.
          The agent file and project are tracked in Git, versioned and locked.
        </p>
        <div class="show-links">
          <a class="show-link" href="/quickstart#build-agents">Walkthrough building an agent</a>
          <a class="show-link" href="/build/">Agent building docs</a>
        </div>
      </div>
      <AgentFileDiagram />
    </div>
  </section>

  <!-- 2. Portable agents -->
  <section id="portable-agents" class="band hl-section" aria-labelledby="heading-portable-agents">
    <div class="band-inner show show-flip">
      <div class="show-text">
        <h2 id="heading-portable-agents" class="home-section-title">Portable agents</h2>
        <p class="show-lead">
          Push an agent project to a public or private Git repository, and it's instantly available to consume.
          Share agents with your team and organization.
          Discover agents that other people created.
          No more sharing prompt snippets and setup instructions.
        </p>
        <div class="show-links">
          <a class="show-link" href="/quickstart#share-agents">Walkthrough sharing an agent</a>
          <a class="show-link" href="/share/">Agent sharing docs</a>
        </div>
      </div>
      <figure class="hl-card-box" aria-label="Sharing an agent via Git or an OCI registry">
        <div class="hero-term">
          <div class="hero-term-head"><span class="who who-you">Publish</span></div>
<pre><code><span class="p">$</span> <span class="c">cd my-agent</span>
<span class="p">$</span> <span class="c">git tag</span> <span class="a">v0.1.0</span> <span class="o">&amp;&amp;</span> <span class="c">git push</span> <span class="a">origin main v0.1.0</span>
<span class="p">$</span> <span class="c">pandra push</span> <span class="a">ghcr.io/acme/my-agent</span></code></pre>
        </div>
        <div class="hero-hop"><span aria-hidden="true">↓</span> on target machine</div>
        <div class="hero-term hero-term-alt">
          <div class="hero-term-head"><span class="who who-mate">Consume</span><span>~/src/api</span></div>
<pre><code><span class="p">$</span> <span class="c">pandra run</span> <span class="a">github.com/acme/my-agent@v0.1.0</span>
</code></pre>
        </div>
      </figure>
    </div>
  </section>

  <!-- 3. Harness isolation -->
  <section id="harness-isolation" class="band band-white hl-section" aria-labelledby="heading-harness-isolation">
    <div class="band-inner show">
      <div class="show-text">
        <h2 id="heading-harness-isolation" class="home-section-title">Harness isolation</h2>
        <p class="show-lead">
            Personal agents tend to accumulate rules, skills, memories, and MCP servers over time, and users tend to lose track of their own setup. All of this baggage shapes every step your agent makes, whether you want it or not.
            With Pandra, you use lean, purposeful custom agents instead of a bloated mega-agent. Each agent runs in a dedicated environment, separately from other agents and from your own personal configurations.
        </p>
        <div class="show-links">
          <a class="show-link" href="/harnesses">About harness isolation</a>
        </div>
      </div>
      <SetupDiagram />
    </div>
  </section>

  <!-- 4. Vendor agnostic -->
  <section id="vendor-agnostic" class="band hl-section" aria-labelledby="heading-vendor-agnostic">
    <div class="band-inner show show-flip">
      <div class="show-text">
        <h2 id="heading-vendor-agnostic" class="home-section-title">Vendor agnostic</h2>
        <p class="show-lead">
          Use the coding agent you already use and trust. Pandra gives you the freedom to choose, and the peace of mind to switch.
          Users decide which harness, model, and subscription run an agent, regardless of how it was built.
          Give your organization the flexibility of choice to use the right tool for each job, experiment, and evaluate different harnesses and models.
        </p>
        <div class="show-links">
          <a class="show-link" href="/harnesses/">Harnesses docs</a>
          <a class="show-link" href="/configure/targets">Targets and settings docs</a>
        </div>
      </div>
      <figure class="hl-card-box" aria-label="Run the same agent across harnesses and models">
        <div class="hero-term">
          <div class="hero-term-head"><span>Terminal</span></div>
<pre><code><span class="m"># run the same agent on different harnesses and models</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">my-agent</span> <span class="f">--harness</span> <span class="a">claude-code</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">my-agent</span> <span class="f">--harness</span> <span class="a">codex</span> <span class="f">--effort</span> <span class="a">high</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">my-agent</span> <span class="f">--harness</span> <span class="a">pi</span> <span class="f">--model</span> <span class="a">gpt-6.2-sol</span>

<span class="m"># save a target and make it your default harness</span>
<span class="p">$</span> <span class="c">pandra config target set</span> <span class="a">production</span> <span class="f">--harness</span> <span class="a">pi</span> <span class="a">\</span>
    <span class="f">--model</span> <span class="a">deepseek/deepseek-v4.1-flash-1017</span>
<span class="p">$</span> <span class="c">pandra config target use</span> <span class="a">production</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">my-agent</span></code></pre>
        </div>
      </figure>
    </div>
  </section>

  <!-- 5. Scriptable agents -->
  <section id="scriptable-agents" class="band band-white hl-section" aria-labelledby="heading-scriptable-agents">
    <div class="band-inner show">
      <div class="show-text">
        <h2 id="heading-scriptable-agents" class="home-section-title">Scriptable agents</h2>
        <p class="show-lead">
          Use agents in shell scripts, CI jobs, and automation.
          Run agents unattended and headless. Start background agents, with lifecycle controls.
          Use standard input and output like other commands.
        </p>
        <div class="show-links">
          <a class="show-link" href="/glance#agent-runtime-and-lifecycle">Walkthrough scripting with agents</a>
          <a class="show-link" href="/automate/">Automation documentation</a>
        </div>
      </div>
      <figure class="hl-card-box" aria-label="Headless, background, resume, and stdin/stdout scripting examples">
        <div class="hero-term">
          <div class="hero-term-head"><span>Terminal</span></div>
<pre><code><span class="m"># run headless agent with a prompt</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">github.com/acme/my-agent</span> <span class="f">--headless</span> <span class="a">\</span>
    <span class="f">--prompt</span> <span class="s">"start working"</span>

<span class="m"># run in the background, steer mid-run, and wait for completion</span>
<span class="p">$</span> <span class="a">id=$(</span><span class="c">pandra run</span> <span class="a">github.com/acme/my-agent</span> <span class="f">--detach</span> <span class="a">\</span>
    <span class="f">--prompt</span> <span class="s">"start working"</span><span class="a">)</span>
<span class="p">$</span> <span class="c">pandra session send</span> <span class="s">"$id"</span> <span class="f">--prompt</span> <span class="s">"don't make mistakes"</span>
<span class="p">$</span> <span class="c">pandra session wait</span> <span class="s">"$id"</span>

<span class="m"># resume a previous session</span>
<span class="p">$</span> <span class="c">pandra resume</span> <span class="s">"$id"</span> <span class="f">--headless</span> <span class="f">--prompt</span> <span class="s">"wrap up our work"</span>

<span class="m"># use agents like other commands</span>
<span class="p">$</span> <span class="c">git diff</span> <span class="a">main</span> <span class="o">|</span> <span class="c">pandra run</span> <span class="a">github.com/acme/my-agent</span> <span class="a">\</span>
    <span class="f">--prompt</span> <span class="a">-</span> <span class="o">&gt;</span> <span class="a">review.md</span></code></pre>
        </div>
      </figure>
    </div>
  </section>

  <!-- 6. Production ready -->
  <section id="production-ready" class="band hl-section" aria-labelledby="heading-production-ready">
    <div class="band-inner show show-flip">
      <div class="show-text">
        <h2 id="heading-production-ready" class="home-section-title">Production ready</h2>
        <p class="show-lead">
            Pandra agents are ready for production.
            Package agents into container images that you can run anywhere: cloud, Kubernetes, or other agent orchestrators.
            Use GitOps, Terraform, or other modern DevOps practices.
        </p>
        <div class="show-links">
          <a class="show-link" href="/glance#agents-in-production">Walkthrough agent containerization</a>
          <a class="show-link" href="/integrations/containers">Containerization docs</a>
        </div>
      </div>
      <ImageDiagram />
    </div>
  </section>

  <!-- 7. Security minded -->
  <section id="security-minded" class="band band-white hl-section" aria-labelledby="heading-security-minded">
    <div class="band-inner show">
      <div class="show-text">
        <h2 id="heading-security-minded" class="home-section-title">Security minded</h2>
        <p class="show-lead">
            Pandra is designed with security in mind, which manifests throughout the experience.
            Remote agents are untrusted by default, with granular control over which agents are permitted, and where.
            MCP and harness credentials are handled responsibly by Pandra's built-in secrets management layer, backed by popular password managers like 1Password, macOS Keychain, AWS Secrets Manager, and more.
            The built-in microVM backend can run agents confined, with explicit access control policies.
        </p>
        <div class="show-links">
          <a class="show-link" href="/run/trust">Agents trust docs</a>
          <a class="show-link" href="/secrets/">Secrets docs</a>
          <a class="show-link" href="/run/vm">MicroVM docs</a>
          <a class="show-link" href="/reference/security">Security docs</a>
        </div>
      </div>
      <figure class="hl-card-box" aria-label="Trust approval, re-approval on new MCP server, secret proxy, and microVM run">
        <div class="hero-term">
          <div class="hero-term-head"><span>Terminal</span></div>
<pre><code><span class="m"># inspect and trust a remote agent</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">github.com/acme/my-agent@v1.0.0</span>
<span class="q">?</span> <span class="o">Approve this agent? [y/N]</span> <span class="ok">y</span>

<span class="m"># new agent version adds an MCP server; Pandra requires re-approval</span>
<span class="p">$</span> <span class="c">pandra pull</span> <span class="a">github.com/acme/my-agent@v1.1.0</span>
<span class="q">Needs approval:</span>
<span class="o">  server github was added (connects to https://api.githubcopilot.com)</span>
<span class="o">  To approve:</span>
<span class="o">    pandra agent trust github.com/acme/my-agent@v1.1.0</span>

<span class="m"># supply the MCP token through Pandra's secret proxy</span>
<span class="p">$</span> <span class="c">pandra config secret set</span> <span class="a">github</span> <span class="f">--command</span> <span class="s">"gh auth token"</span>
<span class="p">$</span> <span class="c">pandra config mcp set</span> <span class="a">github</span> <span class="f">--agent</span> <span class="a">my-agent</span> <span class="f">--server</span> <span class="a">github</span> <span class="a">\</span>
    <span class="f">--secret</span> <span class="a">Authorization=github</span> <span class="f">--format</span> <span class="a">Authorization=</span><span class="s">'Bearer {}'</span>

<span class="m"># re-run new agent version with restrictive network policy</span>
<span class="p">$</span> <span class="c">pandra agent trust</span> <span class="a">github.com/acme/my-agent@v1.1.0</span>
<span class="p">$</span> <span class="c">pandra run</span> <span class="a">github.com/acme/my-agent@v1.1.0</span> <span class="f">--backend</span> <span class="a">vm</span> <span class="a">\</span>
    <span class="f">--network-preset</span> <span class="a">minimal</span> <span class="f">--allow-host</span> <span class="a">api.github.com</span></code></pre>
        </div>
      </figure>
    </div>
  </section>

  <!-- 8. Open by design -->
  <section id="open-by-design" class="band hl-section" aria-labelledby="heading-open-by-design">
    <div class="band-inner show show-flip">
      <div class="show-text">
        <h2 id="heading-open-by-design" class="home-section-title">Open by design</h2>
        <p class="show-lead">
            Pandra is open source under the permissive Apache License 2.0.
            Pandra builds on open standards whenever possible and collaborates with standardization groups to improve the standards agents are built upon.
            Pandra's own standard, the Agent Package, is defined as a transparent, fully documented, and vendor-neutral specification for the benefit of the community.
        </p>
        <div class="show-links">
          <a class="show-link" href="/design-principles#10-standards-before-new-formats">Design principles</a>
          <a class="show-link" href="/reference/agent-package">Agent Package docs</a>
        </div>
      </div>
      <figure class="hl-card-box hl-manifest" aria-label="Open standards Pandra builds on">
        <div class="hl-manifest-head"><PandraSymbol /><span>Open standards</span></div>
        <ul class="hl-standards-grid">
          <li v-for="name in standards" :key="name">{{ name }}</li>
        </ul>
      </figure>
    </div>
  </section>

  <ClosingCta />
</template>
