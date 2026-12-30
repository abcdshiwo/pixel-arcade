import assert from 'node:assert/strict'
import test from 'node:test'

import { formatApiError, localizeApiError } from '../../src/api/client.js'
import {
  clearAllRoomSessionData,
  clearRoomSessionData,
  consumeRoomJoinCache,
  consumeRoomReserveToken,
  persistRoomJoinHandoff,
  pruneExpiredRoomSessionData,
  readRoomPassword,
  readRoomReserveToken,
  readRoomTicket,
  roomReserveStorageKey,
  writeRoomPassword,
  writeRoomReserveToken,
  writeRoomTicket,
} from '../../src/utils/roomTicket.js'

function createMemorySessionStorage() {
  const map = new Map()
  return {
    get length() { return map.size },
    key(i) { return [...map.keys()][i] ?? null },
    getItem(k) { return map.has(k) ? map.get(k) : null },
    setItem(k, v) { map.set(k, String(v)) },
    removeItem(k) { map.delete(k) },
    clear() { map.clear() },
  }
}

async function withSessionStorage(fn) {
  const prev = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage')
  const store = createMemorySessionStorage()
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: store })
  try {
    return await fn(store)
  } finally {
    if (prev) Object.defineProperty(globalThis, 'sessionStorage', prev)
    else delete globalThis.sessionStorage
  }
}

test('roomTicket normalizes room codes, stores handoff data, and consumes reserve/join-cache', async () => {
  await withSessionStorage((store) => {
    persistRoomJoinHandoff('ab12cd', {
      room: { code: 'AB12CD', romId: 7 },
      ticket: 'hmac-tkt-1',
      pw: 'secret',
      reserveToken: 'resv-1',
    })
    assert.equal(store.getItem('room:AB12CD:ticket'), 'hmac-tkt-1')
    assert.equal(store.getItem('room:AB12CD:pw'), 'secret')
    assert.equal(store.getItem(roomReserveStorageKey('ab12cd')), 'resv-1')
    assert.equal(readRoomTicket('AB12CD'), 'hmac-tkt-1')
    assert.equal(readRoomPassword('ab12cd'), 'secret')
    assert.equal(readRoomReserveToken('ab12cd'), 'resv-1')

    const cached = consumeRoomJoinCache('ab12cd')
    assert.equal(cached?.room?.romId, 7)
    assert.equal(cached?.ticket, 'hmac-tkt-1')
    assert.equal(consumeRoomJoinCache('ab12cd'), null)

    assert.equal(consumeRoomReserveToken('ab12cd'), 'resv-1')
    assert.equal(readRoomReserveToken('ab12cd'), '')

    clearRoomSessionData('AB12CD')
    assert.equal(readRoomTicket('AB12CD'), '')
    assert.equal(readRoomPassword('AB12CD'), '')
  })
})

test('roomTicket expires stale entries and clearAllRoomSessionData preserves unrelated keys', async () => {
  await withSessionStorage((store) => {
    store.setItem('unrelated:key', 'keep-me')
    writeRoomTicket('EX0001', 't-expired', -1000)
    writeRoomReserveToken('EX0002', 'r-expired', -1000)
    writeRoomPassword('OK0001', 'still-valid', 60_000)

    pruneExpiredRoomSessionData()
    assert.equal(readRoomTicket('EX0001'), '')
    assert.equal(readRoomReserveToken('EX0002'), '')
    assert.equal(readRoomPassword('OK0001'), 'still-valid')

    clearAllRoomSessionData()
    assert.equal(readRoomPassword('OK0001'), '')
    assert.equal(store.getItem('unrelated:key'), 'keep-me')
  })
})

test('formatApiError and localizeApiError never leak raw English errors', () => {
  assert.equal(localizeApiError(500, 'some unexpected english panic trace', 'internal'), '服务器内部错误，请稍后重试')
  assert.equal(formatApiError({ status: 401, code: 'bad_room_password', message: 'bad password' }), '房间密码不正确，请重试')
  assert.equal(formatApiError({ status: 429, code: 'rate_limited', message: '操作失败' }), '请求过于频繁，请稍后再试')
  assert.equal(
    formatApiError(
      { status: 409, code: 'rom_exists', message: '已存在同名在架游戏，无法恢复' },
      'fallback',
      { rom_exists: '默认覆盖文案' },
    ),
    '已存在同名在架游戏，无法恢复',
  )
  assert.equal(
    formatApiError({ status: 409, code: 'rom_exists', message: 'conflict' }, 'fallback', { rom_exists: '覆盖提示' }),
    '覆盖提示',
  )
})
