<script>
  import { rpc } from './rpc.js'
  import { unwrap } from './wires.js'
  import { buildTree, runName, runsPlaneOf, stampOf } from './runtree.js'

  // `plane` is the app-wide current plane; its runs sit beside it in `<plane>_runs`.
  let { plane } = $props()

  // A ceiling on one answer: a runs plane grows by every call an agent makes,
  // and a task drawn from a truncated answer must say so rather than look whole.
  const LIMIT = 50000
  const COLORS = ['#7c3aed', '#0891b2', '#d97706', '#059669', '#db2777', '#2563eb', '#65a30d', '#dc2626']

  let runsPlanes = $state([])
  let chosen = $state(null)
  let tasks = $state([])
  let runs = $state([])
  let runTask = $state(new Map())
  let filter = $state('')
  let taskId = $state(null)
  let tree = $state(null)
  let truncated = $state(false)
  let focus = $state(null)
  let open = $state(new Set())
  let busy = $state(false)
  let error = $state(null)

  let target = $derived(chosen ?? runsPlaneOf(plane))
  let byKey = $derived(new Map(runs.map((r) => [r.external_key, r])))
  let taskRuns = $derived(runs.filter((r) => runTask.get(r.id) === taskId))
  let color = $derived(new Map(taskRuns.map((r, i) => [r.external_key, COLORS[i % COLORS.length]])))
  let shown = $derived(
    tasks
      .map((t) => ({ ...t, count: runs.filter((r) => runTask.get(r.id) === t.id).length }))
      .filter((t) => !filter || String(unwrap(t.properties?.text) ?? '').toLowerCase().includes(filter.toLowerCase()))
      .sort((a, b) => b.count - a.count || a.id - b.id),
  )

  async function cypher(query, params) {
    return rpc('plane.cypher', { plane: target, query, ...(params ? { params } : {}) })
  }

  async function loadPlanes() {
    try {
      const all = (await rpc('plane.list')) ?? []
      runsPlanes = all.filter((p) => unwrap(p.properties?.kind) === 'runs').map((p) => p.name)
    } catch (e) {
      error = e.message
    }
  }

  async function loadTasks() {
    if (!target || !runsPlanes.includes(target)) {
      tasks = []
      runs = []
      return
    }
    busy = true
    error = null
    taskId = null
    tree = null
    try {
      const [t, r, of] = await Promise.all([
        cypher(`MATCH (t:Task) RETURN t LIMIT ${LIMIT}`),
        cypher(`MATCH (r:Run) RETURN r LIMIT ${LIMIT}`),
        cypher(`MATCH (r:Run)-[o:OF]->(t:Task) RETURN o LIMIT ${LIMIT}`),
      ])
      tasks = t?.nodes ?? []
      runs = r?.nodes ?? []
      runTask = new Map((of?.rows ?? []).map(([e]) => [e.src, e.dst]))
    } catch (e) {
      error = e.message
    } finally {
      busy = false
    }
  }

  async function pick(id) {
    taskId = id
    focus = null
    open = new Set()
    busy = true
    error = null
    try {
      const keys = runs.filter((r) => runTask.get(r.id) === id).map((r) => r.external_key)
      const [edges, nodes] = await Promise.all([
        cypher(`MATCH (a)-[e:NEXT]->(b) WHERE e.run IN $runs RETURN e LIMIT ${LIMIT}`, { runs: keys }),
        cypher(`MATCH (a)-[e:NEXT]->(b) WHERE e.run IN $runs RETURN b LIMIT ${LIMIT}`, { runs: keys }),
      ])
      const rows = (edges?.rows ?? []).map(([e]) => e)
      const task = tasks.find((t) => t.id === id)
      truncated = rows.length >= LIMIT || (nodes?.nodes?.length ?? 0) >= LIMIT
      tree = buildTree(id, [task, ...(nodes?.nodes ?? [])], rows)
    } catch (e) {
      error = e.message
    } finally {
      busy = false
    }
  }

  function toggle(id) {
    const next = new Set(open)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    open = next
  }

  function tokens(p) {
    const n = (k) => Number(unwrap(p?.[k]) ?? 0)
    return n('input_tokens') + n('output_tokens') + n('cache_read_tokens') + n('cache_write_tokens')
  }

  function blocks(content) {
    try {
      return JSON.stringify(JSON.parse(content), null, 2)
    } catch {
      return content ?? ''
    }
  }

  $effect(() => {
    loadPlanes()
  })

  $effect(() => {
    target
    runsPlanes
    loadTasks()
  })
</script>

<section class="runs">
  <aside class="tasks">
    <div class="pick">
      <select value={target} onchange={(e) => (chosen = e.currentTarget.value)} aria-label="Runs plane">
        {#if target && !runsPlanes.includes(target)}<option value={target}>{target}</option>{/if}
        {#each runsPlanes as p (p)}<option value={p}>{p}</option>{/each}
      </select>
      <input placeholder="Filter tasks" bind:value={filter} />
    </div>
    {#if target && !runsPlanes.includes(target)}
      <p class="muted">No runs in “{target}”. Record some with <code>drsg replay</code>, or pick a runs plane above.</p>
    {/if}
    <ul>
      {#each shown as t (t.id)}
        <li>
          <button class:active={t.id === taskId} onclick={() => pick(t.id)}>
            <span class="text">{unwrap(t.properties?.text) || '(no task text)'}</span>
            <span class="count">{t.count} run{t.count === 1 ? '' : 's'}</span>
          </button>
        </li>
      {/each}
    </ul>
  </aside>

  <div class="main">
    {#if error}<p class="error">{error}</p>{/if}
    {#if busy}<p class="muted">Loading…</p>{/if}
    {#if !taskId && !busy}
      <p class="muted">Pick a task to see its runs as one tree: shared turns once, a fork where runs first differ.</p>
    {/if}
    {#if tree?.root}
      <div class="run-legend">
        {#each taskRuns as r (r.id)}
          <button
            class="run"
            class:active={focus === r.external_key}
            style="--c: {color.get(r.external_key)}"
            onclick={() => (focus = focus === r.external_key ? null : r.external_key)}
            title={r.external_key}>
            <span class="dot"></span>
            <b>{runName(r)}</b>
            <span>{stampOf(r.properties)}</span>
            <span class="muted">
              {unwrap(r.properties?.calls) ?? 0} calls · {tokens(r.properties)} tok · {unwrap(r.properties?.model) ?? '—'}
            </span>
          </button>
        {/each}
      </div>
      <p class="muted summary">
        {taskRuns.length} run{taskRuns.length === 1 ? '' : 's'}, {tree.forks} fork{tree.forks === 1 ? '' : 's'}
        {#if tree.missing}· {tree.missing} hop{tree.missing === 1 ? '' : 's'} to a node not in the answer{/if}
        {#if truncated}· <span class="warn">truncated at {LIMIT}: this tree is not whole</span>{/if}
      </p>
      <div class="tree">{@render chain(tree.root)}</div>
    {/if}
  </div>
</section>

{#snippet chain(node)}
  <div class="turn" class:dim={focus && !node.runs.includes(focus)}>
    <button class="head" onclick={() => toggle(node.id)}>
      <span class="role {node.role}">{node.role}</span>
      <span class="line">{node.text || '(empty)'}</span>
      <span class="dots">
        {#each node.runs as r (r)}<span class="dot" style="--c: {color.get(r)}" title={runName(byKey.get(r) ?? { external_key: r })}></span>{/each}
      </span>
    </button>
    {#if open.has(node.id)}
      <div class="detail">
        {#if node.content}<pre>{blocks(node.content)}</pre>{/if}
        {#each node.runs.filter((r) => !focus || r === focus) as r (r)}
          {@const hop = node.hops.get(r) ?? {}}
          {#if unwrap(hop.model) || unwrap(hop.served) || unwrap(hop.rules)}
            <p class="hop">
              <span class="dot" style="--c: {color.get(r)}"></span>
              {runName(byKey.get(r) ?? { external_key: r })}
              {#if unwrap(hop.model)}· {unwrap(hop.model)}{/if}
              {#if unwrap(hop.served)}· {unwrap(hop.served)}{/if}
              {#if tokens(hop)}· {tokens(hop)} tok{/if}
              {#if unwrap(hop.at)}· {unwrap(hop.at)}{/if}
              {#if unwrap(hop.rules)}· rules {unwrap(hop.rules)}{/if}
            </p>
          {/if}
        {/each}
      </div>
    {/if}
  </div>
  {#if node.children.length === 1}
    {@render chain(node.children[0])}
  {:else if node.children.length > 1}
    <div class="fork">
      {#each node.children as child, i (child.id)}
        <div class="branch" class:dim={focus && !child.runs.includes(focus)}>
          <div class="branch-head">branch {i + 1} of {node.children.length} · {child.runs.length} run{child.runs.length === 1 ? '' : 's'}</div>
          {@render chain(child)}
        </div>
      {/each}
    </div>
  {/if}
{/snippet}

<style>
  .runs {
    display: grid;
    grid-template-columns: minmax(220px, 300px) 1fr;
    gap: 16px;
    padding: 16px;
    min-height: 60vh;
  }
  .tasks {
    border-right: 1px solid var(--border);
    padding-right: 12px;
    overflow: auto;
  }
  .pick {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 8px;
  }
  .tasks ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .tasks li button {
    width: 100%;
    display: flex;
    justify-content: space-between;
    gap: 8px;
    text-align: left;
    padding: 6px 8px;
    border: 1px solid transparent;
    border-radius: 6px;
    background: none;
    color: var(--fg);
    cursor: pointer;
  }
  .tasks li button.active {
    border-color: var(--accent);
  }
  .tasks .text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .count,
  .muted {
    color: var(--muted);
  }
  .main {
    overflow: auto;
  }
  .run-legend {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .run {
    display: flex;
    gap: 6px;
    align-items: center;
    padding: 4px 8px;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--panel);
    color: var(--fg);
    cursor: pointer;
  }
  .run.active {
    border-color: var(--c);
    box-shadow: 0 0 0 1px var(--c);
  }
  .dot {
    display: inline-block;
    width: 9px;
    height: 9px;
    border-radius: 50%;
    background: var(--c);
  }
  .dots {
    display: flex;
    gap: 2px;
    flex-shrink: 0;
  }
  .summary {
    margin: 8px 0;
  }
  .warn {
    color: var(--warn-fg, #b45309);
  }
  .turn {
    border-left: 2px solid var(--border);
    padding-left: 8px;
  }
  .turn.dim,
  .branch.dim {
    opacity: 0.35;
  }
  .head {
    width: 100%;
    display: flex;
    gap: 8px;
    align-items: baseline;
    padding: 3px 0;
    background: none;
    border: none;
    color: var(--fg);
    text-align: left;
    cursor: pointer;
  }
  .line {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .role {
    font-size: 11px;
    text-transform: uppercase;
    color: var(--muted);
    min-width: 72px;
  }
  .role.assistant {
    color: var(--accent);
  }
  .role.tool {
    color: var(--ok);
  }
  .detail pre {
    margin: 4px 0;
    padding: 8px;
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 6px;
    white-space: pre-wrap;
    font-size: 12px;
  }
  .hop {
    margin: 2px 0;
    font-size: 12px;
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .fork {
    margin-left: 14px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .branch {
    border: 1px dashed var(--border);
    border-radius: 6px;
    padding: 4px 6px;
  }
  .branch-head {
    font-size: 11px;
    color: var(--muted);
    margin-bottom: 2px;
  }
</style>
