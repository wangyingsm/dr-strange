import { describe, expect, test } from 'vitest'
import { checkText, compareRuns, forkOutcome, intervalText, rateText, sideLabel, signed } from './compare.js'

describe('compare formatting', () => {
  test('an empty selector is every run', () => {
    expect(sideLabel({ selector: '' })).toBe('every run')
    expect(sideLabel({ selector: 'model=m1' })).toBe('model=m1')
  })

  test('a tally reads as passed over runs with a percentage', () => {
    expect(rateText({ passed: 2, runs: 3 })).toBe('2/3 67%')
    expect(rateText({ passed: 0, runs: 0 })).toBe('0/0')
  })

  test('a difference carries its sign', () => {
    expect(signed(1.25)).toBe('+1.3')
    expect(signed(-0.04)).toBe('+0.0')
    expect(signed(-2)).toBe('−2.0')
  })

  test('a cost without an interval says what it needs', () => {
    expect(intervalText({ interval: null })).toBe('needs 5 runs a side')
    expect(intervalText({ interval: [-1, 2.5] })).toBe('[−1.0, +2.5]')
  })

  test('a fork says whether its branches led apart, and each branch what it led to', () => {
    const checked = { checks: [{ name: 'south', judge: false, tally: { passed: 1, runs: 2 } }, { name: 'right', judge: true, tally: { passed: 2, runs: 2 } }] }
    const unchecked = { checks: [] }
    expect(forkOutcome({ spread: 0.5, branches: [checked] })).toBe('leading to different outcomes')
    expect(forkOutcome({ spread: 0, branches: [checked] })).toBe('leading to the same outcomes')
    expect(forkOutcome({ spread: 0, branches: [unchecked] })).toBe('')
    expect(checkText(checked.checks[0])).toBe('south 1/2 50%')
    expect(checkText(checked.checks[1])).toBe('right (judge) 2/2 100%')
  })
})

describe('compareRuns', () => {
  test('posts both sides and the task, and returns the answer', async () => {
    let sent
    const fake = async (url, init) => {
      sent = { url, body: JSON.parse(init.body) }
      return { ok: true, json: async () => ({ report: { plane: 'p_runs' } }) }
    }
    const out = await compareRuns({ plane: 'p_runs', a: '', vs: 'model=m', task: 'task:1' }, fake)
    expect(sent).toEqual({ url: '/runs/compare', body: { plane: 'p_runs', a: '', vs: 'model=m', task: 'task:1' } })
    expect(out.report.plane).toBe('p_runs')
  })

  test('a refusal is thrown with the server text', async () => {
    const fake = async () => ({ ok: false, status: 400, text: async () => '`fast` is not `key=value`' })
    await expect(compareRuns({ plane: 'p', a: 'fast', vs: '' }, fake)).rejects.toThrow('`fast`')
  })
})
