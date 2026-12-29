import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import test from 'node:test'

import {
  ARCADE_TITLE_CATALOG_SHA256,
  ARCADE_TITLE_CANDIDATES_SHA256,
  ARCADE_TITLE_BY_KEY,
  ARCADE_TITLE_ROWS,
} from '../../src/data/arcade-title-catalog.js'

const PROJECT_ROOT = resolve(import.meta.dirname, '../../..')
const CANDIDATES_PATH = resolve(PROJECT_ROOT, 'tools/arcade-import/contracts/candidates.json')
const CORES_PATH = resolve(PROJECT_ROOT, 'tools/arcade-import/contracts/cores.json')
const EXPECTED_CANDIDATES_SHA256 = 'a341ea019f80c2239bf99a0f033f8cd9f1826477b918abc6653ecfcb2f5c7575'
const EXPECTED_CATALOG_SHA256 = 'fc98a6b8b49de540698b8a907be1bcb6d8e65c2430f599752ee96d8e41e4d856'

function readJson(path) {
  return JSON.parse(readFileSync(path, 'utf8'))
}

function sha256(value) {
  return createHash('sha256').update(value).digest('hex')
}

function candidateKey(candidate, coreByArtifactId) {
  const coreName = coreByArtifactId.get(candidate.coreArtifactId)
  assert.ok(coreName, `missing core artifact ${candidate.coreArtifactId}`)
  return `${coreName}:${candidate.setName}`
}

function catalogHash(rows) {
  return sha256(`${JSON.stringify(rows)}\n`)
}

test('covers all frozen arcade candidates with exact English source titles', () => {
  assert.equal(ARCADE_TITLE_CANDIDATES_SHA256, EXPECTED_CANDIDATES_SHA256)
  assert.equal(ARCADE_TITLE_CATALOG_SHA256, EXPECTED_CATALOG_SHA256)
  assert.equal(ARCADE_TITLE_ROWS.length, 656)
  assert.equal(ARCADE_TITLE_BY_KEY.size, 656)
  assert.equal(new Set(ARCADE_TITLE_ROWS.map((row) => row.key)).size, 656)

  for (const entry of ARCADE_TITLE_ROWS) {
    assert.equal(ARCADE_TITLE_BY_KEY.get(entry.key), entry)
    assert.equal(entry.key, `${entry.coreName}:${entry.setName}`)
    assert.match(entry.titleEn, /\S/u, `${entry.key} must retain an English DAT title`)
    assert.match(entry.titleZh, /\S/u, `${entry.key} must have a Chinese title`)
    assert.match(entry.titleZh, /\p{Script=Han}/u, `${entry.key} must include a Chinese translation`)
    assert.match(entry.familyRootSetName, /^[a-z0-9_]+$/u)
    assert.ok(Array.isArray(entry.aliases), `${entry.key} aliases must be an array`)
  }

  if (existsSync(CANDIDATES_PATH) && existsSync(CORES_PATH)) {
    const candidates = readJson(CANDIDATES_PATH)
    const cores = readJson(CORES_PATH)
    const coreByArtifactId = new Map(cores.cores.map((core) => [core.id, core.coreName]))
    const candidateByKey = new Map(
      candidates.rows.map((candidate) => [candidateKey(candidate, coreByArtifactId), candidate]),
    )
    assert.equal(sha256(readFileSync(CANDIDATES_PATH)), EXPECTED_CANDIDATES_SHA256)
    assert.deepEqual(
      [...ARCADE_TITLE_BY_KEY.keys()].sort(),
      [...candidateByKey.keys()].sort(),
    )
    for (const [key, candidate] of candidateByKey) {
      const entry = ARCADE_TITLE_BY_KEY.get(key)
      assert.ok(entry, `catalog is missing ${key}`)
      assert.equal(entry.titleEn, candidate.title, `${key} must retain the exact DAT title`)
      assert.equal(entry.setName, candidate.setName)
      assert.equal(entry.datParentSetName, candidate.datParentSetName)
      assert.equal(entry.relationKind, candidate.relationKind)
      assert.equal(entry.coreName, coreByArtifactId.get(candidate.coreArtifactId))
    }
  }

  assert.equal(ARCADE_TITLE_CATALOG_SHA256, catalogHash(ARCADE_TITLE_ROWS))
})
