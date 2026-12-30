import assert from 'node:assert/strict'
import test from 'node:test'

import {
  bytesToQuotaDraft,
  convertQuotaUnit,
  parseQuotaDraft,
} from '../../src/components/admin/adminQuota.js'

const KB = 1024
const MB = 1024 * 1024
const GB = 1024 * 1024 * 1024

test('bytesToQuotaDraft preserves exact byte values without rounding small quotas to 0', () => {
  const oddBytes = 419430 // ~409.6 KB (~0.4 MB)
  const draft = bytesToQuotaDraft(oddBytes, { defaultUnit: 'MB', allowNull: true })
  const back = parseQuotaDraft(draft.value, draft.unit, { allowEmpty: true })
  assert.equal(back.ok, true)
  assert.equal(back.bytes, oddBytes)
  assert.notEqual(draft.value, '0')

  const halfMeg = Math.round(1.5 * MB)
  const halfDraft = bytesToQuotaDraft(halfMeg)
  assert.equal(halfDraft.unit, 'MB')
  assert.equal(halfDraft.value, '1.5')

  const fiveHundred = 500 * MB
  assert.deepEqual(bytesToQuotaDraft(fiveHundred), { value: '500', unit: 'MB' })

  const twoGig = 2 * GB
  assert.deepEqual(bytesToQuotaDraft(twoGig), { value: '2048', unit: 'MB' })

  const exactKb = 256 * KB
  assert.deepEqual(bytesToQuotaDraft(exactKb), { value: '256', unit: 'KB' })

  assert.deepEqual(bytesToQuotaDraft(null, { allowNull: true }), { value: '', unit: 'MB' })
  assert.deepEqual(bytesToQuotaDraft(0, { allowNull: true }), { value: '0', unit: 'MB' })
})

test('parseQuotaDraft rejects invalid, negative, fractional bytes, and underflowing tiny positives', () => {
  assert.equal(parseQuotaDraft('-5', 'MB').ok, false)
  assert.equal(parseQuotaDraft('abc', 'MB').ok, false)
  assert.equal(parseQuotaDraft('1.5', 'B').ok, false)
  assert.equal(parseQuotaDraft('', 'MB', { allowEmpty: false }).ok, false)
  assert.deepEqual(parseQuotaDraft('', 'MB', { allowEmpty: true }), { ok: true, bytes: null })
  assert.deepEqual(parseQuotaDraft('0', 'MB'), { ok: true, bytes: 0 })

  // 0.0000001 MB would round to 0 bytes (unlimited) — MUST be rejected
  const tiny = parseQuotaDraft('0.0000001', 'MB')
  assert.equal(tiny.ok, false)

  // Valid decimal MB / GB (base 1024)
  assert.deepEqual(parseQuotaDraft('0.5', 'MB'), { ok: true, bytes: 512 * KB })
  assert.deepEqual(parseQuotaDraft('2', 'GB'), { ok: true, bytes: 2 * GB })
})

test('convertQuotaUnit converts accurately across units without clearing small values', () => {
  assert.equal(convertQuotaUnit('1', 'GB', 'MB'), '1024')
  assert.equal(convertQuotaUnit('512', 'KB', 'MB'), '0.5')
  assert.equal(convertQuotaUnit('419430', 'B', 'MB'), '0.4')
  assert.equal(convertQuotaUnit('0', 'MB', 'GB'), '0')
})
