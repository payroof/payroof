import { existsSync, statSync } from 'node:fs'
import { basename, dirname, relative, resolve } from 'node:path'
import type { MarkdownOptions } from 'vitepress'

type Markdown = Parameters<NonNullable<MarkdownOptions['config']>>[0]
type State = Parameters<Parameters<Markdown['core']['ruler']['push']>[1]>[0]

const DOCS = resolve(import.meta.dirname, '..')
const ROOT = resolve(DOCS, '..')
const METHOD = /^(GET|PUT|POST|PATCH|DELETE)(?: (.+))?$/

/** Links that leave `docs/` work in the repository; on the site they open the file on GitHub. */
function repositoryLink(href: string, page: string, repository: string): string {
  if (/^([a-z]+:|\/|#)/i.test(href)) return href
  const [path, hash] = href.split('#')
  // The changelog is written for the repository's root and included from there.
  const included = basename(page) === 'changelog.md'
  const target = resolve(included ? ROOT : dirname(page), path)
  if (!relative(DOCS, target).startsWith('..')) {
    return included ? `/${relative(DOCS, target)}${hash ? `#${hash}` : ''}` : href
  }
  if (!existsSync(target)) throw new Error(`${relative(ROOT, page)}: no such file: ${href}`)
  const kind = statSync(target).isDirectory() ? 'tree' : 'blob'
  return `${repository}/${kind}/main/${relative(ROOT, target)}${hash ? `#${hash}` : ''}`
}

function badge(state: State, method: string) {
  const token = new state.Token('html_inline', '', 0)
  token.content = `<span class="method ${method.toLowerCase()}">${method}</span> `
  return token
}

/** Rewrites repository links and marks HTTP methods in tables. */
export function extendMarkdown(repository: string) {
  return (md: Markdown) => {
    md.core.ruler.push('payroof', (state) => {
      const page: string = state.env.realPath ?? state.env.path
      state.tokens.forEach((token, i) => {
        if (token.type !== 'inline') return
        const cell = state.tokens[i - 1]?.type === 'td_open'
        const [whole] = (cell && token.content.match(/^[A-Z]+$/) && token.content.match(METHOD)) || []
        if (whole) token.children = [badge(state, whole)]
        if (cell) token.children = token.children?.flatMap((child) => {
          const [, method, route] = (child.type === 'code_inline' && child.content.match(METHOD)) || []
          if (!route) return [child]
          child.content = route
          return [badge(state, method), child]
        }) ?? null
        for (const child of token.children ?? []) {
          const href = child.type === 'link_open' && child.attrGet('href')
          if (href) child.attrSet('href', repositoryLink(href, page, repository))
        }
      })
    })
  }
}
