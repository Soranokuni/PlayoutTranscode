/**
 * Copies the look of Aether into this UI: colour tokens, controls, fonts and
 * icons. One look for the two programs, without a package they both depend on.
 *
 *   node scripts/sync-aether.mjs                 copy again from the pinned commit
 *   node scripts/sync-aether.mjs --to <commit>   move the pin, then copy
 *   node scripts/sync-aether.mjs --check         fail when a copied file was edited here
 *
 * `--from <folder>` reads a local clone of Aether instead of GitHub. `--check`
 * also says, without failing, when Aether has moved on: its next change must
 * not turn the build of this repository red.
 */
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const PIN = join(ROOT, 'src/aether/source.json')
const REPO = 'Soranokuni/PlayOutVue'

/** Themes this UI offers. Aether has four more. */
const TOKEN_BLOCKS = [
  /^:root, \.dark-theme$/,
  /^\.light-theme$/,
  /^:root$/,
  /^:root, body$/,
  /^:root, \[data-ui-scale="comfortable"\], \.scale-comfortable$/,
]

const FONTS = [
  'Inter-LICENSE.txt',
  'JetBrainsMono-LICENSE.txt',
  'inter-greek-wght-normal.woff2',
  'inter-latin-wght-normal.woff2',
  'jetbrains-mono-greek-400-normal.woff2',
  'jetbrains-mono-greek-500-normal.woff2',
  'jetbrains-mono-greek-700-normal.woff2',
  'jetbrains-mono-latin-400-normal.woff2',
  'jetbrains-mono-latin-500-normal.woff2',
  'jetbrains-mono-latin-700-normal.woff2',
]

const args = process.argv.slice(2)
const option = (name) => (args.includes(name) ? args[args.indexOf(name) + 1] : undefined)
const clone = option('--from')

async function read(commit, path) {
  if (clone) {
    return execFileSync('git', ['-C', clone, 'show', `${commit}:${path}`], { maxBuffer: 1 << 26 })
  }
  const r = await fetch(`https://raw.githubusercontent.com/${REPO}/${commit}/${path}`)
  if (!r.ok) throw new Error(`${path} at ${commit}: HTTP ${r.status}`)
  return Buffer.from(await r.arrayBuffer())
}

/** The rules at the top level of a stylesheet, with their selectors. */
function rules(css) {
  const bare = css.replace(/\/\*[\s\S]*?\*\//g, (c) => c.replace(/[^\n]/g, ' '))
  const out = []
  let depth = 0
  let from = 0
  let open = 0
  for (let i = 0; i < bare.length; i++) {
    if (bare[i] === '{' && depth++ === 0) open = i
    else if (bare[i] === '}' && --depth === 0) {
      const selector = bare.slice(from, open).replace(/\s+/g, ' ').trim()
      out.push({ selector, body: css.slice(open, i + 1) })
      from = i + 1
    }
  }
  return out
}

function tokens(css) {
  const found = rules(css).filter((r) => TOKEN_BLOCKS.some((b) => b.test(r.selector)))
  for (const wanted of TOKEN_BLOCKS) {
    if (!found.some((r) => wanted.test(r.selector))) throw new Error(`No rule matches ${wanted}`)
  }
  return found.map((r) => `${r.selector} ${r.body}\n`).join('\n')
}

async function build(commit) {
  const head = (path) =>
    `/* Copied from ${REPO}, ${path}, by scripts/sync-aether.mjs. Do not edit here. */\n`
  const text = async (path) => (await read(commit, path)).toString('utf8').replace(/\r\n/g, '\n')
  const files = {
    'src/aether/tokens.css': head('src/assets/main.css') + tokens(await text('src/assets/main.css')),
    'src/aether/controls.css': head('src/assets/components.css') + (await text('src/assets/components.css')),
    'src/aether/fonts.css': head('src/assets/fonts.css') + (await text('src/assets/fonts.css')),
    'src/aether/icons.ts': head('src/components/ui/icons.ts') + (await text('src/components/ui/icons.ts')),
  }
  for (const f of FONTS) files[`public/fonts/${f}`] = await read(commit, `public/fonts/${f}`)
  return files
}

const hash = (data) => createHash('sha256').update(data).digest('hex')
/** What git gives back on Windows may have CRLF. */
const normal = (path, data) =>
  /\.(css|ts|txt)$/.test(path) ? data.toString('utf8').replace(/\r\n/g, '\n') : data

const pin = existsSync(PIN) ? JSON.parse(readFileSync(PIN, 'utf8')) : {}
const commit = option('--to') ?? pin.commit
if (!commit) throw new Error('No pinned commit: use --to <commit>')
const files = await build(commit)

if (args.includes('--check')) {
  const changed = Object.entries(files)
    .filter(([path, data]) => {
      const file = join(ROOT, path)
      return !existsSync(file) || hash(normal(path, readFileSync(file))) !== hash(normal(path, Buffer.from(data)))
    })
    .map(([path]) => path)
  if (changed.length) {
    console.error(`Not the same as in Aether ${commit.slice(0, 7)}:\n  ${changed.join('\n  ')}`)
    console.error('Change it in Aether, then: node scripts/sync-aether.mjs --to <commit>')
    process.exit(1)
  }
  console.log(`${Object.keys(files).length} files are the same as in Aether ${commit.slice(0, 7)}`)
  try {
    const now = await build('main')
    const moved = Object.keys(now).filter((p) => hash(now[p]) !== hash(files[p]))
    if (moved.length) console.log(`::warning::Aether has changed ${moved.join(', ')} since ${commit.slice(0, 7)}`)
  } catch (e) {
    console.log(`::warning::Could not compare with the main branch of Aether: ${e.message}`)
  }
} else {
  for (const [path, data] of Object.entries(files)) {
    const file = join(ROOT, path)
    mkdirSync(dirname(file), { recursive: true })
    writeFileSync(file, data)
  }
  writeFileSync(PIN, JSON.stringify({ repo: REPO, commit }, null, 2) + '\n')
  console.log(`Copied ${Object.keys(files).length} files from Aether ${commit.slice(0, 7)}`)
}
