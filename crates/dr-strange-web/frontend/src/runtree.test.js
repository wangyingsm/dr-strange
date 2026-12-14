import { describe, expect, test } from 'bun:test'
import { buildTree, preview, replayedRuns, runName, runsPlaneOf, stampOf } from './runtree.js'

const node = (id, label, properties) => ({ id, labels: [label], properties })
const msg = (id, role, blocks) => node(id, 'Msg', { role, content: JSON.stringify(blocks) })
const next = (src, dst, run, extra = {}) => ({ src, dst, type: 'NEXT', properties: { run, ...extra } })

describe('a message on one line', () => {
  test('text, a tool call and its result', () => {
    expect(preview(JSON.stringify([{ type: 'text', text: 'read\n  a' }]))).toBe('read a')
    expect(preview(JSON.stringify([{ type: 'tool_use', name: 'read', input: { path: 'a' } }]))).toBe(
      'read({"path":"a"})',
    )
    expect(preview(JSON.stringify([{ type: 'tool_result', content: 'A', error: false }]))).toBe('→ A')
    expect(preview(JSON.stringify([{ type: 'tool_result', content: { x: 1 }, error: true }]))).toBe('✗ {"x":1}')
  })

  test('media by type and size, never its bytes', () => {
    const png = { type: 'media', kind: 'image', mime: 'image/png', bytes: 412 * 1024, data: 'AAAA' }
    expect(preview(JSON.stringify([{ type: 'text', text: 'see' }, png]))).toBe('see · [image/png 412 KB]')
    const shot = { type: 'tool_result', content: 'shot', media: [{ ...png, bytes: 3 * 1048576 }] }
    expect(preview(JSON.stringify([shot]))).toBe('→ shot [image/png 3.0 MB]')
    expect(preview(JSON.stringify([{ type: 'media', kind: 'fileData', link: 'gs://v' }]))).toBe('[fileData gs://v]')
  })

  test('long text is cut, and content that is not JSON is shown as it is', () => {
    expect(preview(JSON.stringify([{ type: 'text', text: 'x'.repeat(200) }]), 10)).toBe(`${'x'.repeat(9)}…`)
    expect(preview('plain words')).toBe('plain words')
    expect(preview({ $desc: 'd', $value: JSON.stringify([{ type: 'text', text: 'hi' }]) })).toBe('hi')
  })
})

describe('a run named and placed', () => {
  test('a rev, a rev set by hand, a dirty base, nothing', () => {
    expect(stampOf({ rev: 'abcdef0123', base: 'x' })).toBe('@ abcdef0')
    expect(stampOf({ rev: 'abcdef0123', rev_by: 'hand' })).toBe('@ abcdef0 (by hand)')
    expect(stampOf({ base: '0123456789', tree: 't' })).toBe('@ 0123456+dirty')
    expect(stampOf({})).toBe('')
  })

  test('the session names a run, else its key', () => {
    expect(runName({ id: 1, external_key: 'run:proxy:x', properties: { session: 'x' } })).toBe('x')
    expect(runName({ id: 1, external_key: 'run:proxy:x', properties: {} })).toBe('run:proxy:x')
  })

  test('the runs plane beside a code plane, or the plane itself', () => {
    expect(runsPlaneOf('demo')).toBe('demo_runs')
    expect(runsPlaneOf('demo_runs')).toBe('demo_runs')
    expect(runsPlaneOf(null)).toBeNull()
  })
})

describe('the tree a task’s runs share', () => {
  const nodes = [
    node(1, 'Task', { text: 'read a' }),
    node(2, 'Env', { system: 'be brief', tools: '["read"]' }),
    msg(3, 'user', [{ type: 'text', text: 'read a' }]),
    msg(4, 'assistant', [{ type: 'tool_use', name: 'read', input: { path: 'a' } }]),
    msg(5, 'assistant', [{ type: 'text', text: 'I cannot' }]),
    msg(6, 'tool', [{ type: 'tool_result', content: 'A' }]),
  ]
  const edges = [
    next(1, 2, 'r1'),
    next(2, 3, 'r1'),
    next(3, 4, 'r1', { model: 'm1' }),
    next(4, 6, 'r1'),
    next(1, 2, 'r2'),
    next(2, 3, 'r2'),
    next(3, 5, 'r2', { model: 'm2' }),
    next(1, 2, 'r3'),
    next(2, 3, 'r3'),
    next(3, 4, 'r3', { model: 'm1' }),
  ]

  test('shared prefixes are one path, and the tree forks where runs differ', () => {
    const { root, forks, missing } = buildTree(1, nodes, edges)
    expect(root.text).toBe('read a')
    expect(root.runs).toEqual(['r1', 'r2', 'r3'])
    const env = root.children[0]
    expect(env.text).toBe('1 tool · be brief')
    const user = env.children[0]
    expect(user.runs).toEqual(['r1', 'r2', 'r3'])
    expect(user.children.map((c) => c.id)).toEqual([4, 5])
    expect(forks).toBe(1)
    expect(missing).toBe(0)
  })

  test('each node holds the hop each run reached it by', () => {
    const { root } = buildTree(1, nodes, edges)
    const [call, refusal] = root.children[0].children[0].children
    expect(call.runs).toEqual(['r1', 'r3'])
    expect(call.hops.get('r1').model).toBe('m1')
    expect(refusal.hops.get('r2').model).toBe('m2')
    expect(call.children[0].runs).toEqual(['r1'])
  })

  test('an edge to a node the answer lacks is counted, not drawn', () => {
    const { root, missing } = buildTree(1, nodes, [...edges, next(6, 99, 'r1')])
    expect(missing).toBe(1)
    expect(root.children[0].children[0].children[0].children[0].children).toEqual([])
  })

  test('no such task is no tree', () => {
    expect(buildTree(42, nodes, edges)).toEqual({ root: null, forks: 0, missing: 0 })
  })
})

describe('a replayed run', () => {
  const run = (key, served) => ({ id: key, external_key: key, properties: served ? { served } : {} })
  test('is marked on the run, or, recorded before runs were marked, on a hop', () => {
    const runs = [run('live', 'live'), run('copy', 'replay'), run('old')]
    const hops = [next(1, 2, 'old'), next(2, 3, 'old', { served: 'replay' }), next(1, 2, 'live', { served: 'live' })]
    expect([...replayedRuns(runs, hops)].sort()).toEqual(['copy', 'old'])
    expect([...replayedRuns(runs, [])]).toEqual(['copy'])
  })
})
