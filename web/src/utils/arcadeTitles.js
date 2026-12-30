function text(value) {
  return typeof value === 'string' ? value.trim() : ''
}

function unique(values) {
  return [...new Set(values.map(text).filter(Boolean))]
}

export function arcadeTitleKey(rom = {}) {
  const core = text(rom.coreName || rom.core).toLocaleLowerCase()
  const setName = text(rom.setNameNormalized || rom.setName || rom.set).toLocaleLowerCase()
  return core && setName ? `${core}:${setName}` : null
}

/**
 * Resolve display titles from backend `localizedTitle: { zh, en } | null`
 * without shipping any static frontend catalog.
 */
export function getArcadeTitle(rom = {}) {
  const key = arcadeTitleKey(rom)
  const loc = rom?.localizedTitle && typeof rom.localizedTitle === 'object'
    ? rom.localizedTitle
    : null
  const serverTitle = text(rom.title || rom.name)
  const originalTitle = text(rom.originalTitle)
  const localizedZh = text(loc?.zh)
  const localizedEn = text(loc?.en)

  const titleZh = localizedZh || serverTitle || originalTitle || '未命名游戏'
  const titleEn = localizedEn || originalTitle || serverTitle
  const aliases = unique([
    serverTitle,
    originalTitle,
    rom.titleAlias,
    localizedZh,
    localizedEn,
  ])

  return {
    key,
    titleZh,
    titleEn,
    aliases,
    showEnglish: Boolean(titleEn && titleEn !== titleZh),
    familyRootSetName: text(rom.familyRootSetName) || null,
    datParentSetName: text(rom.datParentSetName) || null,
    relationKind: text(rom.variantKind) || null,
  }
}

export function arcadeSearchText(rom = {}, additionalFields = [], resolvedTitle = null) {
  const localized = resolvedTitle || getArcadeTitle(rom)
  const platformFields = [
    rom.setName,
    rom.setNameNormalized,
    rom.versionLabel,
    rom.coreName,
    rom.coreVersion,
    rom.platform,
    rom.hardwareFamily,
    rom.variantKind,
    rom.datParentSetName,
    rom.familyRootSetName,
    rom.thumbnailSourceSetName,
    rom.originalTitle,
    rom.title,
    ...additionalFields,
  ]
  return unique([
    localized.titleZh,
    localized.titleEn,
    ...localized.aliases,
    ...platformFields,
    localized.relationKind === 'clone' || rom.parentRomId || rom.archiveLayout === 'split' ? 'clone' : '',
  ]).join(' ').toLocaleLowerCase()
}

export function arcadeAccessibleTitle(rom = {}, resolvedTitle = null) {
  const localized = resolvedTitle || getArcadeTitle(rom)
  const setName = text(rom.setName || rom.setNameNormalized)
  const names = localized.showEnglish
    ? `${localized.titleZh}（${localized.titleEn}）`
    : localized.titleZh
  return setName ? `${names}（${setName}）` : names
}
