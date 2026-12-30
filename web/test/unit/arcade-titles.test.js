import assert from 'node:assert/strict'
import test from 'node:test'

import {
  arcadeAccessibleTitle,
  arcadeSearchText,
  arcadeTitleKey,
  getArcadeTitle,
} from '../../src/utils/arcadeTitles.js'

test('resolves display titles from backend localizedTitle field', () => {
  const rom = {
    coreName: 'fbneo',
    setNameNormalized: 'KOF97',
    title: "The King of Fighters '97 (NGM-2320)",
    localizedTitle: {
      zh: '拳皇 97',
      en: "The King of Fighters '97 (NGM-2320)",
    },
  }

  assert.equal(arcadeTitleKey(rom), 'fbneo:kof97')
  const title = getArcadeTitle(rom)
  assert.equal(title.titleZh, '拳皇 97')
  assert.equal(title.titleEn, "The King of Fighters '97 (NGM-2320)")
  assert.equal(title.showEnglish, true)
})

test('preserves server title as alias when localizedTitle differs', () => {
  const title = getArcadeTitle({
    coreName: 'fbneo',
    setName: 'kof97oro',
    title: '拳皇97风云再起',
    localizedTitle: {
      zh: '拳皇 97 冲出江湖 Plus 2003',
      en: "The King of Fighters '97 Chongchu Jianghu Plus 2003 (bootleg, set 1)",
    },
  })

  assert.equal(title.titleZh, '拳皇 97 冲出江湖 Plus 2003')
  assert.equal(title.titleEn, "The King of Fighters '97 Chongchu Jianghu Plus 2003 (bootleg, set 1)")
  assert.ok(title.aliases.includes('拳皇97风云再起'))
})

test('falls back safely when localizedTitle is null or omitted', () => {
  const rom = { coreName: 'fbneo', setName: 'future-set', title: 'Future Test ROM', localizedTitle: null }
  const title = getArcadeTitle(rom)

  assert.equal(title.titleZh, 'Future Test ROM')
  assert.equal(title.titleEn, 'Future Test ROM')
  assert.equal(title.showEnglish, false)
  assert.equal(arcadeAccessibleTitle(rom), 'Future Test ROM（future-set）')
})

test('search text contains bilingual names, aliases and runtime metadata', () => {
  const rom = {
    coreName: 'fbneo',
    setNameNormalized: 'mslug4',
    title: 'Metal Slug 4 (NGM-2630)',
    localizedTitle: {
      zh: '合金弹头 4',
      en: 'Metal Slug 4 (NGM-2630)',
    },
    versionLabel: 'Plus Edition',
    platform: 'arcade',
    variantKind: 'hack',
  }
  const text = arcadeSearchText(rom)

  assert.match(text, /合金弹头/u)
  assert.match(text, /metal slug 4/iu)
  assert.match(text, /mslug4/iu)
  assert.match(text, /plus edition/iu)
  assert.match(text, /hack/iu)
})

test('reuses a resolved title when a gallery row is searched repeatedly', () => {
  const rom = {
    coreName: 'fixture',
    setNameNormalized: 'future-set',
    title: 'legacy server title',
  }
  const resolved = getArcadeTitle({
    coreName: 'fbneo',
    setNameNormalized: 'kof97',
    title: "The King of Fighters '97 (NGM-2320)",
    localizedTitle: {
      zh: '拳皇 97',
      en: "The King of Fighters '97 (NGM-2320)",
    },
  })

  assert.match(arcadeSearchText(rom, [], resolved), /拳皇 97/u)
  assert.match(arcadeAccessibleTitle(rom, resolved), /The King of Fighters '97/u)
})
