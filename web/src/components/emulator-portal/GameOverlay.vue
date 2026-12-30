<template>
  <div class="player-bar">
    <button class="bar-btn" type="button" @click="$emit('back')" aria-label="返回" title="返回">
      <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m15 18-6-6 6-6"/></svg>
      <span class="bar-btn-label">返回</span>
    </button>

    <button
      v-if="canUseArcadeControls"
      class="bar-btn"
      type="button"
      data-testid="coin-button"
      aria-label="投币"
      title="投币"
      :disabled="!arcadeControlsEnabled"
      @click="$emit('coin')"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="8" cy="8" r="6"/><path d="M18.1 10.4A6 6 0 1 1 10.4 18"/><path d="M7 6h1v4"/><path d="m16.7 13.9.7.7-2.8 2.8"/></svg>
      <span class="bar-btn-label">投币</span>
    </button>
    <button
      v-if="canUseArcadeControls"
      class="bar-btn"
      type="button"
      data-testid="start-button"
      aria-label="开始"
      title="开始"
      :disabled="!arcadeControlsEnabled"
      @click="$emit('start')"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m7 4 13 8L7 20V4z"/></svg>
      <span class="bar-btn-label">开始</span>
    </button>

    <div class="bar-center">
      <span
        class="bar-badge"
        :style="{ background: platform.color, color: badgeTextColor }"
      >{{ platform.label }}</span>
      <div class="bar-title-wrap">
        <h1 class="bar-title">{{ title }}</h1>
        <span v-if="titleEn" class="bar-title-en">{{ titleEn }}</span>
      </div>
      <span
        class="playing-led"
        :class="[`status-${effectiveStatus}`, { paused: effectiveStatus === 'paused' }]"
        data-testid="player-status-led"
        :title="statusMeta.title"
        role="status"
        aria-live="polite"
      >
        <span class="led-dot" aria-hidden="true"></span>{{ statusMeta.label }}
      </span>
    </div>

    <slot name="extras" />

    <button
      v-if="canToggleCrt"
      class="bar-btn bar-btn-crt"
      type="button"
      :class="{ active: crtEnabled }"
      data-testid="crt-toggle"
      aria-label="CRT 滤镜"
      :aria-pressed="crtEnabled"
      :disabled="controlsDisabled"
      :title="crtEnabled ? '关闭 CRT 滤镜' : '开启 CRT 滤镜'"
      @click.stop="$emit('toggle-crt')"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect width="20" height="14" x="2" y="3" rx="2"/><line x1="8" x2="16" y1="21" y2="21"/><line x1="12" x2="12" y1="17" y2="21"/></svg>
      <span class="bar-btn-label">CRT</span>
    </button>
    <button
      v-if="canSave"
      class="bar-btn"
      type="button"
      :class="{ active: savesOpen }"
      data-testid="save-drawer-button"
      aria-label="存档"
      :aria-expanded="savesOpen"
      :disabled="controlsDisabled"
      title="存档管理 (F2)"
      @click.stop="$emit('save-state')"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z"/><polyline points="17 21 17 13 7 13 7 21"/><polyline points="7 3 7 8 15 8"/></svg>
      <span class="bar-btn-label bar-btn-label-desk">存档</span>
    </button>
    <button
      v-if="canSave"
      class="bar-btn bar-btn-quickload"
      type="button"
      data-testid="quick-load-button"
      aria-label="读档"
      :disabled="controlsDisabled || effectiveStatus === 'loading' || effectiveStatus === 'waiting'"
      title="快速读取最近存档 (F8)"
      @click.stop="$emit('load-state')"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="1 4 1 10 7 10"/><path d="M3.51 15a9 9 0 1 0 2.13-9.36L1 10"/></svg>
      <span class="bar-btn-label bar-btn-label-desk">读档</span>
    </button>
    <button
      class="bar-btn bar-btn-controls"
      type="button"
      :class="{ active: controlsOpen }"
      data-testid="control-menu-button"
      aria-label="控制菜单"
      :aria-expanded="controlsOpen"
      :disabled="controlsDisabled"
      title="运行控制与音量"
      @click.stop="$emit('toggle-controls')"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="1" y1="14" x2="7" y2="14"/><line x1="9" y1="8" x2="15" y2="8"/><line x1="17" y1="16" x2="23" y2="16"/></svg>
      <span class="bar-btn-label bar-btn-label-desk">控制</span>
    </button>
    <button
      class="bar-btn bar-btn-keys"
      type="button"
      :disabled="controlsDisabled"
      @click.stop="$emit('keys')"
      aria-label="按键设置"
      title="按键设置与键位说明"
    >
      <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="6" width="20" height="12" rx="3"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M8 14h.01M12 14h.01M16 14h.01"/></svg>
      <span class="bar-btn-label bar-btn-label-desk">键位</span>
    </button>
    <button
      v-if="canFullscreen"
      class="bar-btn bar-btn-accent"
      type="button"
      data-testid="fullscreen-button"
      :aria-label="isFullscreen ? '退出全屏' : '全屏'"
      :aria-pressed="isFullscreen"
      :disabled="controlsDisabled"
      :title="isFullscreen ? '退出全屏 (Esc)' : '全屏游玩'"
      @click.stop="$emit('fullscreen')"
    >
      <svg v-if="!isFullscreen" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/></svg>
      <svg v-else width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 3v3a2 2 0 0 1-2 2H3"/><path d="M21 8h-3a2 2 0 0 1-2-2V3"/><path d="M3 16h3a2 2 0 0 1 2 2v3"/><path d="M16 21v-3a2 2 0 0 1 2-2h3"/></svg>
      <span class="bar-btn-label">{{ isFullscreen ? '退出' : '全屏' }}</span>
    </button>
  </div>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'

const props = defineProps({
  title: String,
  titleEn: { type: String, default: '' },
  platform: { type: Object, required: true },
  coreName: String,
  canSave: { type: Boolean, default: true },
  canUseArcadeControls: { type: Boolean, default: false },
  arcadeControlsEnabled: { type: Boolean, default: false },
  canToggleCrt: { type: Boolean, default: false },
  crtEnabled: { type: Boolean, default: false },
  isPaused: { type: Boolean, default: false },
  status: { type: String, default: '' },
  controlsOpen: { type: Boolean, default: false },
  savesOpen: { type: Boolean, default: false },
})
defineEmits(['back', 'fullscreen', 'keys', 'save-state', 'load-state', 'coin', 'start', 'toggle-crt', 'toggle-controls'])

const isIOS = /iPhone|iPad|iPod/.test(navigator.userAgent)
  || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1)
const hasFs = !!(document.fullscreenEnabled || document.webkitFullscreenEnabled)
const canFullscreen = hasFs && !isIOS

const isFullscreen = ref(false)
function syncFullscreen() {
  isFullscreen.value = Boolean(document.fullscreenElement || document.webkitFullscreenElement)
}

onMounted(() => {
  syncFullscreen()
  document.addEventListener('fullscreenchange', syncFullscreen)
  document.addEventListener('webkitfullscreenchange', syncFullscreen)
})
onBeforeUnmount(() => {
  document.removeEventListener('fullscreenchange', syncFullscreen)
  document.removeEventListener('webkitfullscreenchange', syncFullscreen)
})

const effectiveStatus = computed(() => {
  if (
    props.status === 'loading'
    || props.status === 'waiting'
    || props.status === 'playing'
    || props.status === 'paused'
    || props.status === 'password'
    || props.status === 'error'
  ) {
    return props.status
  }
  return props.isPaused ? 'paused' : 'playing'
})

const controlsDisabled = computed(() => (
  effectiveStatus.value === 'error' || effectiveStatus.value === 'password'
))

const STATUS_MAP = {
  loading: { label: '加载中', title: '正在加载游戏' },
  waiting: { label: '等待房主', title: '等待房主进入房间' },
  playing: { label: '运行中', title: '游戏运行中' },
  paused: { label: '已暂停', title: '已暂停' },
  password: { label: '需密码', title: '请输入房间密码' },
  error: { label: '出错', title: '加载或运行出错' },
}
const statusMeta = computed(() => STATUS_MAP[effectiveStatus.value] || STATUS_MAP.playing)

// Pick high-contrast ink color against any platform badge hex color (WCAG AA >= 4.5:1)
function relativeLuminance(hex) {
  const raw = String(hex || '').trim().replace(/^#/, '')
  if (!/^[0-9a-fA-F]{6}$/.test(raw)) return 0.1
  const toLinear = (c) => {
    const s = c / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  }
  const r = toLinear(parseInt(raw.slice(0, 2), 16))
  const g = toLinear(parseInt(raw.slice(2, 4), 16))
  const b = toLinear(parseInt(raw.slice(4, 6), 16))
  return 0.2126 * r + 0.7152 * g + 0.0722 * b
}

const badgeTextColor = computed(() => {
  const lum = relativeLuminance(props.platform?.color)
  return lum > 0.179 ? '#090D16' : '#FFFFFF'
})
</script>

<style scoped>
/* Dark chrome bar — stays dark regardless of app theme (canvas is black). */
.player-bar {
  --b-bg:        rgba(18, 18, 20, 0.94);
  --b-border:    rgba(255, 255, 255, 0.1);
  --b-btn-bg:    rgba(255, 255, 255, 0.09);
  --b-btn-hover: rgba(255, 255, 255, 0.18);
  --b-text:      #F5F5F7;
  --b-muted:     rgba(235, 235, 245, 0.78);
  --b-tertiary:  rgba(235, 235, 245, 0.72);

  /* Always visible — takes its own row in the .player-page flex column, so
     the canvas below sizes itself to the remaining viewport. */
  flex-shrink: 0;

  display: flex;
  align-items: center;
  gap: 8px;
  padding:
    calc(10px + env(safe-area-inset-top))
    calc(14px + env(safe-area-inset-right))
    10px
    calc(14px + env(safe-area-inset-left));
  background: var(--b-bg);
  color: var(--b-text);
  max-width: 100%;
  box-sizing: border-box;
}

.bar-center {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 10px;
  overflow: hidden;
  min-width: 0;
}
.bar-badge {
  flex-shrink: 0;
  font-size: 11px;
  font-weight: 700;
  padding: 2px 8px;
  border-radius: 4px;
  color: #fff;
  letter-spacing: 0.02em;
  line-height: 1.4;
}
.bar-title-wrap {
  min-width: 0;
  max-width: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  line-height: 1.15;
  overflow: hidden;
}
.bar-title {
  max-width: 100%;
  font-size: 14px;
  font-weight: 600;
  color: var(--b-text);
  margin: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  letter-spacing: -0.01em;
}
.bar-core {
  font-family: ui-monospace, 'SF Mono', monospace;
  font-size: 11px;
  color: var(--b-tertiary);
  flex-shrink: 0;
}
/* Status LED — reflects real loading / playing / paused / error state */
.playing-led {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 2px 8px;
  border-radius: var(--r-pill);
  background: rgba(52, 199, 89, 0.2);
  color: #4ade80;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.02em;
  flex-shrink: 0;
  white-space: nowrap;
}
.playing-led.status-loading {
  background: rgba(8, 145, 178, 0.24);
  color: #A5F3FC;
}
.playing-led.status-loading .led-dot {
  background: #22D3EE;
  animation: led-pulse 1.1s ease-in-out infinite;
}
.playing-led.status-waiting,
.playing-led.status-paused,
.playing-led.status-password,
.playing-led.paused {
  background: rgba(245, 158, 11, 0.22);
  color: #fcd34d;
}
.playing-led.status-waiting .led-dot,
.playing-led.status-paused .led-dot,
.playing-led.status-password .led-dot,
.playing-led.paused .led-dot {
  background: #fbbf24;
  animation: none;
}
.playing-led.status-error {
  background: rgba(239, 68, 68, 0.24);
  color: #fca5a5;
}
.playing-led.status-error .led-dot {
  background: #f87171;
  animation: none;
}
.led-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #4ade80;
  animation: led-pulse 1.6s ease-in-out infinite;
}
@keyframes led-pulse {
  0%, 100% { opacity: 1; }
  50%      { opacity: 0.4; }
}
@media (max-width: 720px) {
  .playing-led { display: none; }
}

.bar-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  min-width: 36px;
  min-height: 36px;
  padding: 4px 10px;
  border-radius: 6px;
  border: 1px solid var(--b-border);
  background: var(--b-btn-bg);
  color: var(--b-text);
  font-size: 13px;
  font-weight: 500;
  font-family: inherit;
  white-space: nowrap;
  cursor: pointer;
  transition: background 0.16s ease, border-color 0.16s ease, color 0.16s ease, transform 0.1s ease;
  flex-shrink: 0;
}
.bar-btn:hover:not(:disabled) {
  background: var(--b-btn-hover);
  border-color: rgba(255, 255, 255, 0.22);
  color: #fff;
}
.bar-btn:active:not(:disabled) { transform: scale(0.96); }
.bar-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
  transform: none;
}
.bar-title-en {
  max-width: 100%;
  color: var(--b-muted);
  font-size: 11px;
  font-weight: 400;
  line-height: 1.2;
  text-align: center;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.bar-btn-accent {
  background: rgba(8, 145, 178, 0.28);
  border-color: rgba(34, 211, 238, 0.55);
  color: #CFFAFE;
}
.bar-btn-accent:hover:not(:disabled) {
  background: rgba(8, 145, 178, 0.42);
  color: #fff;
}
.bar-btn.active,
.bar-btn-crt.active {
  background: rgba(8, 145, 178, 0.34);
  border-color: rgba(34, 211, 238, 0.65);
  color: #fff;
}
.bar-btn-crt.active:hover:not(:disabled) {
  background: rgba(8, 145, 178, 0.46);
  color: #fff;
}

@media (max-width: 1080px) {
  .bar-btn-label-desk { display: none; }
}
@media (max-width: 820px) {
  .bar-btn-label { display: none; }
  .bar-btn { padding: 6px; min-width: 36px; min-height: 36px; }
  .bar-title { font-size: 13px; }
  .bar-title-wrap { flex: 1; align-items: flex-start; }
  .bar-title-en { text-align: left; }
  .bar-core { display: none; }
  .player-bar {
    gap: 5px;
    padding:
      calc(8px + env(safe-area-inset-top))
      calc(10px + env(safe-area-inset-right))
      8px
      calc(10px + env(safe-area-inset-left));
  }
}
@media (max-height: 500px) and (orientation: landscape) {
  .player-bar {
    gap: 5px;
    padding:
      calc(4px + env(safe-area-inset-top))
      calc(10px + env(safe-area-inset-right))
      4px
      calc(10px + env(safe-area-inset-left));
  }
  .bar-btn { min-height: 34px; min-width: 34px; padding: 3px 6px; }
  .bar-title { font-size: 12px; }
  .bar-badge, .bar-core { display: none; }
}
@media (max-width: 480px) {
  .player-bar {
    gap: 3px;
    padding:
      calc(6px + env(safe-area-inset-top))
      calc(4px + env(safe-area-inset-right))
      6px
      calc(4px + env(safe-area-inset-left));
  }
  .bar-center { gap: 4px; }
  .bar-badge { display: none; }
  .bar-title { font-size: 12px; }
  .bar-title-en { font-size: 10px; }
  .bar-btn { min-width: 28px; min-height: 36px; padding: 3px; }
}
@media (max-width: 380px) {
  .player-bar {
    gap: 3px;
    padding: 6px 3px;
    padding-top: calc(6px + env(safe-area-inset-top));
    padding-right: calc(3px + env(safe-area-inset-right));
    padding-left: calc(3px + env(safe-area-inset-left));
  }
  .bar-center { gap: 3px; min-width: 64px; }
  .bar-badge { display: none; }
  .bar-title { font-size: 12px; }
  .bar-title-en { display: none; }
  .bar-btn { min-width: 28px; min-height: 36px; padding: 3px; }
  /* Tuck secondary controls into ControlPopover on ≤380px so the game title stays readable */
  .bar-btn-crt,
  .bar-btn-quickload,
  .bar-btn-keys {
    display: none;
  }
}
</style>
