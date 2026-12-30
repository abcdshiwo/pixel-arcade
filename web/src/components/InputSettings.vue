<template>
  <Teleport to="body">
    <div class="is-overlay" @click.self="$emit('close')">
      <div
        ref="panelRef"
        class="is-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="input-settings-title"
        :data-gp-listening="(gpListening || gpCaptureCooldown) ? '1' : null"
      >
        <header class="is-head">
          <div class="is-head-left">
            <h2 id="input-settings-title">
              按键设置<span v-if="platformName" class="is-plat">· {{ platformName }}</span>
            </h2>
            <span class="is-gp-badge" :class="{ online: connectedPads.length > 0 }">
              {{ connectedPads.length > 0 ? `已连接 ${connectedPads.length} 只手柄` : '未连接手柄' }}
            </span>
          </div>
          <button class="is-close" type="button" aria-label="关闭" @click="$emit('close')">×</button>
        </header>

        <div v-if="!isGuestMode" class="is-players">
          <div class="is-player-tabs" role="tablist" aria-label="选择玩家">
            <button
              v-for="p in PLAYER_IDS"
              :key="p"
              type="button"
              role="tab"
              :aria-selected="selectedPlayer === p"
              class="is-ptab"
              :class="{ active: selectedPlayer === p }"
              :data-testid="`player-tab-${p}`"
              @click="selectPlayer(p)"
            >
              {{ p }}P
            </button>
          </div>
          <button
            type="button"
            class="is-preset-btn"
            data-testid="preset-kb-plus-pad"
            title="将 1P 设为纯键盘、2P 绑定第 1 只物理手柄，单手柄也能双人同屏"
            @click="onApplySplitPreset"
          >
            1P 键盘 + 2P 手柄
          </button>
        </div>

        <div v-if="!isGuestMode" class="is-pad-assign">
          <label class="is-pad-label" for="pad-assign-select">{{ selectedPlayer }}P 手柄归属</label>
          <select
            id="pad-assign-select"
            class="is-pad-select"
            data-testid="pad-assign-select"
            :value="currentPadValue"
            @change="onPadAssignChange"
          >
            <option value="none">无（仅使用键盘）</option>
            <option v-for="idx in [0, 1, 2, 3]" :key="idx" :value="String(idx)">
              手柄 #{{ idx + 1 }}{{ padDeviceSuffix(idx) }}
            </option>
          </select>
        </div>

        <div class="is-tabs" role="tablist" aria-label="映射类型">
          <button
            type="button"
            role="tab"
            :aria-selected="tab === 'kb'"
            :class="{ active: tab === 'kb' }"
            @click="setTab('kb')"
          >键盘映射</button>
          <button
            type="button"
            role="tab"
            :aria-selected="tab === 'gp'"
            :class="{ active: tab === 'gp' }"
            @click="setTab('gp')"
          >手柄按钮</button>
        </div>

        <div
          v-if="tab === 'kb' && (conflictSummary.length > 0 || imeNotice)"
          class="is-warning"
          role="status"
          aria-live="polite"
          data-testid="input-conflict-banner"
        >
          <p v-if="imeNotice" class="is-warn-line">{{ imeNotice }}</p>
          <p v-for="(msg, idx) in conflictSummary" :key="idx" class="is-warn-line">{{ msg }}</p>
        </div>

        <section class="is-grid">
          <div
            v-for="b in relevantButtons"
            :key="b.key"
            class="is-row"
            :class="{ 'has-conflict': tab === 'kb' && buttonConflicts[b.key] }"
          >
            <div class="is-label">
              <span class="is-btn" :class="`grp-${b.group}`">{{ b.label }}</span>
            </div>

            <div v-if="tab === 'kb'" class="is-slot-wrap">
              <button
                type="button"
                class="is-slot"
                :class="{
                  listening: listening === b.key,
                  conflict: Boolean(buttonConflicts[b.key]),
                }"
                :data-testid="`key-slot-${b.key}`"
                @click="startListen(b.key)"
              >
                <span class="is-slot-text">
                  {{ listening === b.key ? '按一个键… (Esc 取消)' : (keyboardKeyLabel(currentKeyboard[b.key]) || '—') }}
                </span>
                <span
                  v-if="listening !== b.key && buttonConflicts[b.key]"
                  class="is-conflict-tag"
                >
                  {{ buttonConflicts[b.key].tag }}
                </span>
              </button>
              <button
                v-if="currentKeyboard[b.key] && listening !== b.key"
                type="button"
                class="is-clear"
                :aria-label="`清空 ${b.label}`"
                title="清空该键位"
                @click="onClearKey(b.key)"
              >
                ×
              </button>
            </div>

            <template v-else>
              <button
                type="button"
                class="is-slot"
                :class="{ listening: gpListening === b.key }"
                @click="startGpListen(b.key)"
              >
                {{ gpListening === b.key ? '按手柄上的任意按钮…' : gamepadLabel(b.key) }}
              </button>
            </template>
          </div>
        </section>

        <p class="is-note">
          键位保存在当前浏览器，重新进入游戏后生效。<template v-if="canHotApply">也可点击下方「保存并立即应用」保留当前进度即刻生效。</template>
        </p>

        <footer class="is-foot">
          <div class="is-foot-left">
            <button
              type="button"
              class="is-reset"
              @click="onResetCurrent"
            >
              重置 {{ selectedPlayer }}P {{ tab === 'kb' ? '键盘' : '手柄' }}
            </button>
          </div>
          <div class="is-foot-right">
            <button
              v-if="canHotApply && isDirty"
              type="button"
              class="is-apply"
              data-testid="apply-input-now"
              @click="$emit('apply-now')"
            >
              保存并立即应用
            </button>
            <button type="button" class="is-done" @click="$emit('close')">
              {{ canHotApply && isDirty ? '稍后生效' : '完成' }}
            </button>
          </div>
        </footer>
      </div>
    </div>
  </Teleport>
</template>

<script setup>
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue'
import {
  useInputMapping,
  BUTTON_DEFS,
  PLAYER_IDS,
  RESERVED_HOTKEY_TOKENS,
  keyboardKeyLabel,
  normalizeKeyboardKey,
} from '../composables/useInputMapping.js'
import { useFocusTrap } from '../composables/useFocusTrap.js'
import { summarizeConnectedPads } from '../composables/useGamepads.js'
import { readPhysicalGamepads } from '../utils/physicalGamepads.js'
import { getPlatform } from '../constants/platforms.js'

const props = defineProps({
  platform: { type: String, default: null },
  canHotApply: { type: Boolean, default: false },
  isGuestMode: { type: Boolean, default: false },
  appliedSnapshot: { type: String, default: '' },
})
const emit = defineEmits(['close', 'apply-now'])

const panelRef = ref(null)
const listening = ref(null)
const gpListening = ref(null)
const imeNotice = ref('')

function cancelListening() {
  listening.value = null
  gpListening.value = null
}

useFocusTrap(panelRef, {
  onEscape: () => {
    if (listening.value !== null || gpListening.value !== null) {
      cancelListening()
    } else {
      emit('close')
    }
  },
})

const {
  mapping,
  setKeyboard,
  clearKeyboardKey,
  setGamepad,
  setPlayerPadIndex,
  applySplitKeyboardGamepadPreset,
  resetKeyboard,
  resetGamepad,
} = useInputMapping()

const fallbackSnapshot = JSON.stringify(mapping.value)
const baselineSnapshot = computed(() => props.appliedSnapshot || fallbackSnapshot)
const isDirty = computed(() => JSON.stringify(mapping.value) !== baselineSnapshot.value)

const selectedPlayer = ref(1)
const tab = ref('kb')
const gpCaptureCooldown = ref(false)
const connectedPads = ref([])

const prevPressed = Object.create(null)

function snapshotPhysicalPadButtons() {
  const rawPads = readPhysicalGamepads().filter((p) => p && p.connected !== false)
  for (const pad of rawPads) {
    for (let i = 0; i < (pad.buttons?.length || 0); i++) {
      prevPressed[`${pad.index}:${i}`] = Boolean(pad.buttons[i]?.pressed)
    }
  }
}

watch(
  () => props.isGuestMode,
  (guest) => {
    cancelListening()
    if (guest) selectedPlayer.value = 1
  },
  { immediate: true },
)

const currentPlayerConfig = computed(() => {
  const p = selectedPlayer.value
  return mapping.value?.players?.[p] || {
    keyboard: p === 1 ? mapping.value?.keyboard || {} : {},
    gamepad: p === 1 ? mapping.value?.gamepad || {} : {},
    padIndex: p === 1 ? 0 : null,
  }
})

const currentKeyboard = computed(() => currentPlayerConfig.value.keyboard || {})
const currentGamepad = computed(() => currentPlayerConfig.value.gamepad || {})
const currentPadValue = computed(() => {
  const idx = currentPlayerConfig.value.padIndex
  return typeof idx === 'number' ? String(idx) : 'none'
})

const HOTKEY_LABELS = {
  f2: '存档管理',
  f5: '快速存档',
  f8: '快速读档',
  f9: '静音切换',
  f10: '暂停切换',
  pause: '暂停切换',
  tab: '倍速快进',
  escape: '关闭浮层/返回',
}

const relevantButtons = computed(() => {
  if (!props.platform) return BUTTON_DEFS
  const p = getPlatform(props.platform)
  const allowed = new Set(p?.buttons || BUTTON_DEFS.map((b) => b.key))
  const labels = p?.buttonLabels || {}
  const rows = BUTTON_DEFS
    .filter((b) => allowed.has(b.key))
    .map((b) => ({ ...b, label: labels[b.key] || b.label }))

  const groupOrder = { dpad: 0, face: 1, shoulder: 2, system: 3 }
  return rows.sort((a, b) => {
    const g = (groupOrder[a.group] ?? 9) - (groupOrder[b.group] ?? 9)
    if (g !== 0) return g
    if (a.group === 'dpad') return 0
    return String(a.label).localeCompare(String(b.label), undefined, { numeric: true })
  })
})

const buttonConflicts = computed(() => {
  const out = {}
  const byKey = new Map()
  for (const b of relevantButtons.value) {
    const raw = currentKeyboard.value[b.key]
    const norm = raw ? normalizeKeyboardKey(raw) : ''
    if (!norm) continue
    if (!byKey.has(norm)) byKey.set(norm, [])
    byKey.get(norm).push(b)
  }

  for (const [norm, buttons] of byKey) {
    const isReserved = RESERVED_HOTKEY_TOKENS.has(norm)
    const isDuplicate = buttons.length > 1
    if (!isDuplicate && !isReserved) continue
    const tag = isDuplicate && isReserved
      ? '重复/快捷键'
      : isDuplicate
        ? '重复'
        : '快捷键冲突'
    for (const b of buttons) {
      out[b.key] = { tag, key: norm, isDuplicate, isReserved }
    }
  }
  return out
})

const conflictSummary = computed(() => {
  const messages = []
  const byKey = new Map()
  for (const b of relevantButtons.value) {
    const raw = currentKeyboard.value[b.key]
    const norm = raw ? normalizeKeyboardKey(raw) : ''
    if (!norm) continue
    if (!byKey.has(norm)) byKey.set(norm, [])
    byKey.get(norm).push(b.label)
  }
  for (const [norm, labels] of byKey) {
    const labelStr = keyboardKeyLabel(norm).toUpperCase()
    if (labels.length > 1) {
      messages.push(`键位重复：${labels.join('、')} 都绑定了「${labelStr}」`)
    }
    if (RESERVED_HOTKEY_TOKENS.has(norm)) {
      const hint = HOTKEY_LABELS[norm] ? `（${HOTKEY_LABELS[norm]}）` : ''
      messages.push(`快捷键冲突：「${labelStr}」原本用于系统快捷键${hint}，绑定后将优先响应游戏按键`)
    }
  }
  return messages
})

function selectPlayer(p) {
  selectedPlayer.value = p
  imeNotice.value = ''
  cancelListening()
}

function setTab(nextTab) {
  tab.value = nextTab
  imeNotice.value = ''
  cancelListening()
}

function padDeviceSuffix(idx) {
  const found = connectedPads.value.find((p) => p.index === idx)
  if (!found) return '（待接入）'
  const shortLabel = found.label.length > 20 ? `${found.label.slice(0, 20)}…` : found.label
  return ` · ${shortLabel}`
}

function onPadAssignChange(e) {
  cancelListening()
  const raw = e.target.value
  const nextIdx = raw === 'none' ? null : Number(raw)
  setPlayerPadIndex?.(selectedPlayer.value, Number.isInteger(nextIdx) ? nextIdx : null)
}

function onApplySplitPreset() {
  cancelListening()
  applySplitKeyboardGamepadPreset?.()
}

function onClearKey(btn) {
  cancelListening()
  imeNotice.value = ''
  if (typeof clearKeyboardKey === 'function') {
    clearKeyboardKey(btn, selectedPlayer.value)
  } else {
    setKeyboard(btn, '', selectedPlayer.value)
  }
}

function onResetCurrent() {
  cancelListening()
  imeNotice.value = ''
  if (tab.value === 'kb') resetKeyboard(selectedPlayer.value)
  else resetGamepad(selectedPlayer.value)
}

const platformName = computed(() => (props.platform ? getPlatform(props.platform).displayName : null))

function startListen(btn) {
  gpListening.value = null
  imeNotice.value = ''
  listening.value = btn
}

function startGpListen(btn) {
  listening.value = null
  imeNotice.value = ''
  // Snapshot already-held buttons so pressing A (button 0) via gamepad UI nav
  // does not immediately self-bind button 0 in the same animation frame (C5)!
  snapshotPhysicalPadButtons()
  gpListening.value = btn
}

function onKey(e) {
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    if (listening.value !== null || gpListening.value !== null) {
      cancelListening()
    } else {
      emit('close')
    }
    return
  }
  if (!listening.value) return
  e.preventDefault()
  e.stopPropagation()
  const normalized = normalizeKeyboardKey(e.key, e.code, e.location)
  if (!normalized) {
    imeNotice.value = '未能识别该按键（若开启了中文输入法，请切换为英文再试）'
    listening.value = null
    return
  }
  imeNotice.value = ''
  setKeyboard(listening.value, normalized, selectedPlayer.value)
  listening.value = null
}

let rafId = null
function pollGp() {
  const rawPads = readPhysicalGamepads().filter((p) => p && p.connected !== false)
  connectedPads.value = summarizeConnectedPads(rawPads)

  if (gpListening.value) {
    const assignedIdx = currentPlayerConfig.value.padIndex
    const candidatePads =
      typeof assignedIdx === 'number' && rawPads.some((p) => p.index === assignedIdx)
        ? rawPads.filter((p) => p.index === assignedIdx)
        : rawPads

    outer: for (const pad of candidatePads) {
      for (let i = 0; i < pad.buttons.length; i++) {
        const key = `${pad.index}:${i}`
        const pressed = Boolean(pad.buttons[i]?.pressed)
        // Skip Guide / Home (button 16) which is reserved for the menu chord (I5)
        if (i === 16) {
          prevPressed[key] = pressed
          continue
        }
        if (pressed && !prevPressed[key]) {
          if (assignedIdx === null && !props.isGuestMode) {
            setPlayerPadIndex?.(selectedPlayer.value, pad.index)
          }
          setGamepad(gpListening.value, i, selectedPlayer.value)
          gpListening.value = null
          gpCaptureCooldown.value = true
          prevPressed[key] = pressed
          break outer
        }
        prevPressed[key] = pressed
      }
    }
  } else {
    let anyPressed = false
    for (const pad of rawPads) {
      for (let i = 0; i < pad.buttons.length; i++) {
        const pressed = Boolean(pad.buttons[i]?.pressed)
        if (pressed) anyPressed = true
        prevPressed[`${pad.index}:${i}`] = pressed
      }
    }
    if (gpCaptureCooldown.value && !anyPressed) {
      gpCaptureCooldown.value = false
    }
  }
  rafId = requestAnimationFrame(pollGp)
}

function gamepadLabel(btn) {
  const idx = currentGamepad.value[btn]
  return typeof idx === 'number' ? `按钮 ${idx}` : '—'
}

onMounted(() => {
  window.addEventListener('keydown', onKey, true)
  snapshotPhysicalPadButtons()
  rafId = requestAnimationFrame(pollGp)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey, true)
  if (rafId) cancelAnimationFrame(rafId)
})
</script>

<style scoped>
.is-overlay {
  position: fixed; inset: 0; z-index: 200;
  display: flex; align-items: center; justify-content: center;
  background: rgba(0, 0, 0, 0.68);
  backdrop-filter: blur(6px);
  padding:
    calc(12px + env(safe-area-inset-top))
    calc(12px + env(safe-area-inset-right))
    calc(12px + env(safe-area-inset-bottom))
    calc(12px + env(safe-area-inset-left));
  box-sizing: border-box;
}
.is-panel {
  width: 520px; max-width: 100%; max-height: 90dvh;
  display: flex; flex-direction: column;
  background: #141416;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 18px;
  color: #fff;
  overflow: hidden;
  box-sizing: border-box;
}
.is-head {
  display: flex; align-items: center; justify-content: space-between;
  gap: 8px;
  padding: 14px 18px;
  border-bottom: 1px solid rgba(255,255,255,0.08);
  flex-shrink: 0;
}
.is-head-left {
  display: flex; align-items: center; gap: 10px; flex-wrap: wrap; min-width: 0;
}
.is-head h2 { margin: 0; font-size: 15px; font-weight: 600; }
.is-plat { color: rgba(255,255,255,0.72); font-weight: 400; margin-left: 6px; }
.is-gp-badge {
  font-size: 11px;
  padding: 2px 8px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.12);
  color: rgba(255, 255, 255, 0.8);
}
.is-gp-badge.online {
  background: rgba(52, 199, 89, 0.22);
  color: #4ade80;
}
.is-close {
  min-width: 34px; min-height: 34px; border-radius: 50%;
  background: transparent; color: rgba(255,255,255,0.8);
  border: 0; cursor: pointer; font-size: 20px; line-height: 1;
  flex-shrink: 0;
}
.is-close:hover { background: rgba(255,255,255,0.12); color: #fff; }

.is-players {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  flex-wrap: wrap;
  padding: 10px 18px 8px;
  border-bottom: 1px solid rgba(255,255,255,0.08);
  flex-shrink: 0;
}
.is-player-tabs {
  display: flex;
  gap: 4px;
  flex-wrap: wrap;
}
.is-ptab {
  min-height: 32px;
  padding: 5px 12px;
  border-radius: 8px;
  border: 1px solid rgba(255,255,255,0.14);
  background: rgba(255,255,255,0.06);
  color: rgba(255,255,255,0.85);
  font-size: 12px;
  font-weight: 700;
  cursor: pointer;
}
.is-ptab.active {
  background: #4f46e5;
  border-color: #818cf8;
  color: #fff;
}
.is-preset-btn {
  min-height: 32px;
  padding: 5px 10px;
  border-radius: 8px;
  border: 1px solid rgba(129, 140, 248, 0.5);
  background: rgba(99, 102, 241, 0.22);
  color: #e0e7ff;
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}
.is-preset-btn:hover {
  background: rgba(99, 102, 241, 0.34);
  color: #fff;
}

.is-pad-assign {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 8px 18px;
  background: rgba(255,255,255,0.03);
  border-bottom: 1px solid rgba(255,255,255,0.08);
  flex-shrink: 0;
}
.is-pad-label {
  font-size: 12px;
  color: rgba(255,255,255,0.84);
  white-space: nowrap;
}
.is-pad-select {
  flex: 1;
  min-width: 0;
  min-height: 34px;
  padding: 6px 10px;
  border-radius: 8px;
  border: 1px solid rgba(255,255,255,0.16);
  background: #1d1d21;
  color: #fff;
  font-size: 12px;
  font-family: inherit;
}

.is-tabs {
  display: flex;
  gap: 4px;
  padding: 10px 18px;
  border-bottom: 1px solid rgba(255,255,255,0.08);
  flex-shrink: 0;
}
.is-tabs button {
  flex: 1;
  min-height: 36px;
  padding: 7px 12px;
  background: transparent;
  color: rgba(255,255,255,0.76);
  border: 1px solid rgba(255,255,255,0.14);
  border-radius: 8px;
  font-size: 12px;
  cursor: pointer;
}
.is-tabs .active {
  background: rgba(59, 130, 246, 0.28);
  border-color: rgba(96, 165, 250, 0.65);
  color: #fff;
}

.is-warning {
  padding: 8px 18px;
  background: rgba(245, 158, 11, 0.16);
  border-bottom: 1px solid rgba(251, 191, 36, 0.35);
  color: #fde68a;
  font-size: 12px;
  line-height: 1.45;
  flex-shrink: 0;
}
.is-warn-line { margin: 2px 0; }

.is-grid {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 10px 18px;
  display: grid; grid-template-columns: 1fr; gap: 6px;
}
.is-row {
  display: grid;
  grid-template-columns: 78px minmax(0, 1fr);
  gap: 12px;
  align-items: center;
}
.is-label { display: flex; align-items: center; }
.is-btn {
  display: inline-block;
  padding: 4px 10px;
  border-radius: 8px;
  font-size: 12px; font-weight: 600;
  background: rgba(255,255,255,0.1);
  color: #fff;
}
.grp-dpad     { background: rgba(99, 102, 241, 0.32); }
.grp-face     { background: rgba(245, 158, 11, 0.3); }
.grp-shoulder { background: rgba(52, 199, 89, 0.28); }
.grp-system   { background: rgba(255, 255, 255, 0.16); }

.is-slot-wrap {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.is-slot {
  flex: 1;
  min-width: 0;
  min-height: 36px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  text-align: left;
  padding: 8px 12px;
  background: rgba(255,255,255,0.06);
  border: 1px solid rgba(255,255,255,0.14);
  border-radius: 8px;
  color: #fff;
  font-family: ui-monospace, monospace;
  font-size: 12px;
  cursor: pointer;
}
.is-slot-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.is-slot:hover { background: rgba(255,255,255,0.12); }
.is-slot.listening {
  background: rgba(37, 99, 235, 0.3);
  border-color: rgba(96, 165, 250, 0.75);
  color: #dbeafe;
}
.is-slot.conflict {
  border-color: rgba(251, 191, 36, 0.75);
  background: rgba(245, 158, 11, 0.12);
}
.is-conflict-tag {
  flex-shrink: 0;
  font-family: system-ui, sans-serif;
  font-size: 11px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.28);
  color: #fde68a;
}
.is-clear {
  min-width: 32px;
  min-height: 32px;
  border-radius: 7px;
  border: 1px solid rgba(255,255,255,0.14);
  background: rgba(255,255,255,0.08);
  color: rgba(255,255,255,0.82);
  cursor: pointer;
  font-size: 15px;
  line-height: 1;
  flex-shrink: 0;
}
.is-clear:hover {
  background: rgba(239, 68, 68, 0.26);
  color: #fecaca;
}

.is-note {
  margin: 0;
  padding: 8px 18px 10px;
  color: rgba(255,255,255,0.72);
  font-size: 12px;
  line-height: 1.5;
  flex-shrink: 0;
}

.is-foot {
  display: flex; justify-content: space-between; align-items: center; gap: 8px;
  flex-wrap: wrap;
  padding: 12px 18px;
  border-top: 1px solid rgba(255,255,255,0.08);
  flex-shrink: 0;
}
.is-foot-left, .is-foot-right { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.is-reset, .is-done, .is-apply {
  min-height: 36px;
  padding: 8px 14px; border-radius: 10px; font-size: 13px; font-weight: 600;
  cursor: pointer; border: 0;
}
.is-reset { background: rgba(255,255,255,0.12); color: #f5f5f7; }
.is-reset:hover { background: rgba(255,255,255,0.2); }
.is-apply { background: #4f46e5; color: #fff; }
.is-apply:hover { background: #4338ca; }
.is-done  { background: #2563eb; color: #fff; }
.is-done:hover { background: #1d4ed8; }

@media (min-width: 560px) and (min-height: 520px) {
  .is-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    column-gap: 14px;
    row-gap: 6px;
  }
  .is-row {
    grid-template-columns: 58px minmax(0, 1fr);
    gap: 8px;
  }
  .is-btn {
    padding: 4px 8px;
    white-space: nowrap;
  }
}

/* Short landscape phones (e.g. 667x375): make whole panel scrollable so the
   keybinding list never collapses to 20px! */
@media (max-height: 500px) {
  .is-overlay {
    padding: 8px;
    align-items: stretch;
  }
  .is-panel {
    max-height: calc(100dvh - 16px);
    overflow-y: auto;
    overscroll-behavior: contain;
  }
  .is-head { padding: 8px 14px; }
  .is-players { padding: 6px 14px; }
  .is-pad-assign { padding: 6px 14px; }
  .is-tabs { padding: 6px 14px; }
  .is-grid {
    flex: 1 0 auto;
    min-height: 180px;
    overflow-y: visible;
    padding: 8px 14px;
  }
  .is-note { padding: 6px 14px; }
  .is-foot { padding: 8px 14px; }
}

@media (max-width: 420px) {
  .is-head, .is-players, .is-pad-assign, .is-tabs, .is-grid, .is-note, .is-foot, .is-warning {
    padding-left: 12px;
    padding-right: 12px;
  }
  .is-row {
    grid-template-columns: 64px minmax(0, 1fr);
    gap: 8px;
  }
  .is-pad-assign {
    flex-wrap: wrap;
  }
  .is-pad-select {
    font-size: 16px;
  }
}

@media (pointer: coarse), (max-width: 768px) {
  .is-close,
  .is-ptab,
  .is-preset-btn,
  .is-tabs button,
  .is-slot,
  .is-clear,
  .is-reset,
  .is-done,
  .is-apply {
    min-height: 44px;
  }
  .is-close,
  .is-clear {
    min-width: 44px;
  }
}
</style>
