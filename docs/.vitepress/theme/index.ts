import DefaultTheme from 'vitepress/theme-without-fonts'
import type { Theme } from 'vitepress'
import { h } from 'vue'
// The standard file carries Mona Sans's width axis, which the headings use.
import '@fontsource-variable/mona-sans/standard.css'
import '@fontsource-variable/geist-mono'
import './style.css'
import StatusBanner from './components/StatusBanner.vue'
import PageActions from './components/PageActions.vue'
import IntroVideo from './components/IntroVideo.vue'
import HeroHarnesses from './components/HeroHarnesses.vue'
import HomeSections from './components/HomeSections.vue'
import Mermaid from './components/Mermaid.vue'
// The diagrams a guide page names on a "<!-- diagram: NAME -->" line;
// config.mts's pageDiagrams lists the same names.
import OverviewDiagram from './components/OverviewDiagram.vue'
import LockBuildDiagram from './components/LockBuildDiagram.vue'
import ShareDiagram from './components/ShareDiagram.vue'
import RunDiagram from './components/RunDiagram.vue'
import GuildMembersDiagram from './components/GuildMembersDiagram.vue'
import QuestDiagram from './components/QuestDiagram.vue'
import TargetDiagram from './components/TargetDiagram.vue'
import CredentialDiagram from './components/CredentialDiagram.vue'
import SecretPathsDiagram from './components/SecretPathsDiagram.vue'
import HarnessDiagram from './components/HarnessDiagram.vue'
import ContainerDiagram from './components/ContainerDiagram.vue'
import SessionDiagram from './components/SessionDiagram.vue'
import VmDiagram from './components/VmDiagram.vue'

export default {
  extends: DefaultTheme,
  Layout: () =>
    h(DefaultTheme.Layout, null, {
      'layout-top': () => h(StatusBanner),
      'layout-bottom': () => h(Mermaid),
      'home-hero-image': () => h(IntroVideo),
      'home-hero-after': () => h(HeroHarnesses),
      'home-features-after': () => h(HomeSections),
    }),
  enhanceApp({ app }) {
    app.component('PageActions', PageActions)
    app.component('OverviewDiagram', OverviewDiagram)
    app.component('LockBuildDiagram', LockBuildDiagram)
    app.component('ShareDiagram', ShareDiagram)
    app.component('RunDiagram', RunDiagram)
    app.component('GuildMembersDiagram', GuildMembersDiagram)
    app.component('QuestDiagram', QuestDiagram)
    app.component('TargetDiagram', TargetDiagram)
    app.component('CredentialDiagram', CredentialDiagram)
    app.component('SecretPathsDiagram', SecretPathsDiagram)
    app.component('HarnessDiagram', HarnessDiagram)
    app.component('ContainerDiagram', ContainerDiagram)
    app.component('SessionDiagram', SessionDiagram)
    app.component('VmDiagram', VmDiagram)
  },
} satisfies Theme
