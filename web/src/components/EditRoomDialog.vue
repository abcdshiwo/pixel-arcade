<template>
  <Teleport to="body">
    <div class="mask" @click.self="onClose">
      <div
        ref="dialogRef"
        class="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="edit-room-title"
      >
        <header class="dh">
          <h3 id="edit-room-title">编辑房间</h3>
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
          <div class="room-hint">
            房间码 <span class="code">{{ room.code }}</span>
          </div>
          <div>
            <label class="label" for="edit-room-name">房间名称</label>
            <input
              id="edit-room-name"
              v-model.trim="name"
              class="input"
              maxlength="60"
              required
            />
          </div>

          <div>
            <div class="label">已锁定游戏版本</div>
            <div class="locked-rom">
              <strong>{{ room.romTitle }}</strong>
              <span>{{ room.romVersionLabel || '原版' }}</span>
            </div>
            <p class="locked-note">房间运行期间不能切换版本；需要更换时请关闭并重新创建房间。</p>
          </div>

          <div
            v-if="isRomPrivate"
            class="private-notice"
            role="note"
            data-testid="edit-private-rom-room-notice"
          >
            这是私密游戏，不能设为公开房间。你可以把房间码或邀请链接私聊发给好友一起玩（如需公开房间，请先在「我的游戏」将它设为公开）。
          </div>
          <label v-else class="opt" data-testid="edit-room-public-opt">
            <div class="sw">
              <input id="edit-room-public" type="checkbox" v-model="isPublic" />
              <span class="track"><span class="thumb"></span></span>
            </div>
            <div class="opt-text">
              <div class="pt">房间公开</div>
              <div class="ps">公开房间会显示在联机大厅里</div>
            </div>
          </label>

          <label class="opt">
            <div class="sw">
              <input id="edit-room-allow-play" type="checkbox" v-model="allowPlay" />
              <span class="track"><span class="thumb"></span></span>
            </div>
            <div class="opt-text">
              <div class="pt">允许一起玩（2P）</div>
              <div class="ps">关闭后其他玩家只能观战，不能操作</div>
            </div>
          </label>

          <div class="pw-area">
            <label class="label" for="edit-room-password">房间密码</label>
            <div v-if="room.hasPassword && !clearPw" class="pw-state">
              <span class="pw-badge">已设密码</span>
              <button type="button" class="btn btn-sm btn-ghost" @click="clearPw = true">清除密码</button>
            </div>
            <div v-else-if="clearPw" class="pw-state pw-cleared">
              <span class="pw-badge pw-badge-clear">将移除密码</span>
              <button type="button" class="btn btn-sm btn-ghost" @click="clearPw = false">取消</button>
            </div>
            <input
              id="edit-room-password"
              v-model="password"
              class="input"
              type="password"
              :placeholder="room.hasPassword ? '输入新密码则替换，留空不改' : '留空表示无密码'"
              maxlength="64"
              autocomplete="new-password"
            />
          </div>

          <div v-if="error" class="err" role="alert">{{ error }}</div>

          <footer class="df">
            <button type="button" class="btn" :disabled="busy" @click="onClose">取消</button>
            <button type="submit" class="btn btn-primary" :disabled="busy || !name">
              {{ busy ? '保存中…' : '保存' }}
            </button>
          </footer>
        </form>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { computed, ref } from 'vue'
import { api } from '../api/client.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'
import { safeRemoveItem, safeSetItem } from '../utils/safeStorage.js'

const props = defineProps({
  room: { type: Object, required: true },
})
const emit = defineEmits(['close', 'updated'])

const dialogRef = ref(null)
const name = ref(props.room.name)
const isPublic = ref(props.room.isPublic !== false)
const allowPlay = ref(props.room.allowPlay !== false)
const password = ref('')
const clearPw = ref(false)
const forcedPrivate = ref(false)
const error = ref('')
const busy = ref(false)

const isRomPrivate = computed(() => props.room?.romIsPublic === false || forcedPrivate.value)

function onClose() {
  if (busy.value) return
  emit('close')
}

useFocusTrap(dialogRef, {
  onEscape: onClose,
})

function mapEditError(err) {
  const code = err?.code || err?.data?.code || ''
  if (code === 'private_rom_public_room') {
    forcedPrivate.value = true
    isPublic.value = false
    return '私密游戏不能设为公开房间，请先关闭「房间公开」或先将游戏设为公开'
  }
  if (code === 'room_closed' || err?.status === 410) {
    return '这个房间已经结束啦，无法再修改'
  }
  if (code === 'room_not_found' || err?.status === 404) {
    return '房间不存在或已关闭'
  }
  if (code === 'forbidden' || err?.status === 403) {
    return '无权修改该房间'
  }
  if (code === 'rate_limited' || err?.status === 429) {
    return '操作太频繁啦，请稍等一会儿再试'
  }
  if (code === 'timeout') {
    return '请求超时，请检查网络后重试'
  }
  if (code === 'network_error' || err?.status === 0) {
    return '网络连接失败，请检查网络后重试'
  }
  return err?.message || '保存失败，请稍后重试'
}

async function submit() {
  if (busy.value) return
  error.value = ''
  if (!name.value.trim()) {
    error.value = '请输入房间名称'
    return
  }
  const patch = {}
  const nextName = name.value.trim()
  const nextPublic = isRomPrivate.value ? false : isPublic.value
  if (nextName !== props.room.name) patch.name = nextName
  if (nextPublic !== props.room.isPublic) patch.isPublic = nextPublic
  if (allowPlay.value !== (props.room.allowPlay !== false)) patch.allowPlay = allowPlay.value
  if (clearPw.value) patch.password = null
  else if (password.value) patch.password = password.value

  if (Object.keys(patch).length === 0) {
    emit('close')
    return
  }

  busy.value = true
  try {
    const updated = await api.roomUpdate(props.room.code, patch)
    const codeKey = String(props.room.code || '').trim().toUpperCase()
    if (patch.password === null) {
      safeRemoveItem('session', `room:${codeKey}:pw`)
    } else if (patch.password) {
      safeSetItem('session', `room:${codeKey}:pw`, patch.password)
    }
    emit('updated', updated)
  } catch (err) {
    error.value = mapEditError(err)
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
  animation: fadeIn 0.18s var(--ease-out);
}
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }

.dialog {
  width: 100%;
  max-width: 440px;
  max-height: 92dvh;
  overflow-y: auto;
  padding: 24px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-lg);
  animation: popIn 0.2s var(--ease-spring);
}
@keyframes popIn { from { opacity: 0; transform: scale(0.97); } to { opacity: 1; transform: scale(1); } }

.dh { display: flex; justify-content: space-between; align-items: center; margin-bottom: 18px; gap: 10px; }
.dh h3 { margin: 0; font-size: 17px; font-weight: 600; }
.form { display: flex; flex-direction: column; gap: 14px; }

.locked-rom {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 12px 14px;
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  background: var(--bg-2);
  font-size: 12px;
  color: var(--text-tertiary);
}
.locked-rom strong { color: var(--text-primary); font-size: 14px; overflow-wrap: anywhere; }
.locked-note { margin: 6px 0 0; color: var(--text-tertiary); font-size: 12px; }

.room-hint {
  padding: 10px 14px;
  border-radius: var(--r-md);
  background: var(--bg-2);
  border: 1px solid var(--border);
  font-size: 12px;
  color: var(--text-secondary);
}
.room-hint .code {
  font-family: var(--mono-stack);
  font-weight: 700;
  color: var(--text-primary);
  letter-spacing: 0.08em;
  margin-left: 4px;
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

.pw-area { display: flex; flex-direction: column; gap: 8px; }
.pw-state { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.pw-badge {
  display: inline-flex;
  align-items: center;
  padding: 3px 10px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
  background: color-mix(in srgb, var(--success) 14%, transparent);
  color: var(--success-text, var(--success));
}
.pw-badge-clear {
  background: color-mix(in srgb, var(--warn) 14%, transparent);
  color: var(--warn-text, var(--warn));
}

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
  .df .btn,
  .pw-state .btn { min-height: 44px; }
}
</style>
