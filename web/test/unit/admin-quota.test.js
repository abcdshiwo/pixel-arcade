import assert from 'node:assert/strict'
import test from 'node:test'

import {
  bytesToQuotaDraft,
  convertQuotaUnit,
  parseQuotaDraft,
} from '../../src/components/admin/adminQuota.js'

const KIB = 1024
const MIB = 1024 * 1024
const GIB = 1024 * 1024 * 1024

test('bytesToQuotaDraft preserves exact byte values without rounding small quotas to 0', () => {
  const oddBytes = 419430 // ~409.6 KiB (~0.4 MiB)
  const draft = bytesToQuotaDraft(oddBytes, { defaultUnit: 'MiB', allowNull: true })
  const back = parseQuotaDraft(draft.value, draft.unit, { allowEmpty: true })
  assert.equal(back.ok, true)
  assert.equal(back.bytes, oddBytes)
  assert.notEqual(draft.value, '0')

  const halfMeg = Math.round(1.5 * MIB)
  const halfDraft = bytesToQuotaDraft(halfMeg)
  assert.equal(halfDraft.unit, 'MiB')
  assert.equal(halfDraft.value, '1.5')

  const fiveHundred = 500 * MIB
  assert.deepEqual(bytesToQuotaDraft(fiveHundred), { value: '500', unit: 'MiB' })

  const twoGig = 2 * GIB
  assert.deepEqual(bytesToQuotaDraft(twoGig), { value: '2048', unit: 'MiB' })

  const exactKib = 256 * KIB
  assert.deepEqual(bytesToQuotaDraft(exactKib), { value: '256', unit: 'KiB' })

  assert.deepEqual(bytesToQuotaDraft(null, { allowNull: true }), { value: '', unit: 'MiB' })
  assert.deepEqual(bytesToQuotaDraft(0, { allowNull: true }), { value: '0', unit: 'MiB' })
})

test('parseQuotaDraft rejects invalid, negative, fractional bytes, and underflowing tiny positives', () => {
  assert.equal(parseQuotaDraft('-5', 'MiB').ok, false)
  assert.equal(parseQuotaDraft('abc', 'MiB').ok, false)
  assert.equal(parseQuotaDraft('1.5', 'B').ok, false)
  assert.equal(parseQuotaDraft('', 'MiB', { allowEmpty: false }).ok, false)
  assert.deepEqual(parseQuotaDraft('', 'MiB', { allowEmpty: true }), { ok: true, bytes: null })
  assert.deepEqual(parseQuotaDraft('0', 'MiB'), { ok: true, bytes: 0 })

  // 0.0000001 MiB would round to 0 bytes (unlimited) — MUST be rejected
  const tiny = parseQuotaDraft('0.0000001', 'MiB')
  assert.equal(tiny.ok, false)

  // Valid decimal MiB
  assert.deepEqual(parseQuotaDraft('0.5', 'MiB'), { ok: true, bytes: 512 * KIB })
  assert.deepEqual(parseQuotaDraft('2', 'GiB'), { ok: true, bytes: 2 * GIB })
})

test('convertQuotaUnit converts accurately across units without clearing small values', () => {
  assert.equal(convertQuotaUnit('1', 'GiB', 'MiB'), '1024')
  assert.equal(convertQuotaUnit('512', 'KiB', 'MiB'), '0.5')
  assert.equal(convertQuotaUnit('419430', 'B', 'MiB'), '0.4')
  assert.equal(convertQuotaUnit('0', 'MiB', 'GiB'), '0')
})
