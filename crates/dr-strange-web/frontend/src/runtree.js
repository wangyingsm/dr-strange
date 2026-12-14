/**
 * Runs: one task's recorded runs as the tree they share.
 *
 * A runs plane keys every message by its content and its parent, so runs that
 * said the same thing share a node and the tree forks where they first differ.
 * Each run's own hops are `NEXT` edges carrying its key in `run`. This module
 * turns a task's nodes and edges, as `plane.cypher` returns them, into that
 * tree; the view only draws it.
 */
import { unwrap } from './wires.js'

/** The runs plane beside `plane`: itself when it is one, else `<plane>_runs`. */
export function runsPlaneOf(plane) {
  if (!plane) return null
  return plane.endsWith('_runs') ? plane : `${plane}_runs`
}

/** A media block as `[type size]` or `[type link]`, never its bytes. */
export function mediaLabel(b) {
  const what = b?.mime ?? b?.kind ?? 'media'
  if (b?.link) return `[${what} ${b.link}]`
  const n = b?.bytes ?? 0
  const size = n < 1024 ? `${n} B` : n < 1048576 ? `${Math.ceil(n / 1024)} KB` : `${(n / 1048576).toFixed(1)} MB`
  return `[${what} ${size}]`
}

/** A message's content blocks as one line: text, `tool(input)`, `→ result` or `[media]`. */
export function preview(content, max = 160) {
  let blocks
  try {
    blocks = JSON.parse(unwrap(content) ?? '[]')
  } catch {
    blocks = [{ type: 'text', text: String(unwrap(content) ?? '') }]
  }
  const parts = (Array.isArray(blocks) ? blocks : []).map((b) => {
    if (b?.type === 'tool_use') return `${b.name}(${JSON.stringify(b.input ?? {})})`
    if (b?.type === 'tool_result') {
      const body = typeof b.content === 'string' ? b.content : JSON.stringify(b.content)
      const media = (b.media ?? []).map((m) => ` ${mediaLabel(m)}`).join('')
      return `${b.error ? '✗' : '→'} ${body}${media}`
    }
    if (b?.type === 'media') return mediaLabel(b)
    return b?.text ?? ''
  })
  const line = parts.join(' · ').replace(/\s+/g, ' ').trim()
  return line.length > max ? `${line.slice(0, max - 1)}…` : line
}

/** Where a run's code stood: `@ sha`, `@ base+dirty`, `(by hand)` beside a rev, or ''. */
export function stampOf(props) {
  const p = (k) => unwrap(props?.[k]) ?? null
  const rev = p('rev')
  const base = p('base')
  if (rev) return `@ ${rev.slice(0, 7)}${p('rev_by') === 'hand' ? ' (by hand)' : ''}`
  if (base) return `@ ${base.slice(0, 7)}+dirty`
  return ''
}

/** A run's name as a reader knows it: the declared name or the session. */
export function runName(run) {
  return unwrap(run.properties?.session) ?? run.external_key ?? `#${run.id}`
}

/**
 * The keys of the runs served any recorded answer: those marked `served:
 * replay`, and, for a run recorded before runs were marked, those with a hop
 * so marked among `edges`. Such a run is a copy, not a sample of the model.
 */
export function replayedRuns(runs, edges) {
  const out = new Set()
  for (const r of runs ?? []) {
    if (unwrap(r.properties?.served) === 'replay') out.add(r.external_key)
  }
  for (const e of edges ?? []) {
    if (unwrap(e.properties?.served) === 'replay') out.add(unwrap(e.properties?.run))
  }
  return out
}

/**
 * The tree rooted at `taskId`, from the task's nodes and the `NEXT` edges of
 * its runs. Every node says which runs passed through it and, per run, the
 * properties of the hop that reached it. Returns `{ root, forks, missing }`:
 * `forks` counts the nodes where runs part, `missing` the edges naming a node
 * the answer did not hold.
 */
export function buildTree(taskId, nodes, edges) {
  const byId = new Map()
  for (const n of nodes ?? []) {
    const kind = n.labels?.[0] ?? ''
    byId.set(n.id, {
      id: n.id,
      kind,
      role: unwrap(n.properties?.role) ?? kind.toLowerCase(),
      text:
        kind === 'Task'
          ? unwrap(n.properties?.text) ?? ''
          : kind === 'Env'
            ? envLine(n.properties)
            : preview(n.properties?.content),
      content: unwrap(n.properties?.content) ?? null,
      runs: [],
      hops: new Map(),
      children: [],
    })
  }
  const root = byId.get(taskId)
  if (!root) return { root: null, forks: 0, missing: 0 }
  let missing = 0
  const childIds = new Map()
  for (const e of edges ?? []) {
    const src = byId.get(e.src)
    const dst = byId.get(e.dst)
    if (!src || !dst) {
      missing++
      continue
    }
    const run = unwrap(e.properties?.run)
    if (run != null) {
      if (!dst.hops.has(run)) dst.runs.push(run)
      dst.hops.set(run, e.properties ?? {})
      if (src === root && !root.runs.includes(run)) root.runs.push(run)
    }
    const kids = childIds.get(src.id) ?? new Set()
    kids.add(dst.id)
    childIds.set(src.id, kids)
  }
  let forks = 0
  const seen = new Set([root.id])
  const stack = [root]
  while (stack.length) {
    const node = stack.pop()
    const kids = [...(childIds.get(node.id) ?? [])]
      .filter((id) => !seen.has(id))
      .map((id) => byId.get(id))
      .sort((a, b) => b.runs.length - a.runs.length || a.id - b.id)
    for (const k of kids) seen.add(k.id)
    node.children = kids
    if (kids.length > 1) forks++
    stack.push(...kids)
  }
  return { root, forks, missing }
}

/** An environment's one line: its tool count and the start of its system prompt. */
function envLine(props) {
  let tools = []
  try {
    tools = JSON.parse(unwrap(props?.tools) ?? '[]')
  } catch {
    tools = []
  }
  const system = String(unwrap(props?.system) ?? '').replace(/\s+/g, ' ').trim()
  const head = `${tools.length} tool${tools.length === 1 ? '' : 's'}`
  return system ? `${head} · ${system.length > 120 ? `${system.slice(0, 119)}…` : system}` : head
}
