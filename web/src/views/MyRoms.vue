<template>
  <main class="my-page container">
    <header class="page-head">
      <div>
        <h1 class="page-title">我的游戏</h1>
        <p class="page-sub" data-testid="my-roms-subtitle">{{ pageSubtitle }}</p>
      </div>
      <div class="page-head-actions">
        <button type="button" class="btn btn-primary" data-testid="open-upload-btn" @click="openUpload">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/></svg>
          上传游戏
        </button>
      </div>
    </header>

    <div
      v-if="!isUserAdmin && quotaBytes > 0"
      class="panel-card quota-banner"
      :class="{ 'is-over': usedBytes >= quotaBytes, 'is-warn': usedBytes < quotaBytes && quotaPercent >= 85 }"
      data-testid="my-quota-bar"
    >
      <div class="quota-meta">
        <span>存储空间：已用 {{ fmtSize(usedBytes) }} / {{ fmtSize(quotaBytes) }}</span>
        <span class="mono">{{ quotaPercent }}%</span>
      </div>
      <div
        class="quota-track"
        role="progressbar"
        aria-label="存储空间使用进度"
        :aria-valuenow="quotaPercent"
        aria-valuemin="0"
        aria-valuemax="100"
      >
        <div class="quota-fill" :style="{ width: `${quotaPercent}%` }"></div>
      </div>
      <p class="quota-note">回收站中的游戏仍占存储空间，永久删除后才会释放。</p>
    </div>

    <div class="tabs" role="tablist" aria-label="我的游戏分类">
      <button
        type="button"
        role="tab"
        class="tab"
        :class="{ active: activeTab === 'active' }"
        :aria-selected="activeTab === 'active'"
        data-testid="tab-active"
        @click="onSwitchActive"
      >
        全部 <span class="n">{{ activeTotal }}</span>
      </button>
      <button
        type="button"
        role="tab"
        class="tab"
        :class="{ active: activeTab === 'trash' }"
        :aria-selected="activeTab === 'trash'"
        data-testid="tab-trash"
        @click="onSwitchTrash"
      >
        <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-2 14a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6M14 11v6"/><path d="M9 6V4a2 2 0 0 1 2-2h2a2 2 0 0 1 2 2v2"/></svg>
        回收站 <span class="n" data-testid="trash-count-badge">{{ trashCount }}</span>
      </button>
      <button
        type="button"
        role="tab"
        class="tab"
        :class="{ active: activeTab === 'saves' }"
        :aria-selected="activeTab === 'saves'"
        data-testid="tab-saves"
        @click="onSwitchSaves"
      >
        我的存档 <span v-if="savesLoaded" class="n" data-testid="saves-count-badge">{{ savesTotal }}</span>
      </button>
    </div>

    <!-- Active games -->
    <section v-if="activeTab === 'active'" role="tabpanel" aria-label="我的游戏列表">
      <div class="filter-bar">
        <div class="search-wrap">
          <input
            v-model="searchQuery"
            type="search"
            class="filter-input"
            aria-label="搜索我的游戏"
            data-testid="my-roms-search"
            placeholder="搜索游戏名、拼音或文件名…"
          />
          <button
            v-if="searchQuery"
            type="button"
            class="search-clear"
            aria-label="清空搜索"
            @click="clearActiveSearch"
          >
            ×
          </button>
        </div>
        <select
          v-model="platformFilter"
          class="filter-select"
          aria-label="按平台筛选"
          data-testid="my-roms-platform-filter"
          @change="onActiveFilterChange"
        >
          <option value="">全部平台</option>
          <option v-for="[id] in platformList" :key="id" :value="id">
            {{ platformFilterLabel(id) }}
          </option>
        </select>
      </div>

      <div v-if="loading" class="panel-card state-card" role="status">
        <div class="spinner" aria-hidden="true"></div>
        <p>加载中…</p>
      </div>
      <div v-else-if="loadError" class="panel-card state-card" role="alert" data-testid="my-roms-error">
        <h3>加载失败</h3>
        <p>{{ loadError }}</p>
        <button type="button" class="btn btn-primary btn-sm" @click="load()">重试</button>
      </div>
      <div v-else-if="!roms.length" class="panel-card state-card">
        <div class="empty-icon" aria-hidden="true">
          <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/></svg>
        </div>
        <template v-if="hasActiveFilter">
          <h3>没有找到匹配的游戏</h3>
          <p>换个关键词或平台试试</p>
          <button type="button" class="btn btn-sm" @click="resetActiveFilters">清除筛选</button>
        </template>
        <template v-else>
          <h3>还没有上传过游戏</h3>
          <p>把 .nes / .zip / .gba / .chd 等游戏文件上传进来即可开始游玩</p>
          <button type="button" class="btn btn-primary btn-sm" @click="openUpload">选择文件</button>
        </template>
      </div>
      <template v-else>
        <div class="panel-card rom-table">
          <div class="trow trow-head">
            <span class="col-check">封面</span>
            <span>游戏</span>
            <span>平台</span>
            <span>大小</span>
            <span>上传时间</span>
            <span>公开</span>
            <span class="col-actions">操作</span>
          </div>
          <div v-for="rom in roms" :key="rom.id" class="trow" :data-testid="`my-rom-row-${rom.id}`">
            <span class="col-check">
              <label class="rom-cover-slot" :title="'点击上传或更换 ' + rom.title + ' 的封面图'">
                <img
                  v-if="rom.thumbnailUrl"
                  :src="rom.thumbnailUrl"
                  :alt="rom.title + ' 封面'"
                  class="rom-cover-img"
                  loading="lazy"
                />
                <span v-else class="rom-cover-empty" :style="{ '--pc': platformColor(rom.platform) }">
                  {{ (rom.title || '?').slice(0, 1).toUpperCase() }}
                </span>
                <input
                  type="file"
                  accept="image/png,image/jpeg,image/webp"
                  class="sr-only"
                  :aria-label="`上传或更换 ${rom.title} 的封面图`"
                  :data-testid="`cover-file-input-${rom.id}`"
                  @change="onCoverSelected(rom, $event)"
                />
              </label>
            </span>
            <div class="col-title">
              <div v-if="editingId === rom.id" class="rt-edit">
                <input
                  ref="editInput"
                  v-model.trim="editTitle"
                  class="rt-input"
                  maxlength="128"
                  :aria-label="`重命名 ${rom.title}`"
                  @keydown.enter.prevent="onRenameEnter($event, rom)"
                  @keydown.esc.prevent="cancelEdit"
                  @blur="saveTitle(rom)"
                />
              </div>
              <button
                v-else
                type="button"
                class="rt"
                :title="rom.title + ' · 点击重命名'"
                @click="startEdit(rom)"
              >
                <span class="rt-text">{{ rom.title }}</span>
                <svg class="rt-pen" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"/><path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z"/></svg>
              </button>
              <div class="rf">
                <span>{{ rom.fileName }}</span>
                <span aria-hidden="true"> · </span>
                <span>{{ buildStatusLabel(rom) }}</span>
                <span v-if="rom.versionCount > 0" class="meta-pill">含 {{ rom.versionCount }} 个版本</span>
              </div>
            </div>
            <div class="col-plat">
              <span class="plat-badge">
                <span class="pdot" :style="{ background: platformColor(rom.platform) }" aria-hidden="true"></span>
                {{ platformLabel(rom.platform) }}
              </span>
            </div>
            <div class="col-size muted">{{ fmtSize(rom.fileSize) }}</div>
            <div class="col-time muted">{{ fmtTime(rom.createdAt) }}</div>
            <div class="col-public">
              <label class="switch" :title="publicToggleTitle(rom)">
                <input
                  type="checkbox"
                  :checked="Boolean(rom.isPublic)"
                  :disabled="publicBusyIds.has(rom.id) || (!canPublishRom(rom) && !rom.isPublic)"
                  :aria-label="`${rom.title} 公开状态`"
                  :data-testid="`public-toggle-${rom.id}`"
                  @change="togglePublic(rom, $event.target.checked, $event)"
                />
                <span class="track"><span class="thumb"></span></span>
                <span class="switch-label" :class="{ 'is-pub': rom.isPublic }">
                  {{ rom.isPublic ? '公开' : '私密' }}
                </span>
              </label>
            </div>
            <div class="col-actions">
              <button
                type="button"
                class="btn btn-sm"
                data-testid="upload-cover-btn"
                :disabled="uploadingCoverId === rom.id"
                @click="triggerCoverPicker(rom.id)"
              >
                {{ uploadingCoverId === rom.id ? '上传中…' : '封面' }}
              </button>
              <button type="button" class="btn btn-sm" @click="play(rom)">试玩</button>
              <button
                type="button"
                class="btn btn-sm btn-danger"
                :disabled="actionBusyIds.has(rom.id)"
                @click="remove(rom)"
              >
                删除
              </button>
            </div>
          </div>
        </div>

        <nav v-if="activeTotalPages > 1" class="pager" aria-label="我的游戏分页" data-testid="my-roms-pager">
          <button type="button" class="btn btn-sm" :disabled="activePage <= 1 || loading" @click="goActivePage(activePage - 1)">
            上一页
          </button>
          <span class="pager-info">第 {{ activePage }} / {{ activeTotalPages }} 页 · 共 {{ activeTotal }} 个</span>
          <button type="button" class="btn btn-sm" :disabled="!activeHasMore && activePage >= activeTotalPages" @click="goActivePage(activePage + 1)">
            下一页
          </button>
        </nav>
      </template>
    </section>

    <!-- Trash -->
    <section v-else-if="activeTab === 'trash'" role="tabpanel" aria-label="回收站列表">
      <div class="trash-hint">
        回收站中的游戏仍占存储空间，永久删除后才会释放。恢复可将其放回「我的游戏」；若已被管理员下架，普通玩家无法自行恢复。有联机房间、分支版本或活跃存档引用的游戏暂时无法永久删除。
      </div>

      <div class="filter-bar">
        <div class="search-wrap">
          <input
            v-model="trashSearchQuery"
            type="search"
            class="filter-input"
            aria-label="搜索回收站"
            data-testid="trash-search"
            placeholder="搜索回收站游戏名或拼音…"
          />
          <button
            v-if="trashSearchQuery"
            type="button"
            class="search-clear"
            aria-label="清空搜索"
            @click="clearTrashSearch"
          >
            ×
          </button>
        </div>
        <select
          v-model="trashPlatformFilter"
          class="filter-select"
          aria-label="回收站按平台筛选"
          @change="onTrashFilterChange"
        >
          <option value="">全部平台</option>
          <option v-for="[id] in platformList" :key="id" :value="id">
            {{ platformFilterLabel(id) }}
          </option>
        </select>
      </div>

      <div v-if="trashLoading" class="panel-card state-card" role="status">
        <div class="spinner" aria-hidden="true"></div>
        <p>加载中…</p>
      </div>
      <div v-else-if="trashError" class="panel-card state-card" role="alert" data-testid="trash-error">
        <h3>加载失败</h3>
        <p>{{ trashError }}</p>
        <button type="button" class="btn btn-primary btn-sm" @click="loadTrash()">重试</button>
      </div>
      <div v-else-if="!trashRoms.length" class="panel-card state-card">
        <div class="empty-icon" aria-hidden="true">
          <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-2 14a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6M14 11v6"/></svg>
        </div>
        <template v-if="hasTrashFilter">
          <h3>没有找到匹配的已删游戏</h3>
          <button type="button" class="btn btn-sm" @click="resetTrashFilters">清除筛选</button>
        </template>
        <template v-else>
          <h3>回收站是空的</h3>
          <p>删除的游戏会暂时存放在这里，未彻底删除前仍占存储空间</p>
        </template>
      </div>
      <template v-else>
        <div class="panel-card rom-table">
          <div class="trow trow-head trow-trash">
            <span class="col-check"></span>
            <span>游戏</span>
            <span>平台</span>
            <span>大小</span>
            <span>删除时间</span>
            <span class="col-actions">操作</span>
          </div>
          <div v-for="rom in trashRoms" :key="rom.id" class="trow trow-trash" :data-testid="`trash-rom-row-${rom.id}`">
            <span class="col-check">
              <span class="pdot" :style="{ background: platformColor(rom.platform) }" aria-hidden="true"></span>
            </span>
            <div class="col-title">
              <div class="rt-static">
                <span class="rt-text">{{ rom.title }}</span>
                <span
                  v-if="rom.removedByAdminAt"
                  class="status-badge is-danger"
                  data-testid="removed-by-admin-badge"
                >
                  已被管理员下架
                </span>
              </div>
              <div class="rf">
                <span>{{ rom.fileName }}</span>
                <template v-if="rom.removedByAdminAt">
                  <span> · 下架于 {{ fmtTime(rom.removedByAdminAt) }}</span>
                </template>
              </div>
            </div>
            <div class="col-plat">
              <span class="plat-badge">
                <span class="pdot" :style="{ background: platformColor(rom.platform) }" aria-hidden="true"></span>
                {{ platformLabel(rom.platform) }}
              </span>
            </div>
            <div class="col-size muted">{{ fmtSize(rom.fileSize) }}</div>
            <div class="col-time muted">{{ fmtTime(rom.updatedAt) }}</div>
            <div class="col-actions">
              <button
                type="button"
                class="btn btn-sm btn-primary"
                :disabled="actionBusyIds.has(rom.id) || (Boolean(rom.removedByAdminAt) && !isUserAdmin)"
                :title="rom.removedByAdminAt && !isUserAdmin ? '已被管理员下架，无法自行恢复' : '恢复该游戏'"
                @click="restore(rom)"
              >
                恢复
              </button>
              <button
                type="button"
                class="btn btn-sm btn-danger"
                :disabled="actionBusyIds.has(rom.id)"
                @click="purge(rom)"
              >
                永久删除
              </button>
            </div>
          </div>
        </div>

        <nav v-if="trashTotalPages > 1" class="pager" aria-label="回收站分页">
          <button type="button" class="btn btn-sm" :disabled="trashPage <= 1 || trashLoading" @click="goTrashPage(trashPage - 1)">
            上一页
          </button>
          <span class="pager-info">第 {{ trashPage }} / {{ trashTotalPages }} 页 · 共 {{ trashListTotal }} 个</span>
          <button type="button" class="btn btn-sm" :disabled="!trashHasMore && trashPage >= trashTotalPages" @click="goTrashPage(trashPage + 1)">
            下一页
          </button>
        </nav>
      </template>
    </section>

    <!-- My saves (including saves from older overwritten builds) -->
    <section v-else-if="activeTab === 'saves'" role="tabpanel" aria-label="我的存档列表">
      <div class="saves-hint">
        覆盖或更换游戏版本后，旧版本的存档仍保留在这里；点击「下载」可保存备份文件。
      </div>

      <div class="filter-bar">
        <div class="search-wrap">
          <input
            v-model="savesSearchQuery"
            type="search"
            class="filter-input"
            aria-label="搜索我的存档"
            data-testid="saves-search"
            placeholder="搜索存档对应的游戏名或拼音…"
          />
          <button
            v-if="savesSearchQuery"
            type="button"
            class="search-clear"
            aria-label="清空搜索"
            @click="clearSavesSearch"
          >
            ×
          </button>
        </div>
        <select
          v-model="savesPlatformFilter"
          class="filter-select"
          aria-label="存档按平台筛选"
          @change="onSavesFilterChange"
        >
          <option value="">全部平台</option>
          <option v-for="[id] in platformList" :key="id" :value="id">
            {{ platformFilterLabel(id) }}
          </option>
        </select>
      </div>

      <div v-if="savesLoading" class="panel-card state-card" role="status">
        <div class="spinner" aria-hidden="true"></div>
        <p>加载中…</p>
      </div>
      <div v-else-if="savesError" class="panel-card state-card" role="alert" data-testid="saves-error">
        <h3>加载失败</h3>
        <p>{{ savesError }}</p>
        <button type="button" class="btn btn-primary btn-sm" @click="loadSaves()">重试</button>
      </div>
      <div v-else-if="!saves.length" class="panel-card state-card">
        <div class="empty-icon" aria-hidden="true">
          <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z"/><polyline points="17 21 17 13 7 13 7 21"/><polyline points="7 3 7 8 15 8"/></svg>
        </div>
        <template v-if="hasSavesFilter">
          <h3>没有找到匹配的存档</h3>
          <button type="button" class="btn btn-sm" @click="resetSavesFilters">清除筛选</button>
        </template>
        <template v-else>
          <h3>还没有云端存档</h3>
          <p>游玩时保存进度，存档会出现在这里</p>
        </template>
      </div>
      <template v-else>
        <div class="panel-card rom-table">
          <div class="trow trow-head trow-save">
            <span class="col-check">截图</span>
            <span>游戏 / 槽位</span>
            <span>平台</span>
            <span>大小</span>
            <span>更新时间</span>
            <span class="col-actions">操作</span>
          </div>
          <div
            v-for="save in saves"
            :key="save.id"
            class="trow trow-save"
            :data-testid="`my-save-row-${save.id}`"
          >
            <span class="col-check">
              <div class="save-thumb">
                <img
                  v-if="save.hasThumbnail && save.thumbnailUrl"
                  :src="save.thumbnailUrl"
                  :alt="`${save.romTitle} 存档截图`"
                  class="rom-cover-img"
                  loading="lazy"
                />
                <span v-else class="save-thumb-empty">
                  {{ save.slot === 0 ? '自动' : (save.slot < 0 ? '记忆' : `#${save.slot}`) }}
                </span>
              </div>
            </span>
            <div class="col-title">
              <div class="rt-static">
                <span class="rt-text">{{ save.romTitle }}</span>
                <span v-if="!save.isCurrentBuild" class="status-badge is-warn">旧版本存档</span>
                <span v-if="!save.romAvailable" class="status-badge is-muted">游戏不可用</span>
              </div>
              <div class="rf">
                <span>{{ formatSaveSlot(save.slot) }}</span>
                <span v-if="save.versionLabel"> · {{ save.versionLabel }}</span>
                <span v-if="!save.isCurrentBuild"> · 历史版本</span>
              </div>
            </div>
            <div class="col-plat">
              <span class="plat-badge">
                <span class="pdot" :style="{ background: platformColor(save.platform) }" aria-hidden="true"></span>
                {{ platformLabel(save.platform) }}
              </span>
            </div>
            <div class="col-size muted">{{ fmtSize(save.size) }}</div>
            <div class="col-time muted">{{ fmtTime(save.updatedAt) }}</div>
            <div class="col-actions">
              <button
                type="button"
                class="btn btn-sm"
                :disabled="downloadingSaveId === save.id"
                @click="downloadSave(save)"
              >
                {{ downloadingSaveId === save.id ? '下载中…' : '下载' }}
              </button>
              <button
                v-if="save.romAvailable"
                type="button"
                class="btn btn-sm btn-primary"
                @click="playSave(save)"
              >
                进入游戏
              </button>
            </div>
          </div>
        </div>

        <nav v-if="savesTotalPages > 1" class="pager" aria-label="我的存档分页">
          <button type="button" class="btn btn-sm" :disabled="savesPage <= 1 || savesLoading" @click="goSavesPage(savesPage - 1)">
            上一页
          </button>
          <span class="pager-info">第 {{ savesPage }} / {{ savesTotalPages }} 页 · 共 {{ savesTotal }} 个</span>
          <button type="button" class="btn btn-sm" :disabled="!savesHasMore && savesPage >= savesTotalPages" @click="goSavesPage(savesPage + 1)">
            下一页
          </button>
        </nav>
      </template>
    </section>

    <UploadDialog v-if="showUpload" @close="showUpload = false" @uploaded="onUploaded" />
  </main>
</template>

<script setup>
import { ref, computed, onMounted, onBeforeUnmount, nextTick, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client.js'
import { useAuth } from '../composables/useAuth.js'
import { useSettings } from '../composables/useSettings.js'
import { useDialog, useToast } from '../composables/useDialog.js'
import { platforms, getPlatform } from '../constants/platforms.js'
import { fmtSize, fmtTime } from '../utils/format.js'
import UploadDialog from '../components/UploadDialog.vue'

const PAGE_SIZE = 20

const router = useRouter()
const auth = useAuth() || {}
const { user, isAdmin, refresh: refreshAuth } = auth
const { settings } = useSettings()
const dialog = useDialog()
const toast = useToast()

const PLATFORM_FILTER_LABELS = {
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
  gamegear: '世嘉 GG',
  psx: '索尼 PS1',
}

const isUserAdmin = computed(() => Boolean(isAdmin?.value || user?.value?.role === 'admin'))
const canUserPublish = computed(() =>
  Boolean(
    isUserAdmin.value ||
    settings?.value?.allowUserPublicUpload === true ||
    settings?.value?.allowUserPublicUpload === '1',
  ),
)
const pageSubtitle = computed(() => (
  canUserPublish.value
    ? '上传并管理自己的游戏，公开后其他玩家也能一起玩'
    : '上传并管理自己的游戏，自己游玩或开房邀好友即可一起玩'
))
const platformList = computed(() => Object.entries(platforms))

function platformFilterLabel(id) {
  return PLATFORM_FILTER_LABELS[id] || getPlatform(id).displayName || id
}

const activeTab = ref('active')
const showUpload = ref(false)

// Active games state
const roms = ref([])
const activeTotal = ref(0)
const activePage = ref(1)
const activeHasMore = ref(false)
const searchQuery = ref('')
const platformFilter = ref('')
const loading = ref(true)
const loadError = ref('')

// Trash state
const trashRoms = ref([])
const trashCount = ref(0)
const trashListTotal = ref(0)
const trashPage = ref(1)
const trashHasMore = ref(false)
const trashSearchQuery = ref('')
const trashPlatformFilter = ref('')
const trashLoading = ref(false)
const trashLoaded = ref(false)
const trashError = ref('')

// Saves history state
const saves = ref([])
const savesTotal = ref(0)
const savesPage = ref(1)
const savesHasMore = ref(false)
const savesSearchQuery = ref('')
const savesPlatformFilter = ref('')
const savesLoading = ref(false)
const savesLoaded = ref(false)
const savesError = ref('')
const downloadingSaveId = ref(null)

// Quota state
const mineUsedBytes = ref(null)
const mineQuotaBytes = ref(null)

// Per-row interaction state
const editingId = ref(null)
const editTitle = ref('')
const editInput = ref(null)
const uploadingCoverId = ref(null)
const publicBusyIds = ref(new Set())
const actionBusyIds = ref(new Set())

// Race control
let activeController = null
let activeEpoch = 0
let trashController = null
let trashEpoch = 0
let savesController = null
let savesEpoch = 0
let activeSearchTimer = null
let trashSearchTimer = null
let savesSearchTimer = null
let unmounted = false

const usedBytes = computed(() => {
  const raw = mineUsedBytes.value ?? user?.value?.usedBytes ?? 0
  const n = Number(raw)
  return Number.isFinite(n) && n >= 0 ? n : 0
})
const quotaBytes = computed(() => {
  if (isUserAdmin.value) return 0
  const raw = mineQuotaBytes.value ?? user?.value?.quotaBytes ?? settings?.value?.defaultUserQuotaBytes ?? 0
  const n = Number(raw)
  return Number.isFinite(n) && n > 0 ? n : 0
})
const quotaPercent = computed(() =>
  quotaBytes.value > 0
    ? Math.min(100, Math.round((usedBytes.value / quotaBytes.value) * 100))
    : 0,
)

const activeTotalPages = computed(() => Math.max(1, Math.ceil(activeTotal.value / PAGE_SIZE)))
const trashTotalPages = computed(() => Math.max(1, Math.ceil(trashListTotal.value / PAGE_SIZE)))
const savesTotalPages = computed(() => Math.max(1, Math.ceil(savesTotal.value / PAGE_SIZE)))

const hasActiveFilter = computed(() => Boolean(searchQuery.value.trim() || platformFilter.value))
const hasTrashFilter = computed(() => Boolean(trashSearchQuery.value.trim() || trashPlatformFilter.value))
const hasSavesFilter = computed(() => Boolean(savesSearchQuery.value.trim() || savesPlatformFilter.value))

function friendlyError(err, fallback = '操作失败，请重试') {
  if (err?.code === 'removed_by_admin') return '该游戏已被管理员下架，无法自行恢复'
  if (err?.code === 'rom_exists') return '已存在同名在架游戏，请先处理冲突后再试'
  if (err?.code === 'rate_limited') return '操作太频繁，请稍后再试'
  if (err?.code === 'network_error') return '网络连接失败，请检查网络后重试'
  if (err?.code === 'timeout') return '请求超时，请检查网络后重试'
  if (err?.code === 'forbidden') return err?.message || '无权执行该操作'
  return err?.message || fallback
}

function setBusy(targetSetRef, id, busy) {
  const next = new Set(targetSetRef.value)
  if (busy) next.add(id)
  else next.delete(id)
  targetSetRef.value = next
}

async function load({ silent = false } = {}) {
  if (activeController) activeController.abort()
  const controller = new AbortController()
  activeController = controller
  const epoch = ++activeEpoch

  if (!silent) {
    loading.value = true
    loadError.value = ''
  }

  try {
    const res = await api.romsMine(
      {
        q: searchQuery.value.trim(),
        platform: platformFilter.value,
        page: activePage.value,
        limit: PAGE_SIZE,
      },
      { signal: controller.signal },
    )
    if (epoch !== activeEpoch || unmounted) return
    const list = Array.isArray(res?.roms) ? res.roms : []
    roms.value = list
    activeTotal.value = Number.isFinite(Number(res?.total)) ? Number(res.total) : list.length
    activeHasMore.value = Boolean(res?.hasMore)
    if (res?.trashCount !== undefined && res?.trashCount !== null && Number.isFinite(Number(res.trashCount))) {
      trashCount.value = Number(res.trashCount)
    }
    if (res?.usedBytes !== undefined && res?.usedBytes !== null) {
      mineUsedBytes.value = Number(res.usedBytes)
    }
    if (res?.quotaBytes !== undefined && res?.quotaBytes !== null) {
      mineQuotaBytes.value = Number(res.quotaBytes)
    }
    loadError.value = ''
  } catch (err) {
    if (err?.aborted || err?.code === 'aborted' || epoch !== activeEpoch || unmounted) return
    if (!silent) {
      loadError.value = friendlyError(err, '加载游戏列表失败')
    }
  } finally {
    if (epoch === activeEpoch && !unmounted && !silent) {
      loading.value = false
    }
  }
}

async function loadTrash() {
  if (trashController) trashController.abort()
  const controller = new AbortController()
  trashController = controller
  const epoch = ++trashEpoch

  trashLoading.value = true
  trashError.value = ''

  try {
    const res = await api.romsTrash(
      {
        q: trashSearchQuery.value.trim(),
        platform: trashPlatformFilter.value,
        page: trashPage.value,
        limit: PAGE_SIZE,
      },
      { signal: controller.signal },
    )
    if (epoch !== trashEpoch || unmounted) return
    const list = Array.isArray(res?.roms) ? res.roms : []
    trashRoms.value = list
    const totalVal = Number.isFinite(Number(res?.total)) ? Number(res.total) : list.length
    trashListTotal.value = totalVal
    trashHasMore.value = Boolean(res?.hasMore)
    if (!hasTrashFilter.value) {
      trashCount.value = totalVal
    }
    trashLoaded.value = true
    trashError.value = ''
  } catch (err) {
    if (err?.aborted || err?.code === 'aborted' || epoch !== trashEpoch || unmounted) return
    trashError.value = friendlyError(err, '加载回收站失败')
  } finally {
    if (epoch === trashEpoch && !unmounted) {
      trashLoading.value = false
    }
  }
}

async function loadSaves() {
  if (typeof api.savesMine !== 'function') {
    savesError.value = '存档列表服务暂不可用'
    return
  }
  if (savesController) savesController.abort()
  const controller = new AbortController()
  savesController = controller
  const epoch = ++savesEpoch

  savesLoading.value = true
  savesError.value = ''

  try {
    const res = await api.savesMine(
      {
        q: savesSearchQuery.value.trim(),
        platform: savesPlatformFilter.value,
        page: savesPage.value,
        limit: PAGE_SIZE,
      },
      { signal: controller.signal },
    )
    if (epoch !== savesEpoch || unmounted) return
    const list = Array.isArray(res?.saves) ? res.saves : []
    saves.value = list
    savesTotal.value = Number.isFinite(Number(res?.total)) ? Number(res.total) : list.length
    savesHasMore.value = Boolean(res?.hasMore)
    savesLoaded.value = true
    savesError.value = ''
  } catch (err) {
    if (err?.aborted || err?.code === 'aborted' || epoch !== savesEpoch || unmounted) return
    savesError.value = friendlyError(err, '加载存档列表失败')
  } finally {
    if (epoch === savesEpoch && !unmounted) {
      savesLoading.value = false
    }
  }
}

onMounted(() => {
  load()
})

watch(() => user?.value?.id, (nextId, prevId) => {
  if (prevId !== undefined && nextId !== prevId) {
    activePage.value = 1
    trashPage.value = 1
    savesPage.value = 1
    trashLoaded.value = false
    savesLoaded.value = false
    if (nextId) {
      load()
      if (activeTab.value === 'trash') loadTrash()
      if (activeTab.value === 'saves') loadSaves()
    } else {
      roms.value = []
      trashRoms.value = []
      saves.value = []
      activeTotal.value = 0
      trashCount.value = 0
      savesTotal.value = 0
    }
  }
})

watch(searchQuery, () => {
  if (activeSearchTimer) clearTimeout(activeSearchTimer)
  activeSearchTimer = setTimeout(() => {
    activePage.value = 1
    load()
  }, 280)
})

watch(trashSearchQuery, () => {
  if (trashSearchTimer) clearTimeout(trashSearchTimer)
  trashSearchTimer = setTimeout(() => {
    trashPage.value = 1
    loadTrash()
  }, 280)
})

watch(savesSearchQuery, () => {
  if (savesSearchTimer) clearTimeout(savesSearchTimer)
  savesSearchTimer = setTimeout(() => {
    savesPage.value = 1
    loadSaves()
  }, 280)
})

onBeforeUnmount(() => {
  unmounted = true
  if (activeController) activeController.abort()
  if (trashController) trashController.abort()
  if (savesController) savesController.abort()
  if (activeSearchTimer) clearTimeout(activeSearchTimer)
  if (trashSearchTimer) clearTimeout(trashSearchTimer)
  if (savesSearchTimer) clearTimeout(savesSearchTimer)
})

function onSwitchActive() {
  activeTab.value = 'active'
}
function onSwitchTrash() {
  activeTab.value = 'trash'
  if (!trashLoaded.value) loadTrash()
}
function onSwitchSaves() {
  activeTab.value = 'saves'
  if (!savesLoaded.value) loadSaves()
}

function onActiveFilterChange() {
  activePage.value = 1
  load()
}
function clearActiveSearch() {
  searchQuery.value = ''
  activePage.value = 1
  if (activeSearchTimer) clearTimeout(activeSearchTimer)
  load()
}
function resetActiveFilters() {
  searchQuery.value = ''
  platformFilter.value = ''
  activePage.value = 1
  if (activeSearchTimer) clearTimeout(activeSearchTimer)
  load()
}
function goActivePage(page) {
  activePage.value = Math.max(1, page)
  load()
}

function onTrashFilterChange() {
  trashPage.value = 1
  loadTrash()
}
function clearTrashSearch() {
  trashSearchQuery.value = ''
  trashPage.value = 1
  if (trashSearchTimer) clearTimeout(trashSearchTimer)
  loadTrash()
}
function resetTrashFilters() {
  trashSearchQuery.value = ''
  trashPlatformFilter.value = ''
  trashPage.value = 1
  if (trashSearchTimer) clearTimeout(trashSearchTimer)
  loadTrash()
}
function goTrashPage(page) {
  trashPage.value = Math.max(1, page)
  loadTrash()
}

function onSavesFilterChange() {
  savesPage.value = 1
  loadSaves()
}
function clearSavesSearch() {
  savesSearchQuery.value = ''
  savesPage.value = 1
  if (savesSearchTimer) clearTimeout(savesSearchTimer)
  loadSaves()
}
function resetSavesFilters() {
  savesSearchQuery.value = ''
  savesPlatformFilter.value = ''
  savesPage.value = 1
  if (savesSearchTimer) clearTimeout(savesSearchTimer)
  loadSaves()
}
function goSavesPage(page) {
  savesPage.value = Math.max(1, page)
  loadSaves()
}

function openUpload() {
  showUpload.value = true
}

function onUploaded(r, meta = {}) {
  const existingIdx = roms.value.findIndex((item) => item.id === r?.id)
  if (existingIdx !== -1) {
    roms.value.splice(existingIdx, 1, r)
    // An overwrite changes active build; refresh saves tab next time it's opened.
    savesLoaded.value = false
  } else if (r) {
    roms.value = [r, ...roms.value]
    activeTotal.value += 1
  }
  if (!meta?.keepOpen) {
    showUpload.value = false
    refreshAuth?.()
    load({ silent: true })
  }
}

function triggerCoverPicker(romId) {
  const input = document.querySelector(`[data-testid="cover-file-input-${romId}"]`)
  input?.click?.()
}

async function onCoverSelected(rom, event) {
  const file = event?.target?.files?.[0]
  if (event?.target) event.target.value = ''
  if (!file || !rom?.id) return
  if (file.size > 5 * 1024 * 1024) {
    toast.error('封面图片不能超过 5 MB')
    return
  }
  uploadingCoverId.value = rom.id
  try {
    const updated = await api.romUploadThumbnail(rom.id, file)
    Object.assign(rom, updated)
    toast.success('封面已更新')
    refreshAuth?.()
  } catch (err) {
    toast.error(friendlyError(err, '上传封面失败'))
  } finally {
    uploadingCoverId.value = null
  }
}

function canPublishRom(rom) {
  if (rom.compatStatus === 'ready') return true
  if (rom.publicationMode === 'manual') {
    return Boolean(
      isUserAdmin.value ||
      settings.value?.allowUserPublicUpload === true ||
      settings.value?.allowUserPublicUpload === '1',
    )
  }
  return false
}

async function togglePublic(rom, val, event) {
  const revertCheckbox = () => {
    if (event?.target) event.target.checked = Boolean(rom.isPublic)
  }

  if (val && !canPublishRom(rom)) {
    revertCheckbox()
    toast.error(
      rom.publicationMode === 'manual'
        ? '当前仅管理员可公开手动上传的游戏'
        : '游戏尚未通过兼容性测试，暂时不能公开',
    )
    return
  }
  if (publicBusyIds.value.has(rom.id)) {
    revertCheckbox()
    return
  }

  setBusy(publicBusyIds, rom.id, true)
  try {
    const updated = await api.romUpdate(rom.id, { isPublic: val })
    Object.assign(rom, updated)
    toast.success(rom.isPublic ? '已设为公开' : '已设为私密')
  } catch (err) {
    revertCheckbox()
    await nextTick()
    revertCheckbox()
    toast.error(friendlyError(err, '切换公开状态失败'))
  } finally {
    setBusy(publicBusyIds, rom.id, false)
  }
}

function buildStatusLabel(rom) {
  if (rom.compatStatus === 'ready') return '已验证'
  if (rom.publicationMode === 'manual') return '手动上传'
  if (rom.compatStatus === 'unverified') return '待测试'
  if (!rom.compatStatus) return '暂不可玩'
  return '未知状态'
}

function publicToggleTitle(rom) {
  if (rom.isPublic) return '设为私密'
  if (!canPublishRom(rom)) {
    return rom.publicationMode === 'manual'
      ? '当前仅管理员可公开手动上传的游戏'
      : '通过兼容性测试后才能公开'
  }
  return '设为公开'
}

function startEdit(rom) {
  editingId.value = rom.id
  editTitle.value = rom.title
  nextTick(() => {
    const el = Array.isArray(editInput.value) ? editInput.value[0] : editInput.value
    el?.focus()
    el?.select()
  })
}

function cancelEdit() {
  editingId.value = null
  editTitle.value = ''
}

function onRenameEnter(event, rom) {
  if (event?.isComposing) return
  saveTitle(rom)
}

async function saveTitle(rom) {
  if (editingId.value !== rom.id) return
  const next = editTitle.value.trim()
  if (!next || next === rom.title) {
    cancelEdit()
    return
  }
  const id = rom.id
  editingId.value = null
  try {
    const updated = await api.romUpdate(id, { title: next })
    rom.title = updated?.title || next
    toast.success('已重命名')
  } catch (err) {
    toast.error(friendlyError(err, '重命名失败'))
  }
}

async function remove(rom) {
  if (actionBusyIds.value.has(rom.id)) return
  const ok = await dialog.confirm({
    title: '移至回收站',
    message: `确定将「${rom.title}」移至回收站吗？移入后仍占存储空间，可随时恢复，永久删除后才会释放空间。`,
    confirmText: '移至回收站',
    danger: true,
  })
  if (!ok) return

  setBusy(actionBusyIds, rom.id, true)
  try {
    await api.romDelete(rom.id)
    roms.value = roms.value.filter((r) => r.id !== rom.id)
    activeTotal.value = Math.max(0, activeTotal.value - 1)
    trashCount.value += 1
    trashLoaded.value = false
    savesLoaded.value = false
    toast.success('已移至回收站')
    if (roms.value.length === 0 && activePage.value > 1) {
      activePage.value -= 1
      load()
    }
  } catch (err) {
    toast.error(friendlyError(err, '删除失败'))
  } finally {
    setBusy(actionBusyIds, rom.id, false)
  }
}

async function restore(rom) {
  if (actionBusyIds.value.has(rom.id)) return
  if (rom.removedByAdminAt && !isUserAdmin.value) {
    toast.error('该游戏已被管理员下架，无法自行恢复')
    return
  }
  setBusy(actionBusyIds, rom.id, true)
  try {
    await api.romRestore(rom.id)
    trashRoms.value = trashRoms.value.filter((r) => r.id !== rom.id)
    trashListTotal.value = Math.max(0, trashListTotal.value - 1)
    trashCount.value = Math.max(0, trashCount.value - 1)
    activeTotal.value += 1
    roms.value = [{ ...rom, removedByAdminAt: undefined }, ...roms.value]
    savesLoaded.value = false
    toast.success('已恢复到「我的游戏」')
    if (trashRoms.value.length === 0 && trashPage.value > 1) {
      trashPage.value -= 1
      loadTrash()
    }
  } catch (err) {
    toast.error(friendlyError(err, '恢复失败'))
  } finally {
    setBusy(actionBusyIds, rom.id, false)
  }
}

async function purge(rom) {
  if (actionBusyIds.value.has(rom.id)) return
  const ok = await dialog.confirm({
    title: '永久删除游戏',
    message: `确定永久删除「${rom.title}」吗？删除后无法恢复，并将释放占用的存储空间；若仍有关联的联机房间、分支版本或活跃存档，删除会被拦截。`,
    confirmText: '永久删除',
    danger: true,
  })
  if (!ok) return

  setBusy(actionBusyIds, rom.id, true)
  try {
    await api.romDelete(rom.id, { permanent: true })
    trashRoms.value = trashRoms.value.filter((r) => r.id !== rom.id)
    trashListTotal.value = Math.max(0, trashListTotal.value - 1)
    trashCount.value = Math.max(0, trashCount.value - 1)
    toast.success('已永久删除')
    await Promise.allSettled([refreshAuth?.(), load({ silent: true })])
    if (trashRoms.value.length === 0 && trashPage.value > 1) {
      trashPage.value -= 1
      loadTrash()
    }
  } catch (err) {
    toast.error(friendlyError(err, '永久删除失败'))
  } finally {
    setBusy(actionBusyIds, rom.id, false)
  }
}

function formatSaveSlot(slot) {
  if (slot === -1) return '游戏内存档'
  if (slot === 0) return '自动存档'
  return `存档槽 #${slot}`
}

async function downloadSave(save) {
  if (downloadingSaveId.value !== null) return
  downloadingSaveId.value = save.id
  try {
    const blob = await api.saveLoad(save.romId, save.romBuildId, save.slot)
    if (!blob) {
      toast.error('未找到该存档文件')
      return
    }
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    const safeTitle = String(save.romTitle || 'save').replace(/[\\/:*?"<>|]/g, '_')
    a.download = `${safeTitle}-slot${save.slot}-b${save.romBuildId}.state`
    document.body.appendChild(a)
    a.click()
    a.remove()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
    toast.success('已开始下载存档')
  } catch (err) {
    toast.error(friendlyError(err, '下载存档失败'))
  } finally {
    downloadingSaveId.value = null
  }
}

function play(rom) { router.push(`/play/${rom.id}`) }
function playSave(save) { router.push(`/play/${save.romId}`) }
function platformColor(p) { return getPlatform(p).color }
function platformLabel(p) { return getPlatform(p).shortLabel }
</script>

<style scoped>
.sr-only {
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

.my-page { padding-bottom: 60px; }

.quota-banner {
  padding: 12px 16px;
  margin-bottom: 18px;
}
.quota-banner.is-warn {
  border-color: color-mix(in srgb, var(--warn) 45%, var(--border));
}
.quota-banner.is-over {
  border-color: color-mix(in srgb, var(--error) 45%, var(--border));
}
.quota-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px;
  font-size: 13px;
  color: var(--text-secondary);
  margin-bottom: 8px;
}
.quota-banner.is-over .quota-meta { color: var(--error-text); font-weight: 600; }
.quota-track {
  height: 7px;
  border-radius: var(--r-pill);
  background: var(--bg-3);
  overflow: hidden;
}
.quota-fill {
  height: 100%;
  border-radius: var(--r-pill);
  background: var(--accent-btn);
  transition: width var(--t) var(--ease-out), background var(--t-fast);
}
.quota-banner.is-warn .quota-fill { background: var(--warn); }
.quota-banner.is-over .quota-fill { background: var(--error-btn); }
.quota-note {
  margin: 7px 0 0;
  font-size: 12px;
  color: var(--text-secondary);
}

.tabs {
  display: flex;
  gap: 0;
  border-bottom: 1px solid var(--border);
  margin-bottom: 16px;
  overflow-x: auto;
  overflow-y: hidden;
  padding: 0 2px;
}
.tab {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-height: 40px;
  padding: 0 14px;
  border: 0;
  background: transparent;
  color: var(--text-secondary);
  font-family: inherit;
  font-size: 13px;
  font-weight: 500;
  cursor: pointer;
  border-bottom: 2px solid transparent;
  margin-bottom: -1px;
  transition: color var(--t-fast), border-color var(--t-fast);
  white-space: nowrap;
  flex-shrink: 0;
}
.tab:hover { color: var(--text-primary); }
.tab:focus-visible { outline: none; box-shadow: inset var(--shadow-focus); border-radius: var(--r-xs); }
.tab.active { color: var(--text-primary); font-weight: 600; border-bottom-color: var(--accent); }
.tab .n {
  font-size: 11px;
  font-weight: 600;
  padding: 1px 7px;
  min-width: 20px;
  text-align: center;
  border-radius: var(--r-pill);
  background: var(--bg-3);
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}
.tab.active .n { background: var(--accent-soft); color: var(--text-primary); }

.filter-bar {
  display: flex;
  gap: 10px;
  align-items: center;
  flex-wrap: wrap;
  margin-bottom: 14px;
}
.search-wrap {
  position: relative;
  flex: 1 1 220px;
  min-width: 0;
}
.filter-input {
  width: 100%;
  height: 38px;
  padding: 0 36px 0 12px;
  border-radius: var(--r-md);
  border: 1px solid var(--border-strong);
  background: var(--bg-1);
  color: var(--text-primary);
  font-family: inherit;
  font-size: 13px;
}
.filter-input:focus {
  outline: none;
  border-color: var(--accent);
  box-shadow: var(--shadow-focus);
}
.search-clear {
  position: absolute;
  right: 4px;
  top: 50%;
  transform: translateY(-50%);
  width: 30px;
  height: 30px;
  border: 0;
  background: transparent;
  color: var(--text-secondary);
  font-size: 18px;
  cursor: pointer;
  border-radius: var(--r-sm);
}
.search-clear:hover { background: var(--bg-3); color: var(--text-primary); }
.filter-select {
  height: 38px;
  min-width: 160px;
  max-width: 100%;
  padding: 0 10px;
  border-radius: var(--r-md);
  border: 1px solid var(--border-strong);
  background: var(--bg-1);
  color: var(--text-primary);
  font-family: inherit;
  font-size: 13px;
}
.filter-select:focus {
  outline: none;
  border-color: var(--accent);
  box-shadow: var(--shadow-focus);
}

.trash-hint, .saves-hint {
  padding: 12px 16px;
  margin-bottom: 14px;
  background: color-mix(in srgb, var(--warn) 10%, var(--bg-1));
  border: 1px solid color-mix(in srgb, var(--warn) 35%, var(--border));
  border-radius: var(--r-md);
  color: var(--text-primary);
  font-size: 13px;
  line-height: 1.55;
}
.saves-hint {
  background: color-mix(in srgb, var(--accent) 8%, var(--bg-1));
  border-color: color-mix(in srgb, var(--accent) 25%, var(--border));
}

.state-card { text-align: center; padding: 52px 24px; }
.spinner {
  width: 28px;
  height: 28px;
  margin: 0 auto 12px;
  border-radius: 50%;
  border: 3px solid var(--border);
  border-top-color: var(--accent);
  animation: spin 0.8s linear infinite;
}
@keyframes spin { to { transform: rotate(360deg); } }
.empty-icon {
  width: 64px;
  height: 64px;
  margin: 0 auto 16px;
  border-radius: var(--r-md);
  background: var(--bg-3);
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--text-secondary);
}
.state-card h3 { margin: 0 0 6px; font-size: 16px; font-weight: 600; color: var(--text-primary); }
.state-card p { margin: 0 0 18px; color: var(--text-secondary); font-size: 14px; }

.rom-table { padding: 6px; }
.trow {
  display: grid;
  grid-template-columns: 56px minmax(0, 1fr) 92px 86px 128px 104px 180px;
  gap: 12px;
  align-items: center;
  padding: 12px 14px;
  border-radius: var(--r-md);
  transition: background var(--t-fast);
}
.trow.trow-trash, .trow.trow-save {
  grid-template-columns: 56px minmax(0, 1fr) 92px 86px 136px 168px;
}
.trow:not(.trow-head):hover { background: var(--bg-2); }
.trow-head {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
  padding: 10px 14px;
  border-bottom: 1px solid var(--border);
  border-radius: 0;
}
.col-check { display: flex; align-items: center; }
.rom-cover-slot, .save-thumb {
  width: 48px;
  height: 36px;
  border-radius: 6px;
  overflow: hidden;
  border: 1px solid var(--border);
  background: var(--bg-2);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.rom-cover-slot { cursor: pointer; position: relative; }
.rom-cover-slot:hover, .rom-cover-slot:focus-within {
  border-color: var(--accent);
  box-shadow: var(--shadow-focus);
}
.rom-cover-img {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}
.rom-cover-empty {
  --pc: var(--accent);
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 13px;
  font-weight: 700;
  color: var(--text-primary);
  background: color-mix(in srgb, var(--pc) 18%, var(--bg-2));
  border-bottom: 2px solid var(--pc);
}
.save-thumb-empty {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary);
}
.pdot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; }
.col-title { min-width: 0; }
.rt {
  border: 0;
  background: transparent;
  font-family: inherit;
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  overflow: hidden;
  cursor: pointer;
  border-radius: 4px;
  padding: 2px 4px;
  margin: -2px -4px;
  text-align: left;
  transition: background var(--t-fast);
}
.rt:hover { background: var(--bg-3); }
.rt:focus-visible { outline: none; box-shadow: var(--shadow-focus); }
.rt:hover .rt-pen, .rt:focus-visible .rt-pen { opacity: 1; }
.rt-static {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  min-width: 0;
}
.rt-text { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
.rt-pen { opacity: 0; flex-shrink: 0; color: var(--text-secondary); transition: opacity var(--t-fast); }
.rt-edit { padding: 0; }
.rt-input {
  width: 100%;
  font-size: 14px;
  font-weight: 600;
  font-family: inherit;
  color: var(--text-primary);
  background: var(--bg-1);
  border: 1px solid var(--accent);
  border-radius: 6px;
  padding: 4px 8px;
  outline: none;
  box-shadow: var(--shadow-focus);
}
.rf {
  font-size: 12px;
  color: var(--text-secondary);
  margin-top: 3px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.meta-pill {
  margin-left: 6px;
  padding: 1px 6px;
  border-radius: var(--r-pill);
  background: var(--bg-3);
  color: var(--text-primary);
  font-size: 11px;
  font-weight: 500;
}
.status-badge {
  display: inline-flex;
  align-items: center;
  padding: 2px 8px;
  border-radius: var(--r-pill);
  font-size: 11px;
  font-weight: 600;
  white-space: nowrap;
}
.status-badge.is-danger {
  background: color-mix(in srgb, var(--error) 12%, var(--bg-1));
  color: var(--error-text);
  border: 1px solid color-mix(in srgb, var(--error) 30%, transparent);
}
.status-badge.is-warn {
  background: color-mix(in srgb, var(--warn) 12%, var(--bg-1));
  color: var(--warn-text);
  border: 1px solid color-mix(in srgb, var(--warn) 30%, transparent);
}
.status-badge.is-muted {
  background: var(--bg-3);
  color: var(--text-secondary);
}

.plat-badge {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 9px;
  border-radius: var(--r-pill);
  font-size: 11px;
  font-weight: 600;
  background: var(--bg-2);
  border: 1px solid var(--border);
  color: var(--text-primary);
  white-space: nowrap;
}
.muted { color: var(--text-secondary); font-size: 13px; white-space: nowrap; }

.col-actions { display: flex; gap: 6px; justify-content: flex-end; flex-wrap: wrap; }

.switch { position: relative; display: inline-flex; align-items: center; gap: 8px; cursor: pointer; user-select: none; }
.switch input { opacity: 0; width: 0; height: 0; position: absolute; }
.switch input:focus-visible + .track { box-shadow: var(--shadow-focus); }
.switch input:disabled + .track { opacity: 0.6; cursor: not-allowed; }
.track {
  position: relative;
  width: 40px;
  height: 24px;
  border-radius: 12px;
  background: var(--bg-3);
  border: 1px solid var(--border-strong);
  transition: background var(--t), border-color var(--t);
  flex-shrink: 0;
}
.thumb {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 18px;
  height: 18px;
  background: #fff;
  border-radius: 50%;
  box-shadow: var(--shadow-xs);
  transition: transform var(--t) var(--ease-spring);
}
.switch input:checked + .track { background: var(--success-text); border-color: var(--success-text); }
.switch input:checked + .track .thumb { transform: translateX(16px); background: var(--avatar-text, #FFFFFF); }
.switch-label { font-size: 12px; color: var(--text-secondary); font-weight: 500; min-width: 28px; }
.switch-label.is-pub { color: var(--success-text); font-weight: 600; }

.pager {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 12px;
  margin-top: 16px;
  flex-wrap: wrap;
}
.pager-info {
  font-size: 13px;
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}

@media (max-width: 960px) {
  .trow-head { display: none; }
  .trow,
  .trow.trow-trash,
  .trow.trow-save {
    grid-template-columns: 52px minmax(0, 1fr) auto;
    grid-template-areas:
      "cover title plat"
      "meta meta meta"
      "actions actions actions";
    gap: 8px 10px;
    padding: 12px;
    border-bottom: 1px solid var(--border);
    border-radius: 0;
  }
  .trow:last-child { border-bottom: none; }
  .col-check { grid-area: cover; }
  .col-title { grid-area: title; }
  .col-plat { grid-area: plat; align-self: start; }
  .col-size {
    grid-area: meta;
    justify-self: start;
    font-size: 12px;
  }
  .col-time {
    grid-area: meta;
    justify-self: end;
    font-size: 12px;
  }
  .col-public {
    grid-area: actions;
    justify-self: start;
    align-self: center;
  }
  .col-actions {
    grid-area: actions;
    justify-self: end;
    justify-content: flex-end;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .trow:has(.col-public) {
    grid-template-areas:
      "cover title plat"
      "meta meta meta"
      "pub pub pub"
      "actions actions actions";
  }
  .trow:has(.col-public) .col-public {
    grid-area: pub;
  }
  .trow:has(.col-public) .col-actions {
    grid-area: actions;
    justify-self: stretch;
    justify-content: flex-start;
  }
  .rf { white-space: normal; word-break: break-word; }
}

@media (max-width: 480px) {
  .trow,
  .trow.trow-trash,
  .trow.trow-save {
    grid-template-columns: 48px minmax(0, 1fr);
    grid-template-areas:
      "cover title"
      "plat plat"
      "meta meta"
      "actions actions";
  }
  .trow:has(.col-public) {
    grid-template-areas:
      "cover title"
      "plat plat"
      "meta meta"
      "pub pub"
      "actions actions";
  }
  .col-plat { justify-self: start; }
  .col-size { display: inline-block; }
  .col-time { justify-self: end; }
  .col-actions {
    justify-self: stretch;
    justify-content: flex-start;
  }
  .col-actions .btn { flex: 1 1 auto; justify-content: center; }
  .filter-select { width: 100%; }
}

@media (max-width: 820px), (pointer: coarse) {
  .tab,
  .filter-input,
  .filter-select,
  .search-clear,
  .rt,
  .switch,
  .my-page .btn,
  .rom-cover-slot {
    min-height: 44px;
  }
  .filter-input,
  .filter-select {
    font-size: 16px;
  }
  .search-clear { min-width: 44px; }
  .rom-cover-slot { min-width: 48px; height: 44px; }
}
</style>
