<script setup lang="ts">
import { ref } from 'vue'
import { useLoop } from '../loop'

// A build and a run of the container guide's Dockerfile, typed out line by
// line: the agent is prepared while the image builds, and the key arrives
// only with `docker run`. The output lines are the ones `pandra sync` prints;
// the harness it installs is the one bright line.
type Line = { kind: 'cmd' | 'cont' | 'step' | 'out' | 'key' | 'done'; text: string; at: number }
const lines: Line[] = [
  { kind: 'cmd', text: 'docker build -t reviewer .', at: 0 },
  { kind: 'step', text: 'RUN pandra sync --no-install-project --harness claude-code', at: 1 },
  { kind: 'out', text: 'Fetched 3 sources (2 cached)', at: 2 },
  { kind: 'key', text: 'Installed claude-code 2.1.317', at: 2 },
  { kind: 'step', text: 'RUN pandra sync --harness claude-code', at: 3 },
  { kind: 'out', text: 'Prepared reviewer 1.2.0', at: 4 },
  { kind: 'done', text: 'naming to docker.io/library/reviewer', at: 5 },
  { kind: 'cmd', text: 'docker run --rm -v "$PWD:/work" -e ANTHROPIC_API_KEY \\', at: 6 },
  { kind: 'cont', text: '    reviewer --workspace /work --prompt "Review the changes."', at: 6 },
]

const el = ref<HTMLElement | null>(null)
const { step } = useLoop(el, [900, 700, 900, 700, 900, 1100, 4500])
</script>

<template>
  <figure ref="el" class="id">
    <div class="id-term">
      <div class="id-term-head" aria-hidden="true">Terminal</div>
<pre><code><span v-for="(l, i) in lines" :key="i" class="id-line" :class="[`id-${l.kind}`, { 'is-shown': step >= l.at }]"><template v-if="l.kind === 'cmd'"><span class="id-p">$ </span></template><template v-else-if="l.kind === 'step' || l.kind === 'done'"><span class="id-m"> => </span></template><template v-else-if="l.kind === 'out' || l.kind === 'key'"><span class="id-m">    </span></template>{{ l.text }}{{ '\n' }}</span></code></pre>
    </div>
    <figcaption class="id-caption">
      Pandra installed the harness during the build, so the image holds it beside the prepared agent. The API key
      arrives only with <code>docker run</code>.
    </figcaption>
  </figure>
</template>
