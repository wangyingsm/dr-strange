// Formatting for the Runs view's comparison, kept apart from the component so it is testable.

import { authHeaders } from './rpc.js'

/** A side's selector as a person reads it. */
export function sideLabel(side) {
  return side?.selector ? side.selector : 'every run'
}

/** A tally as `passed/runs pct%`, or `0/0` for none. */
export function rateText(t) {
  if (!t?.runs) return '0/0'
  return `${t.passed}/${t.runs} ${Math.round((t.passed / t.runs) * 100)}%`
}

/** What a fork's branches led to, in words; empty when no run of it was checked. */
export function forkOutcome(fork) {
  if (fork.spread > 0) return 'leading to different outcomes'
  return fork.branches.some((b) => b.checks.length) ? 'leading to the same outcomes' : ''
}

/** One check's tally over a branch, as `name passed/runs pct%`. */
export function checkText(check) {
  return `${check.name}${check.judge ? ' (judge)' : ''} ${rateText(check.tally)}`
}

/** A number with an explicit sign and one decimal. */
export function signed(n) {
  const r = Math.round(n * 10) / 10
  return `${r >= 0 ? '+' : '−'}${Math.abs(r).toFixed(1)}`
}

/** A cost row's interval of B − A, or why there is none. */
export function intervalText(row, minRuns = 5) {
  if (!row.interval) return `needs ${minRuns} runs a side`
  const [low, high] = row.interval
  return `[${signed(low)}, ${signed(high)}]`
}

/** Asks the server to compare two sides of a runs plane; resolves to `{report}` or `{note}`. */
export async function compareRuns({ plane, a, vs, task }, fetchFn = fetch) {
  const res = await fetchFn('/runs/compare', {
    method: 'POST',
    headers: authHeaders({ 'content-type': 'application/json' }),
    body: JSON.stringify({ plane, a, vs, ...(task ? { task } : {}) }),
  })
  if (!res.ok) throw new Error((await res.text()) || `compare failed (${res.status})`)
  return res.json()
}
