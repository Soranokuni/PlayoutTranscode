import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { parse, type SFCTemplateBlock } from '@vue/compiler-sfc'
import { afterEach, expect, it } from 'vitest'
import { el } from '../src/i18n/el'
import { en } from '../src/i18n/en'
import { lang, setLang, t } from '../src/i18n'

afterEach(() => setLang('el'))

const holes = (text: string) => [...new Set(text.match(/\{\w+\}/g))].sort().join()
const files = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((f) =>
    f.isDirectory() ? files(join(dir, f.name)) : [join(dir, f.name)],
  )
const sources = files('src').filter((f) => /\.(vue|ts)$/.test(f) && !/src.(i18n|aether)/.test(f))

it('both languages have every key, with the same parameters and forms', () => {
  expect(Object.keys(en).sort()).toEqual(Object.keys(el).sort())
  for (const key of Object.keys(el) as (keyof typeof el)[]) {
    expect(en[key].trim(), key).not.toBe('')
    expect(holes(en[key]), key).toBe(holes(el[key]))
    // "one | many" is chosen by {n}.
    for (const text of [el[key], en[key]]) if (text.includes(' | ')) expect(text, key).toContain('{n}')
  }
})

it('every text is used somewhere', () => {
  const code = sources.map((f) => readFileSync(f, 'utf8')).join('\n')
  // Keys built from a code: `status.${x}`.
  const groups = [...code.matchAll(/`([a-z]+(?:\.[a-z]+)*)[.]?\$\{/gi)].map((m) => m[1]!)
  const unused = Object.keys(el).filter(
    (k) => !code.includes(`'${k}'`) && !groups.some((g) => k.startsWith(g)) && !/^(error|db\.state|status|phase)\./.test(k),
  )
  expect(unused).toEqual([])
})

/** Same in both languages: units, products, and examples of a path. */
const SAME = /^([\s\d.,:/·%()–—-]|ffmpeg|fps|EN|ΕΛ|D:\\media\\\w+)*$/

it('no page has a text of its own', () => {
  const found: string[] = []
  type Node = { type: number; content?: unknown; props?: unknown[]; children?: Node[]; tag?: string }
  const walk = (node: Node, file: string) => {
    if (node.type === 2 && !SAME.test(String(node.content))) found.push(`${file}: ${String(node.content).trim()}`)
    for (const p of (node.props ?? []) as { type: number; name: string; value?: { content: string } }[]) {
      if (p.type === 6 && ['title', 'placeholder', 'aria-label', 'alt', 'label'].includes(p.name) && !SAME.test(p.value?.content ?? '')) {
        found.push(`${file}: ${p.name}="${p.value?.content}"`)
      }
    }
    node.children?.forEach((c) => walk(c, file))
  }
  for (const file of sources.filter((f) => f.endsWith('.vue'))) {
    const template = parse(readFileSync(file, 'utf8')).descriptor.template as SFCTemplateBlock | null
    if (template?.ast) walk(template.ast as unknown as Node, file)
  }
  expect(found).toEqual([])
})

it('starts in Greek, changes at once and remembers', () => {
  expect(lang.value).toBe('el')
  expect(t('nav.settings')).toBe('Ρυθμίσεις')
  setLang('en')
  expect(t('nav.settings')).toBe('Settings')
  expect(document.documentElement.lang).toBe('en')
  expect(localStorage.getItem('playout-transcode.lang')).toBe('en')
})

it('picks one or many, and puts a parameter in as it is', () => {
  expect(t('queue.requeued', { n: 1 })).toBe('Μπήκε 1 στην ουρά')
  expect(t('queue.requeued', { n: 3 })).toBe('Μπήκαν 3 στην ουρά')
  expect(t('lib.askTrash', { name: '$& {n} <b>' })).toContain('«$& {n} <b>»')
})
