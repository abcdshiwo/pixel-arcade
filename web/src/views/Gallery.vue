<template>
  <main class="gallery-page">
    <div class="gallery-inner container">
      <header class="gallery-head">
        <div class="gallery-heading">
          <div class="gallery-kicker">
            <span class="status-led" aria-hidden="true"></span>
            经典街机馆
          </div>
          <h1 class="page-title">游戏库</h1>
          <p class="gallery-subtitle" data-testid="gallery-subtitle">{{ siteSubtitle }}</p>
          <p class="gallery-count" aria-live="polite" data-testid="gallery-count">
            <template v-if="loading && !hasLoadedOnce">
              <span>加载中…</span>
            </template>
            <template v-else-if="loadError && !visibleRoms.length">
              <span>暂时无法获取游戏数量</span>
            </template>
            <template v-else>
              <strong>{{ displayShownCount }}</strong>
              <span>/ {{ displayTotalCount }} 款游戏</span>
            </template>
          </p>
        </div>

        <div class="gallery-head-actions">
          <form class="search-box" role="search" @submit.prevent="commitSearchNow">
            <svg aria-hidden="true" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <circle cx="11" cy="11" r="7" />
              <path d="m21 21-4.3-4.3" />
            </svg>
            <input
              v-model="query"
              type="search"
              placeholder="搜索游戏名称、英文名或平台"
              aria-label="搜索游戏"
            />
          </form>
          <router-link v-if="isAuthed" to="/my" class="library-action">
            <svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
              <path d="M12 3v12" />
              <path d="m7 8 5-5 5 5" />
              <path d="M5 15v4h14v-4" />
            </svg>
            上传游戏
          </router-link>
          <router-link
            v-else
            :to="registrationOpen ? '/auth?mode=register' : '/auth'"
            class="library-action"
            data-testid="gallery-auth-cta"
          >{{ registrationOpen ? '注册' : '登录' }}</router-link>
        </div>
      </header>

      <LobbyHeroBanner v-if="netplayEnabled" ref="lobbyBannerRef" />

      <nav class="library-tabs" aria-label="平台筛选">
        <button
          type="button"
          class="library-tab"
          :class="{ active: activeTab === 'all' }"
          :aria-pressed="activeTab === 'all'"
          @click="selectTab('all')"
        >
          全部 <span>{{ showBadgeLoading ? '—' : overallTotal }}</span>
        </button>
        <button
          type="button"
          class="library-tab recent-tab"
          data-testid="recent-tab"
          :class="{ active: activeTab === 'recent' }"
          :aria-pressed="activeTab === 'recent'"
          :disabled="recentBadgeCount === 0"
          @click="selectTab('recent')"
        >
          最近游玩 <span>{{ recentBadgeCount }}</span>
        </button>
        <button
          v-if="isAuthed"
          type="button"
          class="library-tab favorite-tab"
          data-testid="favorites-tab"
          :class="{ active: activeTab === 'favorites' }"
          :aria-pressed="activeTab === 'favorites'"
          :disabled="favoriteTotal === 0 && activeTab !== 'favorites'"
          @click="selectTab('favorites')"
        >
          <svg aria-hidden="true" width="13" height="13" viewBox="0 0 24 24" fill="currentColor">
            <path d="M12 17.3 5.82 21l1.64-7.03L2 9.24l7.19-.61L12 2l2.81 6.63 7.19.61-5.46 4.73L18.18 21z" />
          </svg>
          收藏 <span>{{ favoriteTotal }}</span>
        </button>
        <button
          v-for="[key, group] in Object.entries(tabGroups)"
          :key="key"
          type="button"
          class="library-tab"
          :class="{ active: activeTab === key }"
          :aria-pressed="activeTab === key"
          :disabled="!showBadgeLoading && tabCount(key) === 0"
          @click="selectTab(key)"
        >
          {{ group.label }} <span>{{ showBadgeLoading ? '—' : tabCount(key) }}</span>
        </button>
      </nav>

      <div class="filter-bar">
        <label class="filter-control">
          <span class="filter-label">平台</span>
          <select v-model="platformFilter" data-testid="platform-filter" aria-label="具体平台筛选">
            <option value="all">全部平台</option>
            <option v-for="opt in platformOptions" :key="opt.id" :value="opt.id">
              {{ opt.label }}
            </option>
          </select>
        </label>

        <label class="filter-control">
          <span class="filter-label">排序</span>
          <select v-model="sortOrder" data-testid="sort-filter" aria-label="排序方式">
            <option value="new">最新上架</option>
            <option value="name">按名称</option>
          </select>
        </label>

        <button
          type="button"
          class="advanced-toggle"
          data-testid="advanced-filters-toggle"
          :aria-expanded="showAdvancedFilters"
          aria-controls="gallery-advanced-filters"
          @click="showAdvancedFilters = !showAdvancedFilters"
        >
          高级筛选
          <span v-if="advancedFilterCount > 0" class="advanced-count">{{ advancedFilterCount }}</span>
        </button>

        <button
          v-if="hasFilters"
          type="button"
          class="clear-filters"
          data-testid="clear-filters-btn"
          @click="clearFilters"
        >
          清除筛选
        </button>
      </div>

      <div
        v-if="showAdvancedFilters"
        id="gallery-advanced-filters"
        class="advanced-filters"
        aria-label="高级筛选"
      >
        <label class="filter-control">
          <span>模拟器</span>
          <select v-model="coreFilter" data-testid="core-filter" aria-label="模拟器筛选">
            <option value="all">全部模拟器</option>
            <option v-for="opt in coreOptions" :key="opt.name" :value="opt.name">
              {{ opt.label }}
            </option>
          </select>
        </label>
        <label class="filter-control">
          <span>版本类型</span>
          <select v-model="variantFilter" data-testid="variant-filter" aria-label="版本类型筛选">
            <option value="all">全部类型</option>
            <option value="official">官方原版</option>
            <option value="hack">改版</option>
            <option value="bootleg">复刻</option>
            <option value="clone">分支版</option>
          </select>
        </label>
        <p v-if="variantFilter !== 'all' && hasMore && activeTab !== 'recent'" class="filter-note">
          版本类型仅筛选当前已加载的游戏，继续滚动可加载更多。
        </p>
      </div>

      <section v-if="loading" class="game-grid" aria-label="正在载入游戏" aria-busy="true">
        <article v-for="index in 12" :key="index" class="game-card game-card-skeleton">
          <div class="thumbnail-frame skeleton"></div>
          <div class="skeleton-lines">
            <span class="skeleton"></span>
            <span class="skeleton"></span>
            <span class="skeleton"></span>
          </div>
        </article>
      </section>

      <section v-else-if="loadError" class="gallery-empty gallery-error" role="alert" data-testid="gallery-error">
        <span class="empty-code empty-code--error">加载失败</span>
        <h2>{{ loadError }}</h2>
        <p v-if="loadErrorHint" class="empty-desc">{{ loadErrorHint }}</p>
        <button
          type="button"
          class="library-action"
          data-testid="gallery-retry-btn"
          @click="retryLoad"
        >
          重试
        </button>
      </section>

      <section v-else-if="!visibleRoms.length" class="gallery-empty" aria-live="polite" data-testid="gallery-empty">
        <span class="empty-code">{{ hasFilters ? '未找到' : '暂无游戏' }}</span>
        <h2>{{ hasFilters ? '没有匹配的游戏' : '游戏库目前还是空的' }}</h2>
        <p v-if="!hasFilters" class="empty-desc">
          {{ isAuthed ? '上传第一款游戏，随时打开就能和朋友一起玩。' : '登录后可以上传自己的游戏并与好友联机。' }}
        </p>
        <button v-if="hasFilters" type="button" class="clear-filters" @click="clearFilters">
          清除筛选
        </button>
      </section>

      <template v-else>
        <section class="game-grid" aria-label="游戏列表">
          <article
            v-for="rom in visibleRoms"
            :key="rom.id"
            class="game-card"
            role="link"
            tabindex="0"
            :data-rom-id="rom.id"
            :aria-label="cardAriaLabel(rom)"
            @click="play(rom)"
            @keydown="onCardKeydown($event, rom)"
          >
            <div class="thumbnail-frame">
              <img
                v-if="hasThumbnail(rom)"
                :src="rom.thumbnailUrl"
                :alt="thumbnailAlt(rom)"
                width="320"
                height="240"
                loading="lazy"
                decoding="async"
                @error="onThumbnailError(rom.id)"
              />
              <div v-else class="thumbnail-fallback" aria-hidden="true">
                <span>{{ titleInitial(titleFor(rom).titleZh) }}</span>
                <small>暂无封面</small>
              </div>

              <span
                v-if="thumbnailEvidence(rom)"
                class="thumbnail-evidence"
                :class="thumbnailEvidenceClass(rom)"
              >
                {{ thumbnailEvidence(rom) }}
              </span>

              <button
                v-if="isAuthed"
                type="button"
                class="favorite-button"
                :class="{ active: rom.isFavorite }"
                :disabled="favoriteBusyIds.has(rom.id)"
                :title="`${rom.isFavorite ? '取消收藏' : '收藏'} ${arcadeAccessibleTitle(rom, titleFor(rom))}`"
                :aria-label="rom.isFavorite ? `取消收藏 ${arcadeAccessibleTitle(rom, titleFor(rom))}` : `收藏 ${arcadeAccessibleTitle(rom, titleFor(rom))}`"
                :aria-pressed="Boolean(rom.isFavorite)"
                @click.stop="toggleFavorite(rom)"
                @keydown.stop
              >
                <svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" :fill="rom.isFavorite ? 'currentColor' : 'none'" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round">
                  <path d="M12 17.3 5.82 21l1.64-7.03L2 9.24l7.19-.61L12 2l2.81 6.63 7.19.61-5.46 4.73L18.18 21z" />
                </svg>
              </button>

              <button
                v-if="netplayEnabled"
                type="button"
                class="coop-quick-button"
                data-testid="card-quick-coop-btn"
                title="开房邀好友一起玩"
                :aria-label="`开房邀好友一起玩 ${arcadeAccessibleTitle(rom, titleFor(rom))}`"
                :disabled="quickCoopBusyId === rom.id"
                @click.stop="openQuickCoop(rom)"
                @keydown.stop
              >
                <svg aria-hidden="true" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2" />
                  <circle cx="9" cy="7" r="4" />
                  <path d="M22 21v-2a4 4 0 0 0-3-3.87" />
                  <path d="M16 3.13a4 4 0 0 1 0 7.75" />
                </svg>
                <span>{{ quickCoopBusyId === rom.id ? '开房中' : '一起玩' }}</span>
              </button>
            </div>

            <div class="game-card-body">
              <div class="game-card-heading">
                <h2 class="game-title">{{ titleFor(rom).titleZh }}</h2>
                <p v-if="titleFor(rom).showEnglish" class="game-title-en">{{ titleFor(rom).titleEn }}</p>
                <div v-if="variantBadges(rom).length" class="variant-badges" aria-label="版本标记">
                  <span
                    v-for="badge in variantBadges(rom)"
                    :key="badge.key"
                    class="variant-badge"
                    :class="`variant-${badge.key}`"
                  >
                    {{ badge.label }}
                  </span>
                </div>
              </div>

              <dl class="game-metadata">
                <div>
                  <dt>平台</dt>
                  <dd class="game-platform">{{ platformDisplay(rom) }}</dd>
                </div>
                <div v-if="rom.versionLabel">
                  <dt>版本</dt>
                  <dd class="game-version">{{ rom.versionLabel }}</dd>
                </div>
                <div v-else-if="rom.versionCount && rom.versionCount > 1">
                  <dt>版本</dt>
                  <dd class="game-version">{{ rom.versionCount }} 个版本</dd>
                </div>
                <div v-if="rom.hardwareFamily">
                  <dt>机型</dt>
                  <dd class="game-hardware">{{ rom.hardwareFamily }}</dd>
                </div>
                <div v-if="showAdvancedFilters && rom.coreName">
                  <dt>模拟器</dt>
                  <dd class="game-core">{{ coreDisplay(rom) }}</dd>
                </div>
              </dl>
            </div>
          </article>
        </section>

        <div
          v-if="hasMore || loadMoreError"
          ref="loadMoreSentinel"
          class="load-more-bar"
          aria-live="polite"
        >
          <p v-if="loadMoreError" class="load-more-error" role="alert">
            {{ loadMoreError }}
            <button type="button" class="clear-filters" data-testid="load-more-retry-btn" @click="loadMore">
              重试加载
            </button>
          </p>
          <button
            v-else
            type="button"
            class="load-more-btn"
            data-testid="load-more-btn"
            :disabled="loadingMore"
            @click="loadMore"
          >
            {{ loadingMore ? '正在加载更多…' : `加载更多游戏（还有 ${Math.max(0, totalCount - roms.length)} 款）` }}
          </button>
        </div>
      </template>
    </div>
  </main>
</template>

<script setup>
import {
  computed,
  nextTick,
  onActivated,
  onBeforeUnmount,
  onMounted,
  ref,
  watch,
} from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, formatApiError } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import { useDialog, useToast } from '../composables/useDialog.js'
import { useSettings } from '../composables/useSettings.js'
import { useRecentPlays } from '../composables/useRecentPlays.js'
import { getPlatform, platforms, tabGroups } from '../constants/platforms.js'
import { arcadeAccessibleTitle, arcadeSearchText, getArcadeTitle } from '../utils/arcadeTitles.js'
import LobbyHeroBanner from '../components/LobbyHeroBanner.vue'

defineOptions({ name: 'Gallery' })

const PAGE_SIZE = 24
const SEARCH_DEBOUNCE_MS = 280

const PLATFORM_LABELS = {
  arcade: '街机',
  nes: '红白机 (NES)',
  famicom: '红白机 (FC)',
  fds: '任天堂磁碟机',
  sfc: '超任 (SFC)',
  snes: '超任 (SNES)',
  gb: 'Game Boy',
  gbc: 'Game Boy Color',
  gba: 'GBA',
  megadrive: '世嘉 MD',
  genesis: '世嘉 GEN',
  sms: '世嘉 SMS',
  gamegear: 'Game Gear',
  psx: '索尼 PS1',
}

const router = useRouter()
const route = useRoute()
const auth = useAuth()
const isAuthed = auth.isAuthed
const user = auth.user
const { settings } = useSettings()
const { recentIds, refreshRecentPlays } = useRecentPlays()
const dialog = useDialog()
const toast = useToast()

const lobbyBannerRef = ref(null)
const loadMoreSentinel = ref(null)

const roms = ref([])
const facets = ref({ platforms: [], cores: [] })
const overallTotal = ref(0)
const totalCount = ref(0)
const favoriteTotal = ref(0)
const currentPage = ref(1)
const hasMore = ref(false)
const hasLoadedOnce = ref(false)
const loading = ref(true)
const loadingMore = ref(false)
const loadError = ref('')
const loadErrorCode = ref('')
const loadMoreError = ref('')

const query = ref('')
const debouncedQuery = ref('')
const activeTab = ref('all')
const platformFilter = ref('all')
const coreFilter = ref('all')
const sortOrder = ref('new')
const variantFilter = ref('all')
const showAdvancedFilters = ref(false)

const failedThumbnailIds = ref(new Set())
const favoriteBusyIds = ref(new Set())
const quickCoopBusyId = ref(null)

let listSeq = 0
let listAbortController = null
let favAbortController = null
let searchDebounceTimer = null
let intersectionObserver = null
let mountedOnce = false
let skipInitialActivated = true
let lastAuthUserId = null
let hydratingFromRoute = false
let multiPlatformState = null

const netplayEnabled = computed(() => (
  settings.value?.netplayEnabled !== false && settings.value?.netplayEnabled !== '0'
))
const guestPlayEnabled = computed(() => (
  settings.value?.guestPlayEnabled === true || settings.value?.guestPlayEnabled === '1'
))
const registrationOpen = computed(() => (
  settings.value?.registrationEnabled !== false && settings.value?.registrationEnabled !== '0'
))
const DEFAULT_SITE_SUBTITLE = 'Pixel Arcade 在线怀旧游戏厅'
const NEWBIE_SUBTITLE = '免安装在浏览器里玩老游戏，发个链接就能和朋友一起玩'

const siteSubtitle = computed(() => {
  const raw = typeof settings.value?.siteSubtitle === 'string'
    ? settings.value.siteSubtitle.trim()
    : ''
  if (!raw || raw === DEFAULT_SITE_SUBTITLE) return NEWBIE_SUBTITLE
  return raw
})

const loadErrorHint = computed(() => {
  if (!loadError.value) return ''
  const code = loadErrorCode.value
  if (code === 'network_error') {
    return /检查网络/.test(loadError.value) ? '' : '请检查网络连接后重试。'
  }
  if (code === 'timeout') return '请求响应超时，请稍后重试。'
  if (code === 'rate_limited') return '请求过于频繁，请稍等片刻再试。'
  return '服务暂时出了点问题，请稍后点击重试。'
})

const localizedTitles = computed(() => {
  const cache = new WeakMap()
  for (const rom of roms.value) cache.set(rom, getArcadeTitle(rom))
  return cache
})

const showBadgeLoading = computed(() => loading.value && !hasLoadedOnce.value)

const platformFacetMap = computed(() => {
  const map = new Map()
  for (const item of facets.value.platforms || []) {
    if (item?.id) map.set(item.id, Number(item.count) || 0)
  }
  return map
})

const recentBadgeCount = computed(() => (
  activeTab.value === 'recent' && hasLoadedOnce.value && !loading.value
    ? roms.value.length
    : recentIds.value.length
))

const platformOptions = computed(() => {
  const allowedGroup = tabGroups[activeTab.value]?.platforms
    ? new Set(tabGroups[activeTab.value].platforms)
    : null
  const presentIds = new Set()
  if (platformFacetMap.value.size > 0) {
    for (const [pid, count] of platformFacetMap.value.entries()) {
      if (count > 0 && (!allowedGroup || allowedGroup.has(pid))) presentIds.add(pid)
    }
  } else {
    for (const rom of roms.value) {
      if (rom.platform && (!allowedGroup || allowedGroup.has(rom.platform))) presentIds.add(rom.platform)
    }
  }
  return Object.keys(platforms)
    .filter((pid) => presentIds.has(pid))
    .map((pid) => ({
      id: pid,
      label: PLATFORM_LABELS[pid] || getPlatform(pid).displayName || pid,
    }))
})

const coreOptions = computed(() => {
  const items = Array.isArray(facets.value.cores) ? facets.value.cores : []
  if (items.length > 0) {
    return items
      .filter((c) => c?.name)
      .map((c) => ({
        name: c.name,
        label: c.count != null ? `${c.name} (${c.count})` : c.name,
      }))
  }
  const names = [...new Set(roms.value.map((r) => r.coreName).filter(Boolean))]
    .sort((a, b) => a.localeCompare(b))
  return names.map((name) => ({ name, label: name }))
})

const advancedFilterCount = computed(() => (
  (coreFilter.value !== 'all' ? 1 : 0) + (variantFilter.value !== 'all' ? 1 : 0)
))

const hasFilters = computed(() => (
  Boolean(query.value.trim()) ||
  activeTab.value !== 'all' ||
  platformFilter.value !== 'all' ||
  coreFilter.value !== 'all' ||
  variantFilter.value !== 'all' ||
  sortOrder.value !== 'new'
))

function isClone(rom) {
  return Boolean(rom.parentRomId || rom.datParentSetName || rom.archiveLayout === 'split')
}

function matchesVariant(rom, value) {
  if (value === 'all') return true
  if (value === 'clone') return isClone(rom)
  return rom.variantKind === value
}

function searchableText(rom) {
  const platform = getPlatform(rom.platform)
  return arcadeSearchText(rom, [
    PLATFORM_LABELS[rom.platform] || '',
    platform.displayName,
    platform.shortLabel,
    platform.manufacturer,
    isClone(rom) ? 'clone' : null,
  ], titleFor(rom))
}

const visibleRoms = computed(() => {
  let list = roms.value
  // For "recent" tab, ?ids= endpoint ignores search/filter params, so filter those ≤24 items locally.
  if (activeTab.value === 'recent') {
    if (platformFilter.value !== 'all') {
      list = list.filter((rom) => rom.platform === platformFilter.value)
    }
    if (coreFilter.value !== 'all') {
      list = list.filter((rom) => rom.coreName === coreFilter.value)
    }
    const qTokens = debouncedQuery.value.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean)
    if (qTokens.length > 0) {
      list = list.filter((rom) => {
        const corpus = searchableText(rom)
        return qTokens.every((tok) => corpus.includes(tok))
      })
    }
  } else if (activeTab.value === 'favorites' && coreFilter.value !== 'all') {
    list = list.filter((rom) => rom.coreName === coreFilter.value)
  }

  if (variantFilter.value !== 'all') {
    list = list.filter((rom) => matchesVariant(rom, variantFilter.value))
  }
  return list
})

const displayShownCount = computed(() => visibleRoms.value.length)
const displayTotalCount = computed(() => {
  if (activeTab.value === 'recent') return visibleRoms.value.length
  return Math.max(totalCount.value, visibleRoms.value.length)
})

function tabCount(key) {
  const allowed = tabGroups[key]?.platforms || []
  let sum = 0
  if (platformFacetMap.value.size > 0) {
    for (const pid of allowed) {
      sum += platformFacetMap.value.get(pid) || 0
    }
    return sum
  }
  const set = new Set(allowed)
  return roms.value.filter((rom) => set.has(rom.platform)).length
}

function readFiltersFromRoute() {
  const q = route?.query
  if (!q || typeof q !== 'object') return
  hydratingFromRoute = true
  try {
    if (typeof q.q === 'string') {
      query.value = q.q
      debouncedQuery.value = q.q
    }
    if (typeof q.tab === 'string' && (q.tab === 'all' || q.tab === 'recent' || q.tab === 'favorites' || q.tab in tabGroups)) {
      if (q.tab === 'favorites' && !isAuthed.value) {
        activeTab.value = 'all'
      } else {
        activeTab.value = q.tab
      }
    }
    if (typeof q.platform === 'string' && q.platform && (q.platform === 'all' || q.platform in platforms)) {
      platformFilter.value = q.platform
    }
    if (typeof q.core === 'string' && q.core) {
      coreFilter.value = q.core
    }
    if (typeof q.sort === 'string' && (q.sort === 'new' || q.sort === 'name')) {
      sortOrder.value = q.sort
    }
    if (typeof q.variant === 'string' && ['all', 'official', 'hack', 'bootleg', 'clone'].includes(q.variant)) {
      variantFilter.value = q.variant
    }
    if (coreFilter.value !== 'all' || variantFilter.value !== 'all') {
      showAdvancedFilters.value = true
    }
  } finally {
    hydratingFromRoute = false
  }
}

function syncRouteQuery() {
  if (hydratingFromRoute) return
  if (route?.name && route.name !== 'Gallery') return
  if (typeof router?.replace !== 'function') return

  const nextQuery = {}
  const trimmedQ = debouncedQuery.value.trim()
  if (trimmedQ) nextQuery.q = trimmedQ
  if (activeTab.value !== 'all') nextQuery.tab = activeTab.value
  if (platformFilter.value !== 'all') nextQuery.platform = platformFilter.value
  if (coreFilter.value !== 'all') nextQuery.core = coreFilter.value
  if (sortOrder.value !== 'new') nextQuery.sort = sortOrder.value
  if (variantFilter.value !== 'all') nextQuery.variant = variantFilter.value

  const current = route?.query || {}
  const currentKeys = Object.keys(current)
  const nextKeys = Object.keys(nextQuery)
  const same = currentKeys.length === nextKeys.length &&
    nextKeys.every((k) => String(current[k] ?? '') === String(nextQuery[k] ?? ''))
  if (same) return

  router.replace({ query: nextQuery })?.catch?.(() => {})
}

function mergeFacetsFromResponse(res, { isUnfilteredQuery }) {
  if (!res?.facets) return
  const nextPlatforms = Array.isArray(res.facets.platforms) ? res.facets.platforms : []
  const nextCores = Array.isArray(res.facets.cores) ? res.facets.cores : []
  facets.value = { platforms: nextPlatforms, cores: nextCores }
  if (isUnfilteredQuery) {
    overallTotal.value = nextPlatforms.reduce((acc, item) => acc + (Number(item?.count) || 0), 0)
  }
}

function appendUniqueRoms(existing, incoming) {
  const seen = new Set(existing.map((r) => r.id))
  const out = existing.slice()
  for (const item of incoming) {
    if (item && !seen.has(item.id)) {
      seen.add(item.id)
      out.push(item)
    }
  }
  return out
}

function compareRoms(a, b, sort) {
  if (sort === 'name') {
    const cmp = String(a?.title || '').toLocaleLowerCase().localeCompare(String(b?.title || '').toLocaleLowerCase())
    if (cmp !== 0) return cmp
    return (Number(a?.id) || 0) - (Number(b?.id) || 0)
  }
  const ta = Date.parse(a?.createdAt || '') || 0
  const tb = Date.parse(b?.createdAt || '') || 0
  if (ta !== tb) return tb - ta
  return (Number(b?.id) || 0) - (Number(a?.id) || 0)
}

async function fetchFavoriteBadgeCount() {
  if (!isAuthed.value || typeof api?.romsFavorites !== 'function') {
    favoriteTotal.value = 0
    return
  }
  favAbortController?.abort()
  favAbortController = typeof AbortController === 'function' ? new AbortController() : null
  try {
    const res = await api.romsFavorites(
      { page: 1, limit: 1 },
      favAbortController ? { signal: favAbortController.signal } : undefined,
    )
    if (typeof res?.total === 'number') {
      favoriteTotal.value = res.total
    } else if (Array.isArray(res?.roms)) {
      favoriteTotal.value = res.roms.length
    }
  } catch {
    // Keep last known badge count on transient errors.
  }
}

function resolveGroupPlatforms(tabKey) {
  const groupPlats = tabGroups[tabKey]?.platforms
  if (!groupPlats) return null
  if (platformFacetMap.value.size > 0) {
    return groupPlats.filter((pid) => (platformFacetMap.value.get(pid) || 0) > 0)
  }
  return groupPlats.slice()
}

function buildPublicParams({ q, platform, core, sort, page, limit, includeFacets }) {
  const params = { page, limit, sort }
  if (q) params.q = q
  if (platform && platform !== 'all') params.platform = platform
  if (core && core !== 'all') params.core = core
  if (includeFacets) params.facets = true
  return params
}

async function fetchMultiPlatformFirstPage(activePlatforms, { q, core, sort, signal }) {
  const opts = signal ? { signal } : undefined
  const responses = await Promise.all(
    activePlatforms.map((plat) =>
      api.romsPublic(
        buildPublicParams({ q, platform: plat, core, sort, page: 1, limit: PAGE_SIZE, includeFacets: false }),
        opts,
      ).then((res) => ({ plat, res })),
    ),
  )

  const streams = responses.map(({ plat, res }) => ({
    plat,
    page: 1,
    hasMore: Boolean(res?.hasMore),
    items: Array.isArray(res?.roms) ? res.roms : [],
    total: typeof res?.total === 'number' ? res.total : (Array.isArray(res?.roms) ? res.roms.length : 0),
  }))

  const combined = []
  for (const s of streams) combined.push(...s.items)
  combined.sort((a, b) => compareRoms(a, b, sort))

  const uniqueAll = appendUniqueRoms([], combined)
  const slice = uniqueAll.slice(0, PAGE_SIZE)
  const buffer = uniqueAll.slice(PAGE_SIZE)
  const total = streams.reduce((sum, s) => sum + s.total, 0)
  const anyMore = buffer.length > 0 || streams.some((s) => s.hasMore)

  multiPlatformState = {
    q,
    core,
    sort,
    streams,
    buffer,
  }

  return { slice, total, hasMore: anyMore }
}

async function fetchMultiPlatformNextPage(signal) {
  const state = multiPlatformState
  if (!state) return { slice: [], hasMore: false }
  const opts = signal ? { signal } : undefined

  const pendingStreams = state.streams.filter((s) => s.hasMore)
  if (state.buffer.length < PAGE_SIZE && pendingStreams.length > 0) {
    const fetched = await Promise.all(
      pendingStreams.map((s) =>
        api.romsPublic(
          buildPublicParams({
            q: state.q,
            platform: s.plat,
            core: state.core,
            sort: state.sort,
            page: s.page + 1,
            limit: PAGE_SIZE,
            includeFacets: false,
          }),
          opts,
        ).then((res) => ({ stream: s, res })),
      ),
    )
    const freshItems = []
    for (const { stream, res } of fetched) {
      stream.page += 1
      stream.hasMore = Boolean(res?.hasMore)
      const list = Array.isArray(res?.roms) ? res.roms : []
      freshItems.push(...list)
    }
    state.buffer = appendUniqueRoms(state.buffer, freshItems)
    state.buffer.sort((a, b) => compareRoms(a, b, state.sort))
  }

  const slice = state.buffer.slice(0, PAGE_SIZE)
  state.buffer = state.buffer.slice(PAGE_SIZE)
  const anyMore = state.buffer.length > 0 || state.streams.some((s) => s.hasMore)
  return { slice, hasMore: anyMore }
}

async function loadFirstPage({ preserveRoms = false } = {}) {
  const seq = ++listSeq
  listAbortController?.abort()
  listAbortController = typeof AbortController === 'function' ? new AbortController() : null
  const signal = listAbortController?.signal
  const opts = signal ? { signal } : undefined

  multiPlatformState = null
  loadMoreError.value = ''
  loadingMore.value = false

  if (!preserveRoms) {
    loading.value = true
  }
  loadError.value = ''
  loadErrorCode.value = ''

  const q = debouncedQuery.value.trim()
  const isUnfilteredQuery = !q

  try {
    // 1. Recent Plays tab: fetch via ?ids=... (preserves order, max 24).
    if (activeTab.value === 'recent') {
      const ids = recentIds.value
      if (!ids.length) {
        if (seq !== listSeq) return
        roms.value = []
        totalCount.value = 0
        hasMore.value = false
        currentPage.value = 1
        return
      }
      const res = await api.romsPublic({ ids, facets: !hasLoadedOnce.value }, opts)
      if (seq !== listSeq) return
      mergeFacetsFromResponse(res, { isUnfilteredQuery: true })
      const items = Array.isArray(res?.roms) ? res.roms : []
      roms.value = items
      totalCount.value = typeof res?.total === 'number' ? res.total : items.length
      hasMore.value = false
      currentPage.value = 1
      hasLoadedOnce.value = true
      return
    }

    // 2. Favorites tab: server-paginated /api/roms/favorites.
    if (activeTab.value === 'favorites') {
      if (!isAuthed.value) {
        activeTab.value = 'all'
      } else {
        const params = { page: 1, limit: PAGE_SIZE }
        if (q) params.q = q
        if (platformFilter.value !== 'all') params.platform = platformFilter.value
        const res = await api.romsFavorites(params, opts)
        if (seq !== listSeq) return
        const items = Array.isArray(res?.roms) ? res.roms : []
        roms.value = items
        const total = typeof res?.total === 'number' ? res.total : items.length
        totalCount.value = total
        if (!q && platformFilter.value === 'all') {
          favoriteTotal.value = total
        }
        hasMore.value = Boolean(res?.hasMore)
        currentPage.value = 1
        hasLoadedOnce.value = true
        return
      }
    }

    // 3. Public library tabs with optional manufacturer group.
    const groupPlats = activeTab.value !== 'all' && platformFilter.value === 'all'
      ? resolveGroupPlatforms(activeTab.value)
      : null

    if (groupPlats && groupPlats.length === 0) {
      // Ensure facets are loaded once so badges aren't empty.
      if (!hasLoadedOnce.value) {
        const facetRes = await api.romsPublic(
          buildPublicParams({ q, sort: sortOrder.value, page: 1, limit: 1, includeFacets: true }),
          opts,
        )
        if (seq !== listSeq) return
        mergeFacetsFromResponse(facetRes, { isUnfilteredQuery })
      }
      roms.value = []
      totalCount.value = 0
      hasMore.value = false
      currentPage.value = 1
      hasLoadedOnce.value = true
      return
    }

    if (groupPlats && groupPlats.length > 1) {
      const merged = await fetchMultiPlatformFirstPage(groupPlats, {
        q,
        core: coreFilter.value,
        sort: sortOrder.value,
        signal,
      })
      if (seq !== listSeq) return
      roms.value = merged.slice
      totalCount.value = merged.total
      hasMore.value = merged.hasMore
      currentPage.value = 1
      hasLoadedOnce.value = true
      return
    }

    const effectivePlatform = platformFilter.value !== 'all'
      ? platformFilter.value
      : (groupPlats && groupPlats.length === 1 ? groupPlats[0] : undefined)

    const res = await api.romsPublic(
      buildPublicParams({
        q,
        platform: effectivePlatform,
        core: coreFilter.value,
        sort: sortOrder.value,
        page: 1,
        limit: PAGE_SIZE,
        includeFacets: true,
      }),
      opts,
    )
    if (seq !== listSeq) return
    const items = Array.isArray(res?.roms) ? res.roms : []
    roms.value = items
    const total = typeof res?.total === 'number' ? res.total : items.length
    totalCount.value = total
    hasMore.value = Boolean(res?.hasMore)
    currentPage.value = 1
    mergeFacetsFromResponse(res, { isUnfilteredQuery })
    if (isUnfilteredQuery && !effectivePlatform && coreFilter.value === 'all' && !res?.facets) {
      overallTotal.value = total
    }
    hasLoadedOnce.value = true
  } catch (err) {
    if (seq !== listSeq || err?.aborted) return
    if (!preserveRoms) {
      roms.value = []
      totalCount.value = 0
      hasMore.value = false
    }
    loadErrorCode.value = err?.code || ''
    loadError.value = formatApiError(err, '游戏列表加载失败，请稍后重试')
  } finally {
    if (seq === listSeq) {
      loading.value = false
      nextTick(() => setupIntersectionObserver())
    }
  }
}

async function loadMore() {
  if (loading.value || loadingMore.value || !hasMore.value) return
  if (activeTab.value === 'recent') return

  const seq = listSeq
  const signal = listAbortController?.signal
  const opts = signal ? { signal } : undefined
  const q = debouncedQuery.value.trim()
  const nextPage = currentPage.value + 1

  loadingMore.value = true
  loadMoreError.value = ''

  try {
    if (multiPlatformState) {
      const merged = await fetchMultiPlatformNextPage(signal)
      if (seq !== listSeq) return
      roms.value = appendUniqueRoms(roms.value, merged.slice)
      hasMore.value = merged.hasMore
      currentPage.value = nextPage
      return
    }

    if (activeTab.value === 'favorites') {
      const params = { page: nextPage, limit: PAGE_SIZE }
      if (q) params.q = q
      if (platformFilter.value !== 'all') params.platform = platformFilter.value
      const res = await api.romsFavorites(params, opts)
      if (seq !== listSeq) return
      const items = Array.isArray(res?.roms) ? res.roms : []
      roms.value = appendUniqueRoms(roms.value, items)
      hasMore.value = Boolean(res?.hasMore)
      currentPage.value = nextPage
      return
    }

    const groupPlats = activeTab.value !== 'all' && platformFilter.value === 'all'
      ? resolveGroupPlatforms(activeTab.value)
      : null
    const effectivePlatform = platformFilter.value !== 'all'
      ? platformFilter.value
      : (groupPlats && groupPlats.length === 1 ? groupPlats[0] : undefined)

    const res = await api.romsPublic(
      buildPublicParams({
        q,
        platform: effectivePlatform,
        core: coreFilter.value,
        sort: sortOrder.value,
        page: nextPage,
        limit: PAGE_SIZE,
        includeFacets: false,
      }),
      opts,
    )
    if (seq !== listSeq) return
    const items = Array.isArray(res?.roms) ? res.roms : []
    roms.value = appendUniqueRoms(roms.value, items)
    if (typeof res?.total === 'number') totalCount.value = res.total
    hasMore.value = Boolean(res?.hasMore)
    currentPage.value = nextPage
  } catch (err) {
    if (seq !== listSeq || err?.aborted) return
    loadMoreError.value = formatApiError(err, '加载更多游戏失败')
  } finally {
    if (seq === listSeq) {
      loadingMore.value = false
    }
  }
}

function setupIntersectionObserver() {
  if (intersectionObserver) {
    intersectionObserver.disconnect()
    intersectionObserver = null
  }
  if (typeof IntersectionObserver !== 'function') return
  const el = loadMoreSentinel.value
  if (!el || !hasMore.value) return
  intersectionObserver = new IntersectionObserver(
    (entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        loadMore()
      }
    },
    { rootMargin: '320px 0px' },
  )
  intersectionObserver.observe(el)
}

function retryLoad() {
  loadFirstPage()
}

function selectTab(nextTab) {
  if (activeTab.value === nextTab) return
  activeTab.value = nextTab
  if (tabGroups[nextTab] && platformFilter.value !== 'all') {
    const allowed = new Set(tabGroups[nextTab].platforms)
    if (!allowed.has(platformFilter.value)) {
      platformFilter.value = 'all'
    }
  }
  // Reset incompatible core filter when switching tabs.
  if (tabGroups[nextTab] && coreFilter.value !== 'all') {
    coreFilter.value = 'all'
  }
}

function commitSearchNow() {
  if (searchDebounceTimer) {
    clearTimeout(searchDebounceTimer)
    searchDebounceTimer = null
  }
  if (debouncedQuery.value !== query.value) {
    debouncedQuery.value = query.value
  } else {
    loadFirstPage()
  }
}

function clearFilters() {
  if (searchDebounceTimer) {
    clearTimeout(searchDebounceTimer)
    searchDebounceTimer = null
  }
  query.value = ''
  debouncedQuery.value = ''
  activeTab.value = 'all'
  platformFilter.value = 'all'
  coreFilter.value = 'all'
  sortOrder.value = 'new'
  variantFilter.value = 'all'
}

function variantBadges(rom) {
  const labels = {
    official: '官方',
    hack: '改版',
    bootleg: '复刻',
  }
  const badges = []
  if (rom.variantKind && labels[rom.variantKind]) {
    badges.push({ key: rom.variantKind, label: labels[rom.variantKind] })
  }
  if (isClone(rom)) badges.push({ key: 'clone', label: '分支版' })
  if (rom.publicationMode === 'experimental') badges.push({ key: 'experimental', label: '实验' })
  return badges
}

function hasThumbnail(rom) {
  return Boolean(rom.thumbnailUrl && !failedThumbnailIds.value.has(rom.id))
}

function onThumbnailError(id) {
  const next = new Set(failedThumbnailIds.value)
  next.add(id)
  failedThumbnailIds.value = next
}

function thumbnailEvidence(rom) {
  if (!hasThumbnail(rom)) return ''
  if (rom.thumbnailMatchKind === 'exact') return '本作截图'
  if (rom.thumbnailMatchKind === 'alias') return '别名图'
  if (rom.thumbnailMatchKind === 'parent' || rom.thumbnailMatchKind === 'source_reference') {
    return '参考图'
  }
  if (rom.thumbnailMatchKind === 'placeholder') return '占位图'
  return ''
}

function thumbnailEvidenceClass(rom) {
  if (rom.thumbnailMatchKind === 'parent' || rom.thumbnailMatchKind === 'source_reference') {
    return 'evidence-reference'
  }
  return `evidence-${rom.thumbnailMatchKind || 'unknown'}`
}

function thumbnailAlt(rom) {
  return `${arcadeAccessibleTitle(rom, titleFor(rom))} 游戏封面`
}

function titleInitial(title) {
  return String(title || '?').trim().slice(0, 1).toLocaleUpperCase() || '?'
}

function platformDisplay(rom) {
  return PLATFORM_LABELS[rom.platform] || getPlatform(rom.platform).displayName || rom.platform || '—'
}

function coreDisplay(rom) {
  return [rom.coreName, rom.coreVersion].filter(Boolean).join(' · ') || '—'
}

function cardAriaLabel(rom) {
  const parts = [`游玩 ${arcadeAccessibleTitle(rom, titleFor(rom))}`, platformDisplay(rom)]
  if (rom.versionLabel) parts.push(rom.versionLabel)
  return parts.join('，')
}

function titleFor(rom) {
  return localizedTitles.value.get(rom) || getArcadeTitle(rom)
}

async function toggleFavorite(rom) {
  if (!rom?.id || favoriteBusyIds.value.has(rom.id)) return
  const nextBusy = new Set(favoriteBusyIds.value)
  nextBusy.add(rom.id)
  favoriteBusyIds.value = nextBusy

  const previous = Boolean(rom.isFavorite)
  rom.isFavorite = !previous
  try {
    if (previous) await api.romUnfavorite(rom.id)
    else await api.romFavorite(rom.id)
    favoriteTotal.value = Math.max(0, favoriteTotal.value + (previous ? -1 : 1))
    if (previous && activeTab.value === 'favorites') {
      roms.value = roms.value.filter((item) => item.id !== rom.id)
      totalCount.value = Math.max(0, totalCount.value - 1)
    }
  } catch (error) {
    rom.isFavorite = previous
    toast.error(formatApiError(error, '收藏操作失败，请重试'))
  } finally {
    const doneBusy = new Set(favoriteBusyIds.value)
    doneBusy.delete(rom.id)
    favoriteBusyIds.value = doneBusy
  }
}

async function play(rom) {
  const targetPath = `/play/${rom.id}`
  if (!isAuthed.value && !(guestPlayEnabled.value && rom.isPublic)) {
    const gameTitle = titleFor(rom)?.titleZh || rom.title || '这款游戏'
    const ok = await dialog.confirm({
      title: '登录后即可游玩',
      message: `当前站点暂未开启游客试玩。登录后即可开始《${gameTitle}》，完成后会自动回到这款游戏。`,
      confirmText: '去登录 / 注册',
      cancelText: '再逛逛',
    })
    if (ok) {
      router.push(`/auth?redirect=${encodeURIComponent(targetPath)}`)
    }
    return
  }
  router.push(targetPath)
}

async function openQuickCoop(rom) {
  if (!rom?.id) return
  if (!isAuthed.value) {
    const gameTitle = titleFor(rom)?.titleZh || rom.title || '这款游戏'
    const ok = await dialog.confirm({
      title: '登录后即可开房联机',
      message: `创建联机房间并邀请好友一起玩《${gameTitle}》需要先登录。登录后会自动回到这款游戏。`,
      confirmText: '去登录 / 注册',
      cancelText: '再逛逛',
    })
    if (ok) {
      router.push(`/auth?redirect=${encodeURIComponent(`/play/${rom.id}`)}`)
    }
    return
  }
  if (quickCoopBusyId.value !== null) return
  if (typeof api?.roomCreate !== 'function') {
    router.push('/rooms')
    return
  }
  quickCoopBusyId.value = rom.id
  try {
    const hostName = user?.value?.username || '玩家'
    const gameTitle = titleFor(rom)?.titleZh || rom.title || '联机房'
    const created = await api.roomCreate({
      name: `${hostName} 的 ${gameTitle}`.slice(0, 60),
      romId: Number(rom.id),
      isPublic: true,
      allowPlay: true,
    })
    if (created?.code) {
      router.push(`/play/${rom.id}?room=${encodeURIComponent(created.code)}`)
    } else {
      router.push('/rooms')
    }
  } catch (error) {
    toast.error(formatApiError(error, '创建房间失败，请稍后重试'))
  } finally {
    quickCoopBusyId.value = null
  }
}

function onCardKeydown(event, rom) {
  if (event.target !== event.currentTarget) return
  if (event.key !== 'Enter' && event.key !== ' ') return
  event.preventDefault()
  play(rom)
}

watch(query, (val) => {
  if (hydratingFromRoute) return
  if (searchDebounceTimer) clearTimeout(searchDebounceTimer)
  if (val.trim() === '') {
    debouncedQuery.value = ''
    return
  }
  searchDebounceTimer = setTimeout(() => {
    debouncedQuery.value = val
    searchDebounceTimer = null
  }, SEARCH_DEBOUNCE_MS)
})

watch([debouncedQuery, activeTab, platformFilter, coreFilter, sortOrder], () => {
  if (!mountedOnce || hydratingFromRoute) return
  syncRouteQuery()
  loadFirstPage()
})

watch(variantFilter, () => {
  if (!mountedOnce || hydratingFromRoute) return
  syncRouteQuery()
})

watch(loadMoreSentinel, () => {
  setupIntersectionObserver()
})

watch(
  [() => recentIds.value.length, isAuthed],
  ([recentLen, authed]) => {
    if (activeTab.value === 'recent' && recentLen === 0) {
      activeTab.value = 'all'
    } else if (activeTab.value === 'favorites' && !authed) {
      activeTab.value = 'all'
    }
  },
)

watch(
  () => user?.value?.id ?? null,
  (nextId, prevId) => {
    if (!mountedOnce || nextId === prevId) return
    lastAuthUserId = nextId
    refreshRecentPlays()
    if (!nextId) {
      favoriteTotal.value = 0
      if (activeTab.value === 'favorites') activeTab.value = 'all'
    } else {
      fetchFavoriteBadgeCount()
    }
    loadFirstPage()
    lobbyBannerRef.value?.refresh?.()
  },
)

onMounted(() => {
  lastAuthUserId = user?.value?.id ?? null
  refreshRecentPlays()
  readFiltersFromRoute()
  mountedOnce = true
  loadFirstPage()
  if (isAuthed.value) {
    fetchFavoriteBadgeCount()
  }
})

onActivated(() => {
  if (skipInitialActivated) {
    skipInitialActivated = false
    return
  }
  if (!mountedOnce) return
  const currentId = user?.value?.id ?? null
  refreshRecentPlays()
  lobbyBannerRef.value?.refresh?.()
  if (currentId !== lastAuthUserId) {
    lastAuthUserId = currentId
    if (!currentId) {
      favoriteTotal.value = 0
      if (activeTab.value === 'favorites') activeTab.value = 'all'
    } else {
      fetchFavoriteBadgeCount()
    }
    loadFirstPage()
  } else {
    if (isAuthed.value) fetchFavoriteBadgeCount()
    loadFirstPage({ preserveRoms: true })
  }
})

onBeforeUnmount(() => {
  listSeq++
  listAbortController?.abort()
  favAbortController?.abort()
  if (searchDebounceTimer) clearTimeout(searchDebounceTimer)
  if (intersectionObserver) {
    intersectionObserver.disconnect()
    intersectionObserver = null
  }
})
</script>

<style scoped>
.gallery-page {
  --arcade-black: var(--bg-0, #05080c);
  --arcade-panel: var(--bg-1, #0a1016);
  --arcade-raised: var(--bg-2, #101922);
  --arcade-line: var(--border, #1c3038);
  --arcade-line-strong: var(--border-strong, #31505b);
  --arcade-text: var(--text-primary, #f1f8fa);
  --arcade-muted: var(--text-secondary, #b5c7cc);
  --arcade-dim: var(--text-tertiary, #8fa3aa);
  --arcade-cyan: var(--accent, #21e6ff);
  --arcade-magenta: var(--sys-pink, #ff3bbd);
  --arcade-amber: var(--amber, #ffc247);
  --arcade-amber-text: var(--amber-text, var(--sys-yellow, #ffc247));
  --arcade-green: var(--sys-green, #4dff88);
  --arcade-green-text: var(--success-text, var(--sys-green, #4dff88));
  --arcade-green-soft: color-mix(in srgb, var(--sys-green, #4dff88) 12%, transparent);
  --arcade-green-border: color-mix(in srgb, var(--sys-green, #4dff88) 42%, transparent);
  --arcade-input-bg: var(--bg-0, #070c11);
  --arcade-disabled: color-mix(in srgb, var(--text-primary, #f1f8fa) 55%, var(--bg-0, #05080c));
  position: relative;
  isolation: isolate;
  min-height: calc(100vh - var(--header-h));
  min-height: calc(100dvh - var(--header-h));
  overflow-x: clip;
  color: var(--arcade-text);
  background: var(--arcade-black);
}

.gallery-page,
.gallery-page * {
  letter-spacing: 0;
}

.gallery-page::before {
  position: absolute;
  z-index: 0;
  inset: 0;
  content: '';
  pointer-events: none;
  opacity: 0.36;
  background-image:
    linear-gradient(color-mix(in srgb, var(--arcade-cyan) 6%, transparent) 1px, transparent 1px),
    linear-gradient(90deg, color-mix(in srgb, var(--arcade-cyan) 6%, transparent) 1px, transparent 1px);
  background-size: 32px 32px;
}

.gallery-inner {
  position: relative;
  z-index: 1;
  max-width: 1500px;
  padding-bottom: 64px;
}

.gallery-head {
  display: flex;
  align-items: end;
  justify-content: space-between;
  gap: 24px;
  padding: 24px 0 16px;
  border-bottom: 1px solid var(--arcade-line);
}

.gallery-heading { min-width: 0; }

.gallery-kicker {
  display: flex;
  align-items: center;
  gap: 7px;
  margin-bottom: 4px;
  color: var(--arcade-cyan);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 700;
}

.status-led {
  width: 7px;
  height: 7px;
  flex: 0 0 7px;
  border-radius: 50%;
  background: var(--arcade-green);
}

.page-title {
  margin: 0;
  color: var(--arcade-text);
  font-size: 28px;
  font-weight: 760;
  line-height: 1.15;
}

.gallery-subtitle {
  margin: 6px 0 0;
  min-height: 20px;
  color: var(--arcade-muted);
  font-size: 13px;
  line-height: 1.45;
}

.gallery-count {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-height: 20px;
  margin: 5px 0 0;
  color: var(--arcade-dim);
  font-family: var(--font-mono);
  font-size: 12px;
}

.gallery-count strong {
  color: var(--arcade-amber-text);
  font-size: 14px;
  font-variant-numeric: tabular-nums;
}

.gallery-head-actions {
  display: flex;
  align-items: center;
  justify-content: end;
  gap: 10px;
  min-width: 0;
}

.search-box {
  display: flex;
  align-items: center;
  gap: 9px;
  width: min(380px, 40vw);
  min-height: 40px;
  padding: 0 11px;
  color: var(--arcade-dim);
  background: var(--arcade-input-bg);
  border: 1px solid var(--arcade-line-strong);
  border-radius: 6px;
  transition: border-color var(--t-fast), box-shadow var(--t-fast);
}

.search-box:focus-within {
  color: var(--arcade-cyan);
  border-color: var(--arcade-cyan);
  box-shadow: 0 0 0 3px var(--accent-ring, rgba(33, 230, 255, 0.16));
}

.search-box input {
  width: 100%;
  min-width: 0;
  min-height: 38px;
  padding: 0;
  color: var(--arcade-text);
  background: transparent;
  border: 0;
  outline: 0;
  font-family: inherit;
  font-size: 13px;
}

.search-box input::placeholder { color: var(--arcade-dim); }

.library-action,
.clear-filters,
.advanced-toggle,
.load-more-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 7px;
  min-height: 38px;
  padding: 0 14px;
  color: var(--amber-ink, #191004);
  background: var(--arcade-amber);
  border: 1px solid var(--amber-border, #d97706);
  border-radius: var(--r-sm, 6px);
  font-family: inherit;
  font-size: 13px;
  font-weight: 750;
  text-decoration: none;
  white-space: nowrap;
  cursor: pointer;
  transition: background var(--t-fast), border-color var(--t-fast), box-shadow var(--t-fast);
}

.library-action:hover {
  color: #191004;
  background: #ffd371;
}

.library-action:focus-visible,
.clear-filters:focus-visible,
.advanced-toggle:focus-visible,
.load-more-btn:focus-visible {
  outline: 2px solid var(--arcade-cyan);
  outline-offset: 2px;
}

.library-tabs {
  display: flex;
  align-items: stretch;
  min-width: 0;
  overflow-x: auto;
  overflow-y: hidden;
  border-bottom: 1px solid var(--arcade-line);
  scrollbar-width: none;
}

.library-tabs::-webkit-scrollbar { display: none; }

.library-tab {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  min-height: 44px;
  padding: 0 14px;
  color: var(--arcade-muted);
  background: transparent;
  border: 0;
  border-bottom: 2px solid transparent;
  font-family: inherit;
  font-size: 13px;
  font-weight: 550;
  white-space: nowrap;
  flex-shrink: 0;
  cursor: pointer;
}

.library-tab:hover:not(:disabled) { color: var(--arcade-text); }
.library-tab:disabled { color: var(--arcade-disabled); cursor: not-allowed; }
.library-tab.active {
  color: var(--arcade-cyan);
  border-bottom-color: var(--arcade-cyan);
  font-weight: 700;
}
.library-tab:focus-visible {
  outline: 2px solid var(--arcade-cyan);
  outline-offset: -3px;
}
.library-tab span {
  min-width: 22px;
  padding: 1px 6px;
  color: var(--arcade-muted);
  background: var(--arcade-raised);
  border: 1px solid var(--arcade-line);
  border-radius: 4px;
  font-family: var(--font-mono);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  text-align: center;
}
.favorite-tab svg { color: var(--arcade-amber-text); }

.filter-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: end;
  gap: 10px;
  padding: 12px 0 14px;
}

.advanced-filters {
  display: flex;
  flex-wrap: wrap;
  align-items: end;
  gap: 10px 14px;
  margin-bottom: 14px;
  padding: 12px;
  background: var(--arcade-panel);
  border: 1px solid var(--arcade-line);
  border-radius: 6px;
}

.filter-note {
  margin: 0;
  align-self: center;
  color: var(--arcade-dim);
  font-size: 12px;
}

.filter-control {
  display: grid;
  gap: 4px;
  min-width: 156px;
  color: var(--arcade-dim);
  font-size: 11px;
  font-weight: 600;
}

.filter-control select {
  width: 100%;
  min-height: 38px;
  padding: 0 28px 0 10px;
  overflow: hidden;
  color: var(--arcade-text);
  background: var(--arcade-input-bg);
  border: 1px solid var(--arcade-line-strong);
  border-radius: 6px;
  outline: 0;
  font-family: inherit;
  font-size: 13px;
  text-overflow: ellipsis;
}

.filter-control select:focus-visible {
  border-color: var(--arcade-cyan);
  box-shadow: 0 0 0 3px var(--accent-ring, rgba(33, 230, 255, 0.16));
}

.clear-filters,
.advanced-toggle,
.load-more-btn {
  color: var(--arcade-text);
  background: var(--arcade-panel);
  border-color: var(--arcade-line-strong);
  font-weight: 650;
}

.clear-filters:hover,
.advanced-toggle:hover,
.load-more-btn:hover:not(:disabled) {
  background: var(--arcade-raised);
  border-color: var(--arcade-cyan);
}

.advanced-count {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 18px;
  height: 18px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--arcade-cyan);
  color: var(--avatar-text, #05080c);
  font-size: 11px;
  font-weight: 700;
}

.game-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: 16px;
  align-items: stretch;
}

.game-card {
  position: relative;
  min-width: 0;
  overflow: hidden;
  color: var(--arcade-text);
  background: var(--arcade-panel);
  border: 1px solid var(--arcade-line);
  border-radius: 8px;
  outline: 0;
  box-shadow: 0 6px 18px rgba(0, 0, 0, 0.14);
  cursor: pointer;
  contain: layout paint style;
  transition: transform var(--t-fast) var(--ease-out), border-color var(--t-fast), box-shadow var(--t-fast);
}

.game-card::after {
  position: absolute;
  inset: 0 0 auto;
  height: 2px;
  content: '';
  pointer-events: none;
  background: var(--arcade-cyan);
  opacity: 0.72;
}
.game-card:nth-child(3n)::after { background: var(--arcade-magenta); }
.game-card:nth-child(5n)::after { background: var(--arcade-amber); }

.game-card:hover {
  z-index: 1;
  border-color: var(--arcade-line-strong);
  box-shadow: 0 12px 26px rgba(0, 0, 0, 0.22);
  transform: translateY(-2px);
}

.game-card:focus-visible {
  z-index: 2;
  border-color: var(--arcade-cyan);
  outline: 2px solid var(--arcade-cyan);
  outline-offset: 3px;
}

.thumbnail-frame {
  position: relative;
  display: grid;
  width: 100%;
  aspect-ratio: 4 / 3;
  overflow: hidden;
  place-items: center;
  background: var(--bg-2, #070c11);
  border-bottom: 1px solid var(--arcade-line);
}

.thumbnail-frame img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: contain;
  background: #020406;
}

.thumbnail-fallback {
  position: absolute;
  inset: 0;
  display: grid;
  place-content: center;
  gap: 6px;
  color: var(--arcade-cyan);
  background: var(--arcade-raised);
  text-align: center;
}
.thumbnail-fallback span {
  font-family: var(--font-mono);
  font-size: 36px;
  font-weight: 800;
  line-height: 1;
}
.thumbnail-fallback small {
  color: var(--arcade-dim);
  font-size: 11px;
  font-weight: 600;
}

.thumbnail-evidence {
  position: absolute;
  z-index: 2;
  bottom: 8px;
  left: 8px;
  max-width: calc(100% - 96px);
  padding: 2px 7px;
  overflow: hidden;
  color: #4dff88;
  background: rgba(5, 8, 12, 0.88);
  border: 1px solid rgba(77, 255, 136, 0.5);
  border-radius: 4px;
  font-size: 11px;
  font-weight: 650;
  line-height: 1.3;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.evidence-alias { color: #67e8f9; border-color: rgba(103, 232, 249, 0.55); }
.evidence-reference { color: #fcd34d; border-color: rgba(252, 211, 77, 0.6); }
.evidence-placeholder { color: #cbd5e1; border-color: rgba(203, 213, 225, 0.45); }

.favorite-button {
  position: absolute;
  z-index: 3;
  top: 6px;
  right: 6px;
  display: inline-grid;
  width: 36px;
  height: 36px;
  padding: 0;
  color: #f1f5f9;
  background: rgba(5, 8, 12, 0.84);
  border: 1px solid rgba(148, 163, 184, 0.45);
  border-radius: 6px;
  place-items: center;
  cursor: pointer;
  transition: color var(--t-fast), border-color var(--t-fast), background var(--t-fast);
}
.favorite-button:hover,
.favorite-button:focus-visible {
  color: #fcd34d;
  border-color: #fcd34d;
  outline: 0;
}
.favorite-button:focus-visible { box-shadow: 0 0 0 3px rgba(252, 211, 77, 0.3); }
.favorite-button.active { color: #fcd34d; border-color: rgba(252, 211, 77, 0.78); }
.favorite-button:disabled { opacity: 0.65; cursor: wait; }

.coop-quick-button {
  position: absolute;
  z-index: 3;
  right: 8px;
  bottom: 8px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-height: 30px;
  padding: 0 10px;
  color: #e0f7ff;
  background: rgba(5, 12, 18, 0.9);
  border: 1px solid rgba(33, 230, 255, 0.55);
  border-radius: 6px;
  font-family: inherit;
  font-size: 12px;
  font-weight: 700;
  white-space: nowrap;
  cursor: pointer;
  transition: color var(--t-fast), border-color var(--t-fast), background var(--t-fast);
}
.coop-quick-button:hover:not(:disabled),
.coop-quick-button:focus-visible {
  color: #03151a;
  background: #21e6ff;
  border-color: #9ff3ff;
  outline: 0;
}
.coop-quick-button:disabled {
  opacity: 0.65;
  cursor: wait;
}

.game-card-body {
  display: grid;
  gap: 10px;
  min-width: 0;
  padding: 12px;
}

.game-card-heading {
  display: grid;
  gap: 4px;
  min-width: 0;
}

.game-title {
  display: -webkit-box;
  min-height: 38px;
  margin: 0;
  overflow: hidden;
  color: var(--arcade-text);
  font-size: 15px;
  font-weight: 720;
  line-height: 1.3;
  text-overflow: ellipsis;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
}

.game-title-en {
  display: block;
  min-height: 15px;
  margin: 0;
  overflow: hidden;
  color: var(--arcade-dim);
  font-family: var(--font-mono);
  font-size: 11px;
  font-weight: 500;
  line-height: 1.35;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.variant-badges {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 2px;
}

.variant-badge {
  display: inline-flex;
  align-items: center;
  min-height: 20px;
  padding: 0 7px;
  color: var(--arcade-green-text);
  background: color-mix(in srgb, var(--arcade-green) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--arcade-green) 36%, transparent);
  border-radius: 4px;
  font-size: 11px;
  font-weight: 700;
  white-space: nowrap;
}
.variant-hack {
  color: var(--arcade-magenta);
  background: color-mix(in srgb, var(--arcade-magenta) 10%, transparent);
  border-color: color-mix(in srgb, var(--arcade-magenta) 40%, transparent);
}
.variant-bootleg,
.variant-experimental {
  color: var(--arcade-amber-text);
  background: color-mix(in srgb, var(--arcade-amber) 12%, transparent);
  border-color: color-mix(in srgb, var(--arcade-amber-text) 40%, transparent);
}
.variant-clone {
  color: var(--arcade-cyan);
  background: color-mix(in srgb, var(--arcade-cyan) 10%, transparent);
  border-color: color-mix(in srgb, var(--arcade-cyan) 38%, transparent);
}

.game-metadata {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  gap: 6px 10px;
  min-width: 0;
  margin: 0;
  padding-top: 9px;
  border-top: 1px solid var(--arcade-line);
}
.game-metadata div { min-width: 0; }
.game-metadata dt {
  margin: 0 0 1px;
  color: var(--arcade-dim);
  font-size: 11px;
  font-weight: 600;
}
.game-metadata dd {
  min-width: 0;
  margin: 0;
  overflow: hidden;
  color: var(--arcade-muted);
  font-size: 12px;
  line-height: 1.35;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.game-card-skeleton { cursor: default; }
.game-card-skeleton::after { display: none; }
.game-card-skeleton .thumbnail-frame { border-radius: 0; }
.gallery-page .skeleton {
  background: linear-gradient(
    90deg,
    color-mix(in srgb, var(--arcade-text) 9%, var(--arcade-panel)) 25%,
    color-mix(in srgb, var(--arcade-text) 18%, var(--arcade-panel)) 50%,
    color-mix(in srgb, var(--arcade-text) 9%, var(--arcade-panel)) 75%
  );
  background-size: 200% 100%;
  animation: gallery-shimmer 1.35s ease-in-out infinite;
  border-radius: 4px;
}
@keyframes gallery-shimmer {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}
.skeleton-lines {
  display: grid;
  gap: 8px;
  padding: 13px 12px 16px;
}
.skeleton-lines span { display: block; height: 12px; }
.skeleton-lines span:nth-child(1) { width: 78%; }
.skeleton-lines span:nth-child(2) { width: 52%; }
.skeleton-lines span:nth-child(3) { width: 66%; }

.gallery-empty {
  display: grid;
  min-height: 260px;
  padding: 32px 16px;
  place-content: center;
  justify-items: center;
  gap: 10px;
  border-top: 1px solid var(--arcade-line);
  border-bottom: 1px solid var(--arcade-line);
  text-align: center;
}
.gallery-empty h2 { margin: 0; font-size: 18px; color: var(--arcade-text); }
.empty-desc { margin: 0; font-size: 13px; color: var(--arcade-muted); }
.empty-code { color: var(--arcade-magenta); font-family: var(--font-mono); font-size: 12px; font-weight: 800; }
.empty-code--error { color: var(--arcade-amber-text); }

.load-more-bar {
  display: flex;
  justify-content: center;
  align-items: center;
  padding: 24px 0 8px;
}
.load-more-btn {
  min-height: 44px;
  padding: 0 24px;
}
.load-more-btn:disabled {
  opacity: 0.7;
  cursor: wait;
}
.load-more-error {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: center;
  gap: 10px;
  margin: 0;
  color: var(--arcade-amber-text);
  font-size: 13px;
}

@media (max-width: 900px) {
  .gallery-head { align-items: stretch; flex-direction: column; gap: 14px; }
  .gallery-head-actions { justify-content: stretch; }
  .search-box { width: 100%; }
}

@media (max-width: 768px), (pointer: coarse) {
  .search-box input,
  .filter-control select {
    font-size: 16px;
  }
  .search-box,
  .library-action,
  .clear-filters,
  .advanced-toggle,
  .filter-control select,
  .favorite-button,
  .coop-quick-button {
    min-height: 44px;
  }
  .favorite-button {
    width: 44px;
    height: 44px;
  }
}

@media (max-width: 600px) {
  .gallery-inner { padding: 0 12px 44px; }
  .gallery-head {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    grid-template-areas:
      "title action"
      "sub sub"
      "count count"
      "search search";
    align-items: center;
    gap: 5px 10px;
    padding: 10px 0 9px;
  }
  .gallery-heading,
  .gallery-head-actions {
    display: contents;
  }
  .gallery-kicker { display: none; }
  .page-title {
    grid-area: title;
    font-size: 21px;
    line-height: 1.2;
  }
  .gallery-subtitle {
    grid-area: sub;
    margin: 0;
    min-height: 0;
    font-size: 12px;
    line-height: 1.35;
  }
  .gallery-count {
    grid-area: count;
    margin: 0;
    min-height: 0;
    font-size: 11px;
  }
  .gallery-count strong { font-size: 12px; }
  .library-action {
    grid-area: action;
    min-height: 36px;
    padding: 0 11px;
    font-size: 12px;
  }
  .search-box {
    grid-area: search;
    width: 100%;
    max-width: none;
    min-height: 38px;
    margin-top: 2px;
  }
  .search-box input {
    min-height: 36px;
    font-size: 16px;
  }
  .library-tab {
    min-height: 38px;
    padding: 0 9px;
    gap: 5px;
    font-size: 12.5px;
  }
  .library-tab span {
    min-width: 18px;
    padding: 0 5px;
    font-size: 11px;
  }
  .filter-bar {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
    align-items: center;
    gap: 6px;
    padding: 8px 0 10px;
  }
  .filter-label {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip: rect(0, 0, 0, 0);
    white-space: nowrap;
    border: 0;
  }
  .filter-control { min-width: 0; }
  .filter-control select {
    min-height: 38px;
    padding: 0 22px 0 8px;
    font-size: 16px;
  }
  .advanced-filters { display: grid; grid-template-columns: minmax(0, 1fr); gap: 8px; padding: 10px; }
  .advanced-toggle {
    width: auto;
    min-height: 38px;
    padding: 0 10px;
    font-size: 12px;
  }
  .clear-filters {
    grid-column: 1 / -1;
    width: 100%;
    min-height: 36px;
  }
  .game-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }
  .thumbnail-fallback {
    padding-bottom: 24px;
    gap: 4px;
  }
  .thumbnail-fallback span {
    font-size: 28px;
  }
  .favorite-button {
    top: 5px;
    right: 5px;
    width: 34px;
    height: 34px;
  }
  .coop-quick-button {
    right: 5px;
    bottom: 5px;
    min-height: 28px;
    padding: 0 7px;
    font-size: 11px;
  }
  .game-card-body {
    gap: 6px;
    padding: 8px 9px;
  }
  .game-title {
    min-height: 34px;
    font-size: 13px;
    line-height: 1.3;
  }
  .game-title-en {
    font-size: 11px;
  }
  .game-metadata {
    padding-top: 6px;
    gap: 4px 6px;
  }
  .game-metadata dt { font-size: 10px; }
  .game-metadata dd { font-size: 11px; }
}

@media (prefers-reduced-motion: reduce) {
  .game-card,
  .library-action,
  .clear-filters,
  .advanced-toggle,
  .load-more-btn { transition: none; }
  .game-card:hover { transform: none; }
  .gallery-page .skeleton { animation: none; }
}
</style>
