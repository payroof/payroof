import { defineConfig } from 'vitepress'
import { extendMarkdown } from './markdown'

const repository = 'https://github.com/payroof/payroof'
const site = 'https://payroof.github.io/payroof/'

export default defineConfig({
  title: 'Payroof',
  description: 'Accept crypto payments on EVM chains without handing over a spending key.',
  lang: 'en',
  base: '/payroof/',
  cleanUrls: true,
  lastUpdated: true,
  sitemap: { hostname: site },
  head: [
    ['link', { rel: 'icon', type: 'image/svg+xml', href: '/payroof/logo.svg' }],
    ['meta', { property: 'og:type', content: 'website' }],
    ['meta', { property: 'og:site_name', content: 'Payroof' }],
  ],
  transformPageData(page) {
    const path = page.relativePath.replace(/(^|\/)index\.md$/, '$1').replace(/\.md$/, '')
    page.frontmatter.head ??= []
    page.frontmatter.head.push(
      ['link', { rel: 'canonical', href: site + path }],
      ['meta', { property: 'og:title', content: page.title }],
      ['meta', { property: 'og:description', content: page.description }],
    )
  },
  markdown: { config: extendMarkdown(repository) },
  themeConfig: {
    logo: '/logo.svg',
    outline: [2, 3],
    search: { provider: 'local' },
    nav: [
      { text: 'Guide', link: '/getting-started', activeMatch: '/(getting-started|webhooks)' },
      { text: 'HTTP API', link: '/http-api' },
      { text: 'Run a server', link: '/configuration', activeMatch: '/(configuration|operations)' },
      {
        text: 'Projects',
        items: [
          { text: 'Stor', link: 'https://payroof.github.io/stor/' },
          { text: 'Wallet', link: 'https://payroof.github.io/wallet/' },
          { text: 'Roofer', link: 'https://payroof.github.io/roofer/' },
        ],
      },
    ],
    sidebar: [
      {
        text: 'Take payments',
        items: [
          { text: 'Getting started', link: '/getting-started' },
          { text: 'Webhooks', link: '/webhooks' },
          { text: 'HTTP API', link: '/http-api' },
        ],
      },
      {
        text: 'Run a server',
        items: [
          { text: 'Configuration', link: '/configuration' },
          { text: 'Operations', link: '/operations' },
        ],
      },
      {
        text: 'Understand it',
        items: [
          { text: 'Architecture', link: '/architecture' },
          { text: 'Deposit contracts', link: '/contracts' },
          { text: 'Contract review', link: '/contract-review' },
        ],
      },
      {
        text: 'Contribute',
        items: [
          { text: 'Development', link: '/development' },
          { text: 'Changelog', link: '/changelog' },
        ],
      },
    ],
    socialLinks: [{ icon: 'github', link: repository }],
    editLink: { pattern: `${repository}/edit/main/docs/:path`, text: 'Edit this page' },
  },
})
