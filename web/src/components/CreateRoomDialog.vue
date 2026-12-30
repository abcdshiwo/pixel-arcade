<template>
  <Teleport to="body">
    <div class="mask" @click.self="onClose">
      <div
        ref="dialogRef"
        class="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="create-room-title"
      >
        <header class="dh">
          <h3 id="create-room-title">创建房间</h3>
          <button
            type="button"
            class="btn btn-ghost btn-icon btn-sm close-btn"
            aria-label="关闭"
            :disabled="busy"
            @click="onClose"
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12"/></svg>
          </button>
        </header>

        <form class="form" @submit.prevent="submit" novalidate>
          <div>
            <label class="label" for="create-room-name">房间名称</label>
            <input
              id="create-room-name"
              v-model.trim="name"
              class="input"
              placeholder="例如：拳皇 97 一起玩"
              maxlength="60"
              required
            />
          </div>

          <div>
            <label class="label" for="create-room-game-search">选择游戏</label>
            <div class="rom-search">
              <input
                id="create-room-game-search"
                v-model="romQuery"
                class="input"
                type="search"
                placeholder="搜索我的游戏或公开游戏…"
                autocomplete="off"
              />
              <div v-if="loadingRoms" class="rom-state" role="status">
                <span class="spinner" aria-hidden="true"></span>正在加载游戏列表…
              </div>
              <div v-else-if="loadRomsError" class="rom-state rom-state--error" role="alert">
                <span>{{ loadRomsError }}</span>
                <button type="button" class="btn btn-sm" @click="loadRoms(romQuery)">重试</button>
              </div>
              <div v-else-if="roms.length" class="rom-list" role="listbox" aria-label="可开房的游戏列表">
                <button
                  v-for="r in roms"
                  :key="r.id"
                  type="button"
                  role="option"
                  :aria-selected="selectedRom?.id === r.id"
                  class="rom-row"
                  :class="{ selected: selectedRom?.id === r.id }"
                  @click="selectRom(r)"
                >
                  <span class="rt">
                    <span class="rt-name">{{ displayRomTitle(r) }}</span>
                    <small class="rt-sub">
                      {{ r.isPublic === false ? '私密游戏 · ' : '' }}{{ r.versionLabel || '原版' }}
                    </small>
                  </span>
                  <span class="rp">{{ platformLabel(r.platform) }}</span>
                </button>
              </div>
              <div v-else class="rom-empty">
                {{ romQuery.trim() ? '没有找到匹配的游戏' : '还没有可用游戏，先去上传游戏或浏览公开游戏库' }}
              </div>
            </div>
          </div>

          <div
            v-if="selectedIsPrivate"
            class="private-notice"
            role="note"
            data-testid="private-rom-room-notice"
          >
            这是私密游戏，不能创建公开房间。你可以把房间码或邀请链接私聊发给好友一起玩（如需公开房间，请先在「我的游戏」将它设为公开）。
          </div>
          <label v-else class="opt" data-testid="create-room-public-opt">
            <div class="sw">
              <input id="create-room-public" type="checkbox" v-model="isPublic" />
              <span class="track"><span class="thumb"></span></span>
            </div>
            <div class="opt-text">
              <div class="pt">房间公开</div>
              <div class="ps">公开房间会显示在联机大厅里</div>
            </div>
          </label>

          <label class="opt">
            <div class="sw">
              <input id="create-room-allow-play" type="checkbox" v-model="allowPlay" />
              <span class="track"><span class="thumb"></span></span>
            </div>
            <div class="opt-text">
              <div class="pt">允许一起玩（2P）</div>
              <div class="ps">关闭后其他玩家只能观战，不能操作</div>
            </div>
          </label>

          <div>
            <label class="label" for="create-room-password">房间密码（可选）</label>
            <input
              id="create-room-password"
              v-model="password"
              class="input"
              type="password"
              placeholder="留空表示不需要密码"
              maxlength="64"
              autocomplete="new-password"
            />
          </div>

          <div v-if="error" class="err" role="alert">{{ error }}</div>

          <footer class="df">
            <button type="button" class="btn" :disabled="busy" @click="onClose">取消</button>
            <button type="submit" class="btn btn-primary" :disabled="busy || !name || !selectedRom">
              {{ busy ? '创建中…' : '创建房间' }}
            </button>
          </footer>
        </form>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue'
import { api } from '../api/client.js'
import { getPlatform } from '../constants/platforms.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'
import { safeSetItem } from '../utils/safeStorage.js'

const emit = defineEmits(['close', 'created'])

const dialogRef = ref(null)
const roms = ref([])
const loadingRoms = ref(false)
const loadRomsError = ref('')
const romQuery = ref('')
const selectedRom = ref(null)
const name = ref('')
const isPublic = ref(true)
const allowPlay = ref(true)
const password = ref('')
const error = ref('')
const busy = ref(false)

let loadEpoch = 0
let searchTimer = null

const selectedIsPrivate = computed(() => selectedRom.value?.isPublic === false)

function onClose() {
  if (busy.value) return
  emit('close')
}

useFocusTrap(dialogRef, {
  onEscape: onClose,
})

function platformLabel(p) {
  return getPlatform(p).shortLabel
}

function displayRomTitle(r) {
  return r?.localizedTitle?.zh || r?.title || '未命名游戏'
}

function selectRom(r) {
  selectedRom.value = r
  if (r?.isPublic === false) {
    isPublic.value = false
  }
  if (!name.value && r) {
    name.value = `${displayRomTitle(r)} 一起玩`.slice(0, 60)
  }
}

async function loadRoms(query = '') {
  const epoch = ++loadEpoch
  loadingRoms.value = true
  loadRomsError.value = ''
  const q = String(query || '').trim()
  const params = q ? { q, page: 1, limit: 30 } : { page: 1, limit: 30 }
  try {
    const [mineRes, pubRes] = await Promise.allSettled([
      api.romsMine(params),
      api.romsPublic(params),
    ])
    if (epoch !== loadEpoch) return

    const mineOk = mineRes.status === 'fulfilled'
    const pubOk = pubRes.status === 'fulfilled'
    if (!mineOk && !pubOk) {
      const reason = pubRes.reason || mineRes.reason
      roms.value = []
      loadRomsError.value = reason?.message || '加载游戏列表失败，请重试'
      return
    }

    const mineList = mineOk ? (mineRes.value?.roms || []) : []
    const pubList = pubOk ? (pubRes.value?.roms || []) : []
    const seen = new Set()
    roms.value = [...mineList, ...pubList].filter((r) => {
      if (!r || seen.has(r.id)) return false
      seen.add(r.id)
      return true
    })
  } catch (err) {
    if (epoch !== loadEpoch) return
    roms.value = []
    loadRomsError.value = err?.message || '加载游戏列表失败，请重试'
  } finally {
    if (epoch === loadEpoch) loadingRoms.value = false
  }
}

watch(romQuery, (next) => {
  if (searchTimer) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    searchTimer = null
    loadRoms(next)
  }, 240)
})

onMounted(() => {
  loadRoms('')
})

onBeforeUnmount(() => {
  loadEpoch += 1
  if (searchTimer) clearTimeout(searchTimer)
})

function mapCreateError(err) {
  const code = err?.code || err?.data?.code || ''
  if (code === 'private_rom_public_room') {
    isPublic.value = false
    return '私密游戏不能创建公开房间，已为你切换为仅凭房间码进入'
  }
  if (code === 'too_many_rooms') {
    return err?.message || '你同时开启的房间已达上限，请先关闭不用的房间'
  }
  if (code === 'netplay_disabled') {
    return '管理员已关闭联机功能'
  }
  if (code === 'rate_limited' || err?.status === 429) {
    return '创建房间过于频繁，请稍等一会儿再试'
  }
  if (code === 'timeout') {
    return '请求超时，请检查网络后重试'
  }
  if (code === 'network_error' || err?.status === 0) {
    return '网络连接失败，请检查网络后重试'
  }
  return err?.message || '创建失败，请稍后重试'
}

async function submit() {
  if (busy.value) return
  error.value = ''
  if (!name.value.trim()) {
    error.value = '请输入房间名称'
    return
  }
  if (!selectedRom.value) {
    error.value = '请选择一个游戏'
    return
  }
  const finalIsPublic = selectedIsPrivate.value ? false : isPublic.value
  busy.value = true
  try {
    const room = await api.roomCreate({
      name: name.value.trim(),
      romId: selectedRom.value.id,
      isPublic: finalIsPublic,
      allowPlay: allowPlay.value,
      password: password.value || undefined,
    })
    if (password.value && room?.code) {
      safeSetItem('session', `room:${String(room.code).trim().toUpperCase()}:pw`, password.value)
    }
    emit('created', room)
  } catch (err) {
    error.value = mapCreateError(err)
  } finally {
    busy.value = false
  }
}
</script>

<style scoped>
.mask {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.38);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 300;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
  animation: fadeIn 0.2s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 480px;
  max-height: 92dvh;
  overflow-y: auto;
  padding: 24px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  animation: popIn 0.2s var(--ease-spring);
}
@keyframes popIn { from { opacity: 0; transform: scale(0.96); } to { opacity: 1; transform: scale(1); } }

.dh { display: flex; justify-content: space-between; align-items: center; margin-bottom: 18px; gap: 10px; }
.dh h3 { margin: 0; font-size: 17px; font-weight: 600; }

.form { display: flex; flex-direction: column; gap: 14px; }

.rom-search { display: flex; flex-direction: column; gap: 8px; }
.rom-state {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 16px 12px;
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  background: var(--bg-2);
  color: var(--text-secondary);
  font-size: 13px;
  flex-wrap: wrap;
}
.rom-state--error {
  color: var(--error-text, var(--error));
}
.spinner {
  display: inline-block;
  width: 14px;
  height: 14px;
  border-radius: 50%;
  border: 2px solid var(--border-strong);
  border-top-color: var(--accent);
  animation: spin 0.7s linear infinite;
}
@keyframes spin { to { transform: rotate(360deg); } }

.rom-list {
  max-height: 220px;
  overflow-y: auto;
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  background: var(--bg-2);
}
.rom-row {
  width: 100%;
  min-height: 44px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px 14px;
  border: none;
  background: transparent;
  color: var(--text-primary);
  font-family: inherit;
  font-size: 13px;
  text-align: left;
  cursor: pointer;
  transition: background var(--t-fast);
  border-bottom: 1px solid var(--border);
  gap: 10px;
}
.rom-row:last-child { border-bottom: none; }
.rom-row:hover { background: var(--bg-3); }
.rom-row:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--accent); }
.rom-row.selected { background: var(--accent-soft); color: var(--accent); }
.rt { min-width: 0; display: flex; flex-direction: column; }
.rt-name { font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.rt-sub { display: block; margin-top: 2px; color: var(--text-tertiary); font-size: 11px; font-weight: 400; }
.rp { color: var(--text-secondary); font-size: 11px; font-weight: 600; flex-shrink: 0; }
.rom-empty {
  padding: 14px;
  font-size: 13px;
  color: var(--text-tertiary);
  text-align: center;
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  background: var(--bg-2);
}

.private-notice {
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--warn) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--warn) 32%, transparent);
  color: var(--warn-text, var(--warn));
  font-size: 12.5px;
  line-height: 1.5;
}

.opt { display: flex; gap: 14px; align-items: center; cursor: pointer; min-height: 44px; }
.sw { position: relative; flex-shrink: 0; }
.sw input { opacity: 0; position: absolute; width: 100%; height: 100%; top: 0; left: 0; margin: 0; cursor: pointer; }
.track {
  position: relative;
  display: block;
  width: 40px;
  height: 24px;
  border-radius: 12px;
  background: var(--bg-3);
  border: 1px solid var(--border-strong);
  transition: all var(--t);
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
.sw input:focus-visible + .track { box-shadow: var(--shadow-focus); }
.sw input:checked + .track { background: var(--success-text, var(--success)); border-color: var(--success-text, var(--success)); }
.sw input:checked + .track .thumb { transform: translateX(16px); }
.pt { font-size: 14px; font-weight: 600; }
.ps { font-size: 12px; color: var(--text-tertiary); margin-top: 2px; }

.err {
  padding: 10px 12px;
  border-radius: var(--r-md);
  background: color-mix(in srgb, var(--error) 10%, transparent);
  border: 1px solid color-mix(in srgb, var(--error) 30%, transparent);
  color: var(--error-text, var(--error));
  font-size: 13px;
  text-align: center;
}
.df { display: flex; gap: 8px; justify-content: flex-end; margin-top: 6px; flex-wrap: wrap; }

@media (max-width: 768px), (pointer: coarse) {
  .dialog { padding: 18px 16px; }
  .close-btn { min-width: 44px; min-height: 44px; }
  .df .btn { min-height: 44px; }
}
</style>
