<script>
  import { rpc } from './rpc.js'
  import { unwrap } from './wires.js'
  import { buildTree, replayedRuns, runName, runsPlaneOf, stampOf } from './runtree.js'
  import { checkText, compareRuns, forkOutcome, intervalText, rateText, sideLabel, signed } from './compare.js'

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
  let picked = $state(null)
  let hops = $state([])
  let showReplays = $state(false)
  let truncated = $state(false)
  let focus = $state(null)
  let open = $state(new Set())
  let busy = $state(false)
  let error = $state(null)
  let view = $state('tree')
  let sideA = $state('')
  let sideB = $state('')
  let compared = $state(null)
  let comparing = $state(false)

  let target = $derived(chosen ?? runsPlaneOf(plane))
  let byKey = $derived(new Map(runs.map((r) => [r.external_key, r])))
  let replayed = $derived(replayedRuns(runs, hops))
  let kept = $derived(showReplays ? runs : runs.filter((r) => !replayed.has(r.external_key)))
  let taskReplays = $derived(runs.filter((r) => runTask.get(r.id) === taskId && replayed.has(r.external_key)).length)
  let taskRuns = $derived(kept.filter((r) => runTask.get(r.id) === taskId))
  let tree = $derived(
    picked
      ? buildTree(
          taskId,
          picked,
          showReplays ? hops : hops.filter((e) => !replayed.has(unwrap(e.properties?.run))),
        )
      : null,
  )
  let color = $derived(new Map(taskRuns.map((r, i) => [r.external_key, COLORS[i % COLORS.length]])))
  let shown = $derived(
    tasks
      .map((t) => ({ ...t, count: kept.filter((r) => runTask.get(r.id) === t.id).length }))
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
    picked = null
    hops = []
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
    picked = null
    hops = []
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
      hops = rows
      picked = [task, ...(nodes?.nodes ?? [])]
    } catch (e) {
      error = e.message
    } finally {
      busy = false
    }
  }

  async function runCompare() {
    comparing = true
    error = null
    try {
      const task = tasks.find((t) => t.id === taskId)?.external_key
      compared = await compareRuns({ plane: target, a: sideA, vs: sideB, task })
    } catch (e) {
      compared = null
      error = e.message
    } finally {
      comparing = false
    }
  }

  function toggle(id) {
    const next = new Set(open)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    open = next
  }

  function tokens(p, prefix = '') {
    const n = (k) => Number(unwrap(p?.[prefix + k]) ?? 0)
    return n('input_tokens') + n('output_tokens') + n('cache_read_tokens') + n('cache_write_tokens')
  }

  function replayedCalls(p) {
    return Number(unwrap(p?.replayed_calls) ?? 0)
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
    {#if runsPlanes.includes(target)}
      <div class="views" role="tablist">
        <button role="tab" aria-selected={view === 'tree'} class:active={view === 'tree'} onclick={() => (view = 'tree')}>Tree</button>
        <button role="tab" aria-selected={view === 'compare'} class:active={view === 'compare'} onclick={() => (view = 'compare')}>Compare</button>
      </div>
    {/if}
    {#if error}<p class="error">{error}</p>{/if}
    {#if view === 'compare' && runsPlanes.includes(target)}
      {@render comparePanel()}
    {:else}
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
            {#if replayed.has(r.external_key)}<span class="replay">replay</span>{/if}
            <span>{stampOf(r.properties)}</span>
            <span class="muted">
              {unwrap(r.properties?.calls) ?? 0} calls{#if replayedCalls(r.properties)}, {replayedCalls(r.properties)} replayed{/if}
              · {tokens(r.properties)} tok{#if replayedCalls(r.properties)}, {tokens(r.properties) - tokens(r.properties, 'replayed_')} live{/if}
              · {unwrap(r.properties?.model) ?? '—'}
            </span>
          </button>
        {/each}
      </div>
      <p class="muted summary">
        {taskRuns.length} run{taskRuns.length === 1 ? '' : 's'}, {tree.forks} fork{tree.forks === 1 ? '' : 's'}
        {#if tree.missing}· {tree.missing} hop{tree.missing === 1 ? '' : 's'} to a node not in the answer{/if}
        {#if truncated}· <span class="warn">truncated at {LIMIT}: this tree is not whole</span>{/if}
        {#if taskReplays}
          · {taskReplays} replayed run{taskReplays === 1 ? '' : 's'} {showReplays ? 'shown' : 'left out'}
          <label class="replays"><input type="checkbox" bind:checked={showReplays} /> show replays</label>
        {/if}
      </p>
      <div class="tree">{@render chain(tree.root)}</div>
    {/if}
    {/if}
  </div>
</section>

{#snippet comparePanel()}
  <form class="sides" onsubmit={(e) => { e.preventDefault(); runCompare() }}>
    <label>A <input bind:value={sideA} placeholder="every run — or model=…, since=…, rev=…, dirty=true" /></label>
    <label>B <input bind:value={sideB} placeholder="every run — or model=…, since=…, rev=…, dirty=true" /></label>
    <button type="submit" disabled={comparing}>{comparing ? 'Comparing…' : 'Compare'}</button>
  </form>
  <p class="muted">
    {#if taskId}Within the picked task.{:else}Across every task; pick one on the left to narrow it.{/if}
    Filters are <code>key=value</code> joined by <code>,</code>, and <code>@path=value</code> a request parameter every answer was asked with (<code>@thinking.type=disabled</code>); an empty side is every run but the replayed ones, which <code>served=replay</code> selects.
  </p>
  {#if compared?.note}<pre class="note">{compared.note}</pre>{/if}
  {#if compared?.report}
    {@const r = compared.report}
    <p class="summary">
      <b>A</b> {sideLabel(r.a)} · {r.a.runs} run{r.a.runs === 1 ? '' : 's'}{#if r.a.replays_left_out}, {r.a.replays_left_out} replayed left out{/if}
      &nbsp; <b>B</b> {sideLabel(r.b)} · {r.b.runs} run{r.b.runs === 1 ? '' : 's'}{#if r.b.replays_left_out}, {r.b.replays_left_out} replayed left out{/if}
      {#if r.shared}&nbsp;· {r.shared} on both sides{/if}
    </p>
    {#if !r.a.runs || !r.b.runs}
      <p class="muted">One side has no runs: nothing to compare.</p>
    {:else}
      <h3>Checks <span class="muted">Fisher exact, two-sided</span></h3>
      {#if r.checks.length}
        <table>
          <thead><tr><th>Check</th><th>A</th><th>B</th><th>p</th><th></th></tr></thead>
          <tbody>
            {#each r.checks as c (c.name + c.judge)}
              <tr class:decided={c.decided}>
                <td>{c.name}{#if c.judge} <span class="tag">judge</span>{/if}</td>
                <td>{rateText(c.a)}</td><td>{rateText(c.b)}</td>
                <td>{c.p.toFixed(3)}</td><td>{c.verdict}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
        <p class="muted">No run has been checked: add a <code>[[replay.check]]</code> and run <code>replay check --apply</code>.</p>
      {/if}
      {#each r.unused_judges as j (j.name)}
        <p class="unused">
          <span class="tag">judge</span> {j.name} not used:
          {j.calibration.calibrated ? 'calibrated' : 'uncalibrated'} against {j.calibration.against},
          agreed on {j.calibration.agreed}/{j.calibration.runs} runs,
          κ {j.calibration.kappa == null ? 'n/a' : (Math.abs(j.calibration.kappa) < 0.005 ? 0 : j.calibration.kappa).toFixed(2)}
        </p>
      {/each}

      <h3>First forks <span class="muted">where each task's runs first differ, and what each branch led to</span></h3>
      {#if r.forks.length}
        {#each r.forks as f (f.task.key)}
          <p class="fork-head">
            <code>{f.task.key}</code> {f.task.text}<br />
            <span class="muted">{f.shared} step{f.shared === 1 ? '' : 's'} shared, then {f.branches.length} branches at {f.at}</span>{#if forkOutcome(f)}<span class:muted={f.spread === 0} class:differs={f.spread > 0}>, {forkOutcome(f)}</span>{/if}
          </p>
          <table>
            <thead><tr><th>A</th><th>B</th><th>What changed</th><th>Led to</th></tr></thead>
            <tbody>
              {#each f.branches as b, i (i)}
                <tr>
                  <td>{b.a}</td><td>{b.b}</td><td><code>{b.said}</code></td>
                  <td>
                    {#each b.checks as c, k (k)}{#if k}&nbsp;·&nbsp;{/if}<span class:differs={c.differs}>{checkText(c)}</span>{:else}<span class="muted">no run here has been checked</span>{/each}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/each}
        {#if r.forked > r.forks.length}<p class="muted">… {r.forked - r.forks.length} more task(s) fork</p>{/if}
      {:else}
        <p class="muted">None: no task's runs on both sides differ.</p>
      {/if}

      <h3>Trajectories <span class="muted">{r.distinct} distinct · Fisher, Bonferroni over {r.distinct}</span></h3>
      <table>
        <thead><tr><th>A</th><th>B</th><th>p</th><th>Tools called, step by step</th></tr></thead>
        <tbody>
          {#each r.trajectories as t, i (i)}
            <tr class:decided={t.decided}>
              <td>{t.a}</td><td>{t.b}</td><td>{t.p.toFixed(3)}</td>
              <td>
                <code>{t.shape}</code>
                {#if t.differs_at}<div class="muted step">differs at step {t.differs_at}: <code>{t.step}</code></div>{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if r.distinct > r.trajectories.length}<p class="muted">… {r.distinct - r.trajectories.length} more</p>{/if}

      <h3>Costs <span class="muted">mean · 95% bootstrap interval of B − A</span></h3>
      <table>
        <thead><tr><th></th><th>A</th><th>B</th><th>B − A</th><th>Interval</th></tr></thead>
        <tbody>
          {#each r.costs as c (c.metric)}
            <tr class:decided={c.decided}>
              <td>{c.metric}</td><td>{c.a.toFixed(1)}</td><td>{c.b.toFixed(1)}</td>
              <td>{signed(c.b - c.a)}</td><td>{intervalText(c)}{#if c.interval}&nbsp;{c.decided ? 'decided' : 'undecided'}{/if}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="muted">Decided at p &lt; {r.alpha}; an interval decides when it leaves out 0.</p>
    {/if}
  {/if}
{/snippet}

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
  .views {
    display: flex;
    gap: 4px;
    margin-bottom: 12px;
  }
  .views button {
    padding: 4px 12px;
    border-radius: 6px;
    border: 1px solid var(--border, #333);
    background: transparent;
    color: inherit;
    cursor: pointer;
  }
  .views button.active {
    background: var(--accent-soft, rgba(124, 58, 237, 0.18));
    border-color: var(--accent, #7c3aed);
  }
  .sides {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .sides label {
    display: flex;
    gap: 6px;
    align-items: center;
    flex: 1 1 260px;
  }
  .sides input {
    flex: 1;
    min-width: 0;
  }
  .main table {
    border-collapse: collapse;
    width: 100%;
    margin: 6px 0 4px;
    font-size: 0.9em;
  }
  .main th,
  .main td {
    text-align: left;
    padding: 4px 8px;
    border-bottom: 1px solid var(--border, #333);
    vertical-align: top;
  }
  .main tr.decided td {
    font-weight: 600;
    color: var(--warn, #d97706);
  }
  .main h3 {
    margin: 16px 0 2px;
    font-size: 1em;
  }
  .tag {
    font-size: 0.75em;
    padding: 0 5px;
    border-radius: 4px;
    border: 1px solid var(--accent, #7c3aed);
  }
  .unused {
    font-size: 0.85em;
    opacity: 0.8;
    margin: 4px 0;
  }
  .step {
    margin-top: 2px;
    font-size: 0.85em;
  }
  .fork-head {
    margin: 10px 0 2px;
  }
  .differs {
    color: var(--accent, #7c3aed);
    font-weight: 600;
  }
  pre.note {
    white-space: pre-wrap;
  }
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
  .replay {
    font-size: 0.75em;
    padding: 0 0.35em;
    border: 1px solid currentColor;
    border-radius: 3px;
    opacity: 0.7;
  }
  .replays {
    margin-left: 0.5em;
    white-space: nowrap;
  }
  .count,
  .muted {
    color: var(--muted);
  }
  .main {
    min-width: 0;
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
    overflow-wrap: anywhere;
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
