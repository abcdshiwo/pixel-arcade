<template>
  <main
    ref="playerRef"
    class="player-page"
    :class="{ 'has-room-panel': isRoomMode && showRoom }"
    @click="onBackgroundClick"
  >
    <GameOverlay
      :title="displayName"
      :title-en="displayNameEn"
      :platform="platformInfo"
      :can-save="canUseSaves"
      :can-use-arcade-controls="isArcade"
      :arcade-controls-enabled="arcadeControlsEnabled"
      :can-toggle-crt="isArcade"
      :crt-enabled="crtEnabled"
      :is-paused="emulatorPaused"
      :status="playerStatus"
      :controls-open="showControls"
      :saves-open="showSaves"
      @back="goBack"
      @fullscreen="onFullscreen"
      @keys="openInputSettings"
      @save-state="toggleSaveDrawer"
      @load-state="onQuickLoad"
      @coin="pressArcadeControl('select')"
      @start="pressArcadeControl('start')"
      @toggle-crt="toggleCrt"
      @toggle-controls="toggleControlsMenu"
    >
      <template #extras>
        <!-- Version switcher: only when this game has multi-version siblings -->
        <div v-if="!isRoomMode && siblings.length > 1" class="ver-switch" @click.stop>
          <button class="ver-btn" @click="versionMenuOpen = !versionMenuOpen">
            <span class="ver-cur">{{ currentVersionLabel }}</span>
            <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><polyline points="6 9 12 15 18 9"/></svg>
          </button>
          <div v-if="versionMenuOpen" class="ver-menu">
            <button
              v-for="v in siblings"
              :key="v.id"
              class="ver-item"
              :class="{ active: v.id === romMeta?.id }"
              @click="switchVersion(v)"
            >{{ v.id === (romMeta?.parentRomId ?? romMeta?.id) ? '原版' : (v.versionLabel || '变体') }}</button>
          </div>
        </div>

        <button
          v-if="!isRoomMode && netplayEnabled && romMeta && !fatalError && !roomPasswordRequired && !roomClosed"
          type="button"
          class="solo-coop-btn"
          data-testid="solo-to-room-btn"
          title="一键开房邀好友一起玩"
          aria-label="一键开房邀好友一起玩"
          :disabled="creatingSoloRoom"
          @click.stop="startSoloCoopRoom"
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2" />
            <circle cx="9" cy="7" r="4" />
            <path d="M22 21v-2a4 4 0 0 0-3-3.87" />
            <path d="M16 3.13a4 4 0 0 1 0 7.75" />
          </svg>
          <span class="solo-coop-label">{{ creatingSoloRoom ? '开房中…' : '邀好友' }}</span>
        </button>

        <button
          v-if="isRoomMode"
          class="room-chip"
          :class="{ active: showRoom }"
          :aria-label="`打开房间面板（${Object.keys(signalPeers).length} 人${unreadChatCount > 0 ? `，${unreadChatCount} 条未读消息` : ''}）`"
          @click="showRoom = !showRoom"
          title="房间"
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/></svg>
          <span class="chip-count">{{ Object.keys(signalPeers).length }}</span>
          <span
            v-if="primaryRoomPingMs !== null"
            class="chip-ping"
            :class="pingQualityClass(primaryRoomPingMs)"
          >
            {{ primaryRoomPingMs }}ms
          </span>
          <span
            v-if="unreadChatCount > 0 && !showRoom"
            class="chip-unread"
            data-testid="room-unread-badge"
          >
            {{ unreadChatCount > 99 ? '99+' : unreadChatCount }}
          </span>
        </button>
      </template>
    </GameOverlay>

    <div class="emu-area">
      <div class="emu-frame">
        <!-- Host / solo: real Nostalgist emulator.
             Only render when we KNOW we're solo or the host. If we're in a
             room but role is still unknown (welcome not arrived yet), show
             the waiting-guest view instead — starting the emulator for a
             future guest wastes cores + triggers an unmount race. -->
        <EmulatorPortal
          v-if="emulatorReady"
          ref="portalRef"
          class="crt-display"
          :class="{ 'crt-enabled': crtEnabled }"
          :core="platformInfo.core"
          :core-js-url="platformInfo.coreJsUrl"
          :core-wasm-url="platformInfo.coreWasmUrl"
          :rom="rom"
          :bios="bios"
          :sram="initialSram"
          :volume="audioVolume / 100"
          :muted="audioMuted"
          :retroarch-config="retroarchConfig"
          @booted="onBooted"
          @progress="onEmulatorProgress"
          @error="onEmulatorError"
        />

        <div v-else-if="isRoomMode && roomPasswordRequired" class="emu-error">
          <form class="error-card room-pw-card" @submit.prevent="onSubmitDirectRoomPassword">
            <p class="room-pw-title">房间 {{ roomCode }} 需要密码</p>
            <input
              v-model="roomPasswordDraft"
              type="password"
              class="input room-pw-input"
              data-testid="direct-room-password-input"
              placeholder="输入房间密码"
              autofocus
              required
              @keydown.stop
              @keyup.stop
            />
            <p v-if="roomPasswordError" class="room-pw-err" role="alert">{{ roomPasswordError }}</p>
            <div class="room-pw-actions">
              <button type="button" class="btn" @click="goBack">返回大厅</button>
              <button
                type="submit"
                class="btn btn-primary"
                data-testid="direct-room-password-submit"
                :disabled="roomPasswordBusy || !roomPasswordDraft"
              >
                {{ roomPasswordBusy ? '验证中…' : '进入房间' }}
              </button>
            </div>
          </form>
        </div>

        <div v-else-if="fatalError" class="emu-error" role="alert">
          <div class="error-card">
            <p>{{ fatalError }}</p>
            <div class="error-actions">
              <button
                v-if="fatalErrorNeedsLogin"
                type="button"
                class="btn btn-primary"
                data-testid="error-login-btn"
                @click="goToLogin"
              >
                去登录
              </button>
              <button
                v-else-if="fatalErrorCanRetry && !roomClosed"
                type="button"
                class="btn btn-primary"
                data-testid="error-retry-btn"
                @click="retryLoad"
              >
                重试
              </button>
              <button type="button" class="btn" :class="{ 'btn-primary': !fatalErrorNeedsLogin && (!fatalErrorCanRetry || roomClosed) }" @click="goBack">
                {{ isRoomMode ? '返回大厅' : '返回列表' }}
              </button>
            </div>
          </div>
        </div>

        <!-- Guest (or role not yet determined in a room): remote video stream -->
        <div
          v-else-if="isRoomMode && !isHostMode"
          class="guest-view crt-display"
          :class="{ 'crt-enabled': crtEnabled }"
        >
          <video
            ref="remoteVideoRef"
            class="remote-video"
            :class="{ 'stream-visible': remoteStreamActive }"
            autoplay
            playsinline
            muted
            @playing="onVideoPlaying"
          ></video>
          <!-- Waiting overlay: connecting / no stream yet -->
          <div v-if="!remoteStreamActive" class="guest-waiting">
            <div v-if="!roomClosed && !(!hasHostInRoom && connectionStatus === '房主已离开，房间暂空')" class="spinner"></div>
            <p>{{ !signalMe ? '正在进入房间…' : (hasHostInRoom ? '等待房主画面…' : '等待房主进入房间…') }}</p>
            <p class="muted">{{ connectionStatus }}</p>
          </div>
          <!-- Mute badge: auto-start is always muted to bypass browser autoplay
               policy; this chip lets the user opt in to audio with a tap. -->
          <button v-if="remoteStreamActive && isMuted" class="unmute-chip" @click="unmuteRemote">
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5 6 9H2v6h4l5 4V5zM23 9l-6 6M17 9l6 6"/></svg>
            点击取消静音
          </button>
        </div>

        <!-- Independent loading overlay: stays visible over EmulatorPortal until
             onBooted() fires so core JS/WASM download never shows a black screen. -->
        <div
          v-if="!booted && !fatalError && !roomPasswordRequired && !(isRoomMode && !isHostMode)"
          class="emu-loading"
          data-testid="emulator-loading-overlay"
          role="status"
          aria-live="polite"
        >
          <div class="loading-stack">
            <div class="loading-glow"></div>
            <div class="spinner"></div>
          </div>
          <p class="emu-loading-title">
            <span class="dot" style="--i:0"></span><span class="dot" style="--i:1"></span><span class="dot" style="--i:2"></span>
            正在开机
          </p>
          <p class="emu-loading-game">{{ displayName }}</p>
          <p v-if="displayNameEn" class="emu-loading-game-en">{{ displayNameEn }}</p>
          <div v-if="loadingProgress.percent.value !== null || loadingProgress.detailText.value" class="emu-progress-wrap">
            <div
              class="emu-progress-track"
              role="progressbar"
              :aria-valuenow="loadingProgress.percent.value ?? undefined"
              aria-valuemin="0"
              aria-valuemax="100"
              aria-label="游戏与模拟器下载进度"
            >
              <div
                class="emu-progress-bar"
                :class="{ indeterminate: loadingProgress.percent.value === null }"
                :style="loadingProgress.percent.value !== null ? { width: `${loadingProgress.percent.value}%` } : undefined"
              ></div>
            </div>
            <p class="emu-progress-meta">
              <span v-if="loadingProgress.percent.value !== null">{{ loadingProgress.percent.value }}%</span>
              <span v-if="loadingProgress.detailText.value">{{ loadingProgress.detailText.value }}</span>
            </p>
          </div>
          <p class="emu-loading-sub">{{ loadingSub }}</p>
          <button v-if="loadingSlow" type="button" class="btn btn-sm emu-loading-retry" @click="retryLoad">长时间未加载，点此重试</button>
        </div>

        <KeymapHintOverlay
          :open="showKeymapHint"
          :force-visible="keymapHintManual"
          :platform="romMeta?.platform || 'arcade'"
          :keyboard-mapping="player1KeyMap"
          :can-save="canUseSaves"
          :show-fast-forward-hint="!isRoomMode"
          @close="dismissKeymapHint({ markSeen: true })"
        />

        <Transition name="hint">
          <div
            v-if="resumePrompt && booted && !fatalError"
            class="resume-banner"
            role="status"
            data-testid="resume-progress-banner"
            @click.stop
          >
            <span class="resume-banner-text">
              发现上次进度（{{ resumePrompt.label }} · {{ fmtTime(resumePrompt.updatedAt) }}）
            </span>
            <button
              type="button"
              class="resume-banner-btn resume-banner-primary"
              data-testid="resume-progress-btn"
              @click="onResumeLastProgress"
            >
              继续上次进度
            </button>
            <button
              type="button"
              class="resume-banner-btn"
              data-testid="resume-dismiss-btn"
              @click="dismissResumePrompt"
            >
              忽略
            </button>
          </div>
        </Transition>
      </div>
    </div>

    <Transition name="hint">
      <div
        v-if="showRotateHint && !showRoom"
        class="rotate-hint"
        :class="{ 'is-bottom-dock': (remoteStreamActive && isMuted) || (resumePrompt && booted && !fatalError) }"
        @click="showRotateHint = false"
      >
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5"><rect x="4" y="2" width="16" height="20" rx="2"/><path d="M12 18h.01"/></svg>
        横屏体验更佳
      </div>
    </Transition>

    <Transition name="hint">
      <div v-if="toastText" class="toast" role="status" aria-live="polite">{{ toastText }}</div>
    </Transition>

    <!-- Virtual pad: host/solo on touch devices, or guest that's allowed to play -->
    <VirtualGamepad
      v-if="(rom && !isGuestMode) || (isGuestMode && canGuestPlay)"
      :platform="romMeta?.platform"
      :on-button="guestButtonInterceptor"
    />

    <RoomPanel
      v-if="isRoomMode"
      :open="showRoom"
      :code="roomCode"
      :connected="signalConnected"
      :is-host="isHostMode"
      :allow-play="roomAllowPlay"
      :has-host="hasHostInRoom"
      :stream-active="remoteStreamActive"
      :room-closed="roomClosed"
      :me-peer-id="signalMe?.peerId"
      :p2-peer-id="p2PeerId"
      :latencies="peerLatencies"
      :peers="signalPeers"
      :chat="signalChat"
      @close="showRoom = false"
      @send="sendChat"
      @assign-p2="assignP2"
      @claim-p2="claimP2"
      @release-p2="releaseP2"
      @share-card="onOpenRoomShareCard"
    />

    <SaveDrawer
      v-if="canUseSaves"
      :open="showSaves"
      :slots="saveManager.slots.value"
      :sram-info="saveManager.sramInfo.value"
      :active-manual-slot="saveManager.activeManualSlot.value"
      :auto-save-on-exit="saveManager.autoSaveOnExit.value"
      :busy-slot="busySaveSlot"
      :loading="saveManager.loading.value"
      :load-error="saveManager.loadError.value"
      :conflicts="saveManager.conflicts.value"
      :pending-count="saveManager.pendingCount.value"
      :syncing-pending="saveManager.syncingPending.value"
      :sram-guard="saveManager.sramGuard.value"
      :other-version-saves="saveManager.otherVersionSaves.value"
      :other-saves-loading="saveManager.otherSavesLoading.value"
      :other-saves-error="saveManager.otherSavesError.value"
      :is-authenticated="Boolean(isAuthed)"
      @close="showSaves = false; refocusEmulatorCanvas()"
      @select-slot="(s) => saveManager.setActiveManualSlot(s)"
      @save-slot="onSaveToSlot"
      @load-slot="onLoadFromSlot"
      @delete-slot="onDeleteSlot"
      @export-slot="onExportSlot"
      @import-file="onImportSlotFile"
      @update:auto-save-on-exit="(v) => saveManager.setAutoSaveOnExit(v)"
      @retry="saveManager.refreshSlots()"
      @sync-pending="onSyncPendingSlots"
      @resolve-conflict="onResolveConflict"
      @accept-sram-overwrite="onAcceptSramOverwrite"
      @reject-sram-overwrite="onRejectSramOverwrite"
      @refresh-other-saves="saveManager.loadOtherVersionSaves()"
      @export-other-save="onExportOtherSave"
      @delete-other-save="onDeleteOtherSave"
    />

    <ControlPopover
      :open="showControls"
      :is-paused="emulatorPaused"
      :is-muted="effectiveMuted"
      :volume="audioVolume"
      :is-fast-forward="emulatorFastForward"
      :can-control-emulation="!isGuestMode && booted"
      :can-fast-forward="!isRoomMode && !isGuestMode && booted"
      :can-quick-load="canUseSaves && booted && !isGuestMode && !fatalError"
      :can-toggle-crt="isArcade && !fatalError"
      :crt-enabled="crtEnabled"
      :can-open-keys="!fatalError && !roomPasswordRequired"
      :show-local-arcade-multiplayer="isArcade && !isRoomMode && booted"
      :can-set-cover="canSetCover"
      :setting-cover="settingCover"
      @close="showControls = false; refocusEmulatorCanvas()"
      @toggle-pause="onTogglePause"
      @toggle-mute="onToggleMute"
      @update:volume="onUpdateVolume"
      @toggle-fast-forward="onToggleFastForward"
      @quick-load="showControls = false; onQuickLoad()"
      @toggle-crt="toggleCrt"
      @open-keys="openInputSettings"
      @reset-game="onResetGame"
      @show-keymap-hint="openKeymapHintFromMenu"
      @arcade-player-control="pressLocalPlayerArcadeControl"
      @set-cover="onSetCurrentFrameAsCover"
    />

    <InputSettings
      v-if="showInput"
      :platform="romMeta?.platform"
      :is-guest-mode="Boolean(isRoomMode && !isHostMode)"
      :can-hot-apply="booted && !isGuestMode && !applyingInput"
      :applied-snapshot="appliedInputSnapshot"
      @close="showInput = false; refocusEmulatorCanvas()"
      @apply-now="onHotApplyInput"
    />

    <ShareCardDialog
      :open="showShareCard"
      :mode="shareMode"
      :room-code="shareRoomCode"
      :room-name="shareRoomName"
      :host-username="shareHostUsername"
      :has-password="shareHasPassword"
      :has-vacant-p2="shareHasVacantP2"
      :rom-id="shareRomId"
      :game-title="shareGameTitle"
      :game-title-en="shareGameTitleEn"
      :platform="sharePlatform"
      :thumbnail-url="shareThumbnailUrl"
      :live-preview-blob="sharePreviewBlob"
      @close="onCloseShareCard"
    />
  </main>
</template>

<script>
let nextPlayerInstanceSeq = 1
</script>

<script setup>
import { ref, onMounted, onBeforeUnmount, computed, watch, shallowRef, nextTick } from 'vue'
import { useRouter, useRoute } from 'vue-router'
import { api } from '../api/client.js'
import { getPlatformInfo } from '../data/config.js'
import { getArcadeTitle } from '../utils/arcadeTitles.js'
import { isEditableEventTarget } from '../utils/editableTarget.js'
import { resolvePlayerHotkey } from '../utils/playerHotkeys.js'
import { usePlayerSaves } from '../composables/usePlayerSaves.js'
import { fmtTime, hasVersionedThumbnail } from '../utils/format.js'
import {
  createArtifactGenerationGuard,
  resolveBuildArtifacts,
} from '../composables/nostalgist.js'
import {
  useInputMapping,
  UNASSIGNED_JOYPAD_INDEX,
  buildPlayer2KeyMap,
  buildPlayer2RetroarchConfig,
  keyboardEventInit,
  resolveEffectiveLocalPlayerKeyMaps,
} from '../composables/useInputMapping.js'
import { setNativeGamepadMask } from '../utils/physicalGamepads.js'
import { useAuth } from '../composables/useAuth.js'
import { useSettings } from '../composables/useSettings.js'
import { useRecentPlays } from '../composables/useRecentPlays.js'
import { activeDialog, useDialog, useToast } from '../composables/useDialog.js'
import { usePlayerLoading, formatPlayerError } from '../composables/usePlayerLoading.js'
import { safeGetItem, safeSetItem } from '../utils/safeStorage.js'
import { usePlayerRoom, formatRoomApiError } from '../composables/usePlayerRoom.js'
import { useGamepads } from '../composables/useGamepads.js'
import EmulatorPortal from '../components/emulator-portal/EmulatorPortal.vue'
import GameOverlay from '../components/emulator-portal/GameOverlay.vue'
import VirtualGamepad from '../components/emulator-portal/VirtualGamepad.vue'
import RoomPanel from '../components/emulator-portal/RoomPanel.vue'
import SaveDrawer from '../components/emulator-portal/SaveDrawer.vue'
import ControlPopover from '../components/emulator-portal/ControlPopover.vue'
import KeymapHintOverlay from '../components/emulator-portal/KeymapHintOverlay.vue'
import InputSettings from '../components/InputSettings.vue'
import ShareCardDialog from '../components/ShareCardDialog.vue'

const props = defineProps({ id: String })
const router = useRouter()
const route = useRoute()
const playerInstanceId = nextPlayerInstanceSeq++
let instanceUnmounted = false
const { retroarchConfig: inputCfg, mapping } = useInputMapping()
const { user: authUser, isAuthed, loading: authLoading } = useAuth()
const { settings } = useSettings()
const { recordRecentPlay } = useRecentPlays()
const dialog = useDialog()
const toast = useToast()
const loadingProgress = usePlayerLoading()
const player1KeyMap = shallowRef({ ...(mapping.value?.players?.[1]?.keyboard || mapping.value?.keyboard || {}) })
const player2KeyMap = shallowRef(buildPlayer2KeyMap(player1KeyMap.value))
const localPlayerKeyMaps = shallowRef(
  resolveEffectiveLocalPlayerKeyMaps(
    mapping.value?.players || { 1: { keyboard: player1KeyMap.value } },
  ),
)
const appliedInputSnapshot = ref(JSON.stringify(mapping.value || {}))
const gamepadOverlayMaskToken = Symbol('player-overlay-mask')

// -- State --
const playerRef = ref(null)
const portalRef = ref(null)
const remoteVideoRef = ref(null)
const showRotateHint = ref(false)
const showInput = ref(false)
const showRoom = ref(false)
const showSaves = ref(false)
const showControls = ref(false)
const showKeymapHint = ref(false)
const keymapHintManual = ref(false)
const applyingInput = ref(false)
const settingCover = ref(false)
const toastText = ref('')
const fatalError = ref(null)
const fatalErrorNeedsLogin = ref(false)
const fatalErrorCanRetry = ref(true)
const romMeta = ref(null)
const VOLUME_STORAGE_KEY = 'player:volume'
const MUTED_STORAGE_KEY = 'player:muted'
function readStoredVolume() {
  try {
    const raw = typeof localStorage !== 'undefined' && typeof localStorage?.getItem === 'function'
      ? localStorage.getItem(VOLUME_STORAGE_KEY)
      : null
    if (raw != null && raw !== '') {
      const n = Number(raw)
      if (Number.isFinite(n)) return Math.min(100, Math.max(0, Math.round(n)))
    }
  } catch {}
  return 100
}
function readStoredMuted() {
  try {
    return typeof localStorage !== 'undefined' && typeof localStorage?.getItem === 'function'
      ? localStorage.getItem(MUTED_STORAGE_KEY) === '1'
      : false
  } catch {
    return false
  }
}
const audioVolume = ref(readStoredVolume())
const audioMuted = ref(readStoredMuted())
const booted = ref(false)
const loadingSlow = ref(false)
const CRT_STORAGE_KEY = 'player:crt:arcade'
const crtEnabled = ref(false)
let slowTimer = null
let sramSyncTimer = null
let keymapHintTimer = null
let toastTimer = null
let rotateHintTimer = null
let metaAbort = null
let artifactAbort = null
let metaLoadSeq = 0
let exitConfirmOpen = false
let unregisterRouterGuard = null
let exiting = false
const CONTROL_PULSE_MS = 150
const activeControlPulses = new Map()
const guestControlLocks = new Map()

// Share card state
const showShareCard = ref(false)
const shareMode = ref('room')
const shareRoomCode = ref('')
const shareRoomName = ref('')
const shareHostUsername = ref('')
const shareHasPassword = ref(false)
const shareHasVacantP2 = ref(true)
const sharePreviewBlob = shallowRef(null)

// RoomPanel (`showRoom`) is intentionally excluded: it auto-opens on Netplay
// room welcome as a non-modal side panel and must never pause guest gamepads
// or mask host controller input (C1).
const versionMenuOpen = ref(false)
const blockingOverlayOpen = computed(() => Boolean(
  showInput.value || showControls.value || showSaves.value || versionMenuOpen.value || showShareCard.value,
))

const netplayEnabled = computed(() => (
  settings?.value?.netplayEnabled !== false && settings?.value?.netplayEnabled !== '0'
))

const rom = shallowRef(null)
const bios = shallowRef([])
const initialSram = shallowRef(null)
const biosReady = ref(false)
const isArcade = computed(() => romMeta.value?.platform === 'arcade')

const {
  activeRoomCode,
  roomCode,
  isRoomMode,
  creatingSoloRoom,
  roomClosed,
  unreadChatCount,
  signalConnected,
  signalMe,
  signalPeers,
  peerLatencies,
  signalChat,
  roomInfo,
  p2PeerId,
  p2SeatManaged,
  roomAllowPlay,
  isHostMode,
  isGuestMode,
  canGuestPlay,
  hasHostInRoom,
  guestCount,
  primaryRoomPingMs,
  hasTurnRelay,
  remoteStreamActive,
  remoteStreamPlaying,
  isMuted,
  controlsChannelOpen,
  connectionStatus,
  roomPasswordRequired,
  roomPasswordDraft,
  roomPasswordError,
  roomPasswordBusy,
  pingQualityClass,
  readRoomPassword,
  promptRoomPassword,
  setupRoom,
  leaveRoom,
  setHostClosingRoom,
  disposeRoom,
  resetForRomChange,
  handleJoinRoomMeta,
  submitDirectRoomPassword,
  startSoloCoopRoom,
  clearRemoteStream,
  disposeHostCaptureStream,
  queueGuestInvite,
  drainPendingGuestInvites,
  onVideoPlaying,
  unmuteRemote,
  setRemoteVideoMuted,
  guestButtonInterceptor,
  bindGuestKeyHandlers,
  releaseAllGuestHeldButtons,
  releaseHeldNetplayP2Buttons,
  consumePendingSoloShareHandoff,
  consumeInPlaceSoloHostPromotion,
  sendChat,
  assignP2,
  claimP2,
  releaseP2,
  sendControlPulse,
} = usePlayerRoom({
  route,
  router,
  playerInstanceId,
  authUser,
  isAuthed,
  romMeta,
  rom,
  biosReady,
  initialSram,
  booted,
  isArcade,
  portalRef,
  remoteVideoRef,
  audioVolume,
  mapping,
  player2KeyMap,
  retroarchConfig: computed(() => retroarchConfig.value),
  blockingOverlayOpen,
  fatalError,
  showRoom,
  displayName: computed(() => displayName.value),
  netplayEnabled,
  dispatchMappedKey,
  startMappedPulse,
  releaseMappedPulses,
  clearGuestControlLocks,
  flushProgressBeforeExit: (...args) => flushProgressBeforeExit(...args),
  openShareCard,
  showLocalToast: showToast,
  isUnmounted: () => instanceUnmounted,
})

const arcadeControlsEnabled = computed(() => {
  if (!isArcade.value) return false
  if (isGuestMode.value) return canGuestPlay.value && controlsChannelOpen.value
  return booted.value
})

watch(isArcade, (arcade) => {
  if (!arcade) {
    crtEnabled.value = false
    return
  }
  try {
    crtEnabled.value = typeof localStorage !== 'undefined'
      && typeof localStorage?.getItem === 'function'
      && localStorage.getItem(CRT_STORAGE_KEY) === '1'
  } catch {
    crtEnabled.value = false
  }
}, { immediate: true })

watch(romMeta, (meta) => {
  remoteStreamActive.value = !!meta && remoteStreamPlaying.value
})

function toggleCrt() {
  if (!isArcade.value) return
  crtEnabled.value = !crtEnabled.value
  try {
    if (typeof localStorage !== 'undefined' && typeof localStorage?.setItem === 'function') {
      localStorage.setItem(CRT_STORAGE_KEY, crtEnabled.value ? '1' : '0')
    }
  } catch {}
  refocusEmulatorCanvas()
}

function dispatchMappedKey(action, mappedKey) {
  if (!mappedKey) return
  const type = action === 'down' ? 'keydown' : 'keyup'
  for (const target of [window, document]) {
    try {
      target.dispatchEvent(new KeyboardEvent(type, keyboardEventInit(mappedKey)))
    } catch {}
  }
}

function releaseMappedPulse(pulseId) {
  const pulse = activeControlPulses.get(pulseId)
  if (!pulse) return
  activeControlPulses.delete(pulseId)
  if (pulse.timer) clearTimeout(pulse.timer)
  dispatchMappedKey('up', pulse.mappedKey)
}

function startMappedPulse(player, keyMap, button) {
  const pulseId = `${player}:${button}`
  if (activeControlPulses.has(pulseId)) return false
  const mappedKey = keyMap?.[button]
  if (!mappedKey) return false

  const pulse = { mappedKey, timer: null }
  activeControlPulses.set(pulseId, pulse)
  pulse.timer = setTimeout(() => releaseMappedPulse(pulseId), CONTROL_PULSE_MS)
  dispatchMappedKey('down', mappedKey)
  return true
}

function releaseMappedPulses(player = null) {
  for (const pulseId of [...activeControlPulses.keys()]) {
    if (!player || pulseId.startsWith(`${player}:`)) releaseMappedPulse(pulseId)
  }
}

function clearGuestControlLocks() {
  for (const timer of guestControlLocks.values()) clearTimeout(timer)
  guestControlLocks.clear()
}

function lockGuestControl(button) {
  if (guestControlLocks.has(button)) return false
  const timer = setTimeout(() => guestControlLocks.delete(button), CONTROL_PULSE_MS)
  guestControlLocks.set(button, timer)
  return true
}

function pressArcadeControl(button) {
  if (!arcadeControlsEnabled.value) return
  if (isGuestMode.value) {
    if (!lockGuestControl(button)) return
    sendControlPulse(button)
    refocusEmulatorCanvas()
    return
  }
  startMappedPulse('p1', player1KeyMap.value, button)
  refocusEmulatorCanvas()
}

function pressLocalPlayerArcadeControl({ player, button }) {
  if (!arcadeControlsEnabled.value || isRoomMode.value) return
  const keyMap = localPlayerKeyMaps.value?.[player]
  if (keyMap?.[button]) {
    startMappedPulse(`p${player}`, keyMap, button)
  } else {
    portalRef.value?.pressButton?.(button, player, CONTROL_PULSE_MS)
  }
  refocusEmulatorCanvas()
}

const siblings = ref([])        // all versions in the family (parent + children)

const artifactGeneration = createArtifactGenerationGuard()
const canUseSaves = computed(() => (
  isRoomMode.value ? Boolean(isHostMode.value && isAuthed?.value) : !isGuestMode.value
))
const emulatorPaused = computed(() => Boolean(portalRef.value?.isPaused))
const emulatorFastForward = computed(() => Boolean(portalRef.value?.isFastForward))
const effectiveMuted = computed(() => (isGuestMode.value ? isMuted.value : audioMuted.value))
const playerStatus = computed(() => {
  if (fatalError.value || roomClosed.value) return 'error'
  if (isRoomMode.value && roomPasswordRequired.value) return 'password'
  if (isRoomMode.value && !isHostMode.value) {
    if (remoteStreamActive.value) return 'playing'
    return signalMe.value && !hasHostInRoom.value ? 'waiting' : 'loading'
  }
  if (!booted.value) return 'loading'
  return emulatorPaused.value ? 'paused' : 'playing'
})

const playerSaves = usePlayerSaves({
  romMeta,
  authUser,
  isAuthed,
  isRoomMode,
  isGuestMode,
  canUseSaves,
  booted,
  applyingInput,
  portalRef,
  showSaves,
  settings,
  refocusEmulatorCanvas,
  showInlineToast: showToast,
})
const {
  saveManager,
  busySaveSlot,
  resumePrompt,
  syncDirtySram,
  captureCurrentStateBundle,
  dismissResumePrompt,
  checkResumePromptOnBoot,
  onResumeLastProgress,
  offerLegacySaveImport,
  onSaveToSlot,
  onLoadFromSlot,
  onQuickLoad,
  onDeleteSlot,
  onExportSlot,
  onImportSlotFile,
  onResolveConflict,
  onSyncPendingSlots,
  onAcceptSramOverwrite,
  onRejectSramOverwrite,
  onExportOtherSave,
  onDeleteOtherSave,
  flushProgressBeforeExit,
  onVisibilityHidden: onSavesVisibilityHidden,
  onPageHide: onSavesPageHide,
  resetForRomChange: resetSavesForRomChange,
} = playerSaves
const emulatorReady = computed(() => (
  !!rom.value
  && biosReady.value
  && !authLoading.value
  && !fatalError.value
  && !roomPasswordRequired.value
  && (!isRoomMode.value || isHostMode.value)
))

function freezeBootMappings() {
  const players = mapping.value?.players
  player1KeyMap.value = { ...(players?.[1]?.keyboard || mapping.value?.keyboard || {}) }
  player2KeyMap.value = buildPlayer2KeyMap(player1KeyMap.value)
  localPlayerKeyMaps.value = resolveEffectiveLocalPlayerKeyMaps(
    players || { 1: { keyboard: player1KeyMap.value } },
  )
  appliedInputSnapshot.value = JSON.stringify(mapping.value || {})
}

watch(emulatorReady, (ready, wasReady) => {
  if (ready) {
    booted.value = false
    freezeBootMappings()
  } else if (wasReady) {
    booted.value = false
    releaseHeldNetplayP2Buttons()
    releaseMappedPulses()
  }
}, { flush: 'sync' })

async function resolveRuntimeArtifacts() {
  const generation = artifactGeneration.begin()
  try { artifactAbort?.abort() } catch {}
  artifactAbort = typeof AbortController === 'function' ? new AbortController() : null
  const build = romMeta.value?.activeBuild
  if (!build) {
    rom.value = null
    bios.value = []
    initialSram.value = null
    biosReady.value = false
    return
  }
  loadingProgress.reset()
  loadingProgress.setStage('rom')
  try {
    const [runtime, loadedSram] = await Promise.all([
      resolveBuildArtifacts(build, undefined, {
        signal: artifactAbort?.signal,
        onProgress: (info) => {
          if (artifactGeneration.isCurrent(generation)) {
            loadingProgress.reportProgress(info)
          }
        },
      }),
      isGuestMode.value ? Promise.resolve(null) : saveManager.loadSram().catch(() => null),
    ])
    if (!artifactGeneration.isCurrent(generation)) return
    rom.value = runtime.rom.length === 1 ? runtime.rom[0] : runtime.rom
    bios.value = runtime.bios
    initialSram.value = loadedSram
    loadingProgress.setStage('boot')
    biosReady.value = true
  } catch (err) {
    if (!artifactGeneration.isCurrent(generation) || err?.aborted) return
    console.error('[player] resolveRuntimeArtifacts failed', err)
    setFatalErrorFrom(err)
    biosReady.value = false
  }
}

// Guest spectators receive the game via WebRTC from the host and never need
// the ROM file locally — in room mode we defer the ROM fetch until the
// `welcome` frame confirms we're the host (signalMe arrives). This also keeps
// anonymous spectators from hitting the auth-gated build file endpoint.
// A reconnect assigns a fresh peerId to signalMe but does not change the
// room role. Only a ROM change or an actual host/guest role change should
// invalidate the emulator runtime.
watch([romMeta, () => signalMe.value?.isHost], ([nextMeta, nextIsHost], [prevMeta, prevIsHost] = []) => {
  if (
    consumeInPlaceSoloHostPromotion()
    && nextMeta === prevMeta
    && nextIsHost === true
    && rom.value
    && biosReady.value
  ) {
    return
  }
  artifactGeneration.invalidate()
  rom.value = null
  bios.value = []
  biosReady.value = false
  if (isRoomMode.value) {
    if (!signalMe.value) return
    if (!signalMe.value.isHost) return
  }
  resolveRuntimeArtifacts()
})
const platformInfo = computed(() => getPlatformInfo(romMeta.value))

// Human-readable loading hint — arcade takes much longer than NES/GBA
// because FBNeo ships a ~2 MB core plus up to 5 MB of BIOS files.
const loadingSub = computed(() => {
  if (loadingProgress.percent.value !== null || loadingProgress.detailText.value) {
    return loadingProgress.stageLabel.value
  }
  const p = romMeta.value?.platform
  if (!p) return '正在获取游戏信息…'
  if (p === 'arcade') return '街机模拟器首次加载较慢（10-30 秒），请耐心等待'
  if (p === 'psx') return '模拟器较大，首次加载约需 10 秒'
  return loadingProgress.stageLabel.value || '正在加载游戏与模拟器…'
})

function setFatalErrorFrom(err) {
  const formatted = formatPlayerError(err, { isRoomMode: isRoomMode.value })
  fatalError.value = formatted.message
  fatalErrorNeedsLogin.value = formatted.needsLogin
  fatalErrorCanRetry.value = formatted.canRetry
}

function clearFatalError() {
  fatalError.value = null
  fatalErrorNeedsLogin.value = false
  fatalErrorCanRetry.value = true
}

function onEmulatorProgress(info) {
  loadingProgress.reportProgress(info)
}

function onEmulatorError(err) {
  console.error('[player] emulator error', err)
  setFatalErrorFrom(err)
}

function restartSlowTimer() {
  if (slowTimer) { clearTimeout(slowTimer); slowTimer = null }
  loadingSlow.value = false
  slowTimer = setTimeout(() => { if (!booted.value && !fatalError.value) loadingSlow.value = true }, 30000)
}

function retryLoad() {
  clearFatalError()
  loadingProgress.reset()
  restartSlowTimer()
  if (romMeta.value?.activeBuild && !isRoomMode.value) {
    resolveRuntimeArtifacts()
  } else {
    loadMeta()
  }
}

function goToLogin() {
  const redirect = route?.fullPath || route?.path || `/play/${props.id}`
  router.push({ path: '/auth', query: { redirect, reason: 'play' } })
}

function dismissKeymapHint({ markSeen = false } = {}) {
  if (markSeen) {
    const plat = romMeta.value?.platform || 'arcade'
    safeSetItem('local', `player:keymap-hint-seen:${plat}`, '1')
  }
  showKeymapHint.value = false
  keymapHintManual.value = false
  if (keymapHintTimer) {
    clearTimeout(keymapHintTimer)
    keymapHintTimer = null
  }
}

function scheduleKeymapHint(durationMs = null, { manual = false } = {}) {
  dismissKeymapHint()
  keymapHintManual.value = manual
  showKeymapHint.value = true
  if (typeof durationMs === 'number' && durationMs > 0) {
    keymapHintTimer = setTimeout(() => {
      showKeymapHint.value = false
      keymapHintManual.value = false
      keymapHintTimer = null
    }, durationMs)
  }
}

function maybeShowFirstTimeKeymapHint() {
  if (typeof window === 'undefined' || window.innerWidth < 768) return
  if (typeof window.matchMedia === 'function' && window.matchMedia('(pointer: coarse) and (hover: none)').matches) {
    return
  }
  const plat = romMeta.value?.platform || 'arcade'
  const seenKey = `player:keymap-hint-seen:${plat}`
  if (safeGetItem('local', seenKey) === '1') return
  // Stay visible until user explicitly dismisses it so new players never miss controls.
  scheduleKeymapHint(null, { manual: false })
}

function onBooted() {
  booted.value = true
  loadingSlow.value = false
  if (slowTimer) { clearTimeout(slowTimer); slowTimer = null }
  if (romMeta.value?.id) recordRecentPlay(romMeta.value.id)
  maybeShowFirstTimeKeymapHint()
  checkResumePromptOnBoot()
  drainPendingGuestInvites()
}

const localizedRom = computed(() => {
  const meta = romMeta.value
  if (!meta) return null
  const metadata = meta.metadata && typeof meta.metadata === 'object' ? meta.metadata : {}
  return {
    ...metadata,
    ...meta,
    coreName: meta.coreName || metadata.coreName || meta.activeBuild?.core?.name,
    setName: meta.setName || metadata.setName || meta.setNameNormalized,
    setNameNormalized: meta.setNameNormalized || metadata.setNameNormalized || meta.setName,
    title: meta.title || metadata.title,
    originalTitle: meta.originalTitle || metadata.originalTitle,
  }
})
const localizedTitle = computed(() => localizedRom.value ? getArcadeTitle(localizedRom.value) : null)
const displayName = computed(() => {
  const fromBackend = romMeta.value?.localizedTitle?.zh
  if (typeof fromBackend === 'string' && fromBackend.trim()) return fromBackend.trim()
  if (localizedTitle.value?.titleZh) return localizedTitle.value.titleZh
  if (isRoomMode.value && roomPasswordRequired.value) {
    return roomCode.value ? `房间 ${roomCode.value}` : '需要密码'
  }
  if (fatalError.value) {
    return roomClosed.value ? '房间已关闭' : '无法加载'
  }
  return isGuestMode.value ? '连接中…' : '加载中…'
})
const displayNameEn = computed(() => {
  const fromBackend = romMeta.value?.localizedTitle?.en
  if (typeof fromBackend === 'string' && fromBackend.trim()) {
    return fromBackend.trim() !== displayName.value ? fromBackend.trim() : ''
  }
  return localizedTitle.value?.showEnglish ? localizedTitle.value.titleEn : ''
})
const shareRomId = computed(() => romMeta.value?.id ?? (Number(props.id) || null))
const shareGameTitle = computed(() => displayName.value || romMeta.value?.title || '')
const shareGameTitleEn = computed(() => displayNameEn.value || '')
const sharePlatform = computed(() => romMeta.value?.platform || 'arcade')
const shareThumbnailUrl = computed(() => (
  hasVersionedThumbnail(romMeta.value?.thumbnailUrl) ? romMeta.value.thumbnailUrl : ''
))

function openShareCard(opts = {}) {
  shareMode.value = opts.mode || (isRoomMode.value ? 'room' : 'rom')
  shareRoomCode.value = opts.roomCode ?? (roomCode.value || '')
  shareRoomName.value = opts.roomName ?? (roomInfo.value?.name || displayName.value || '')
  shareHostUsername.value = opts.hostUsername ?? (authUser?.value?.username || '')
  shareHasPassword.value = Boolean(opts.hasPassword ?? roomInfo.value?.hasPassword)
  shareHasVacantP2.value = opts.hasVacantP2 ?? Boolean(roomAllowPlay.value && !p2PeerId.value)
  sharePreviewBlob.value = opts.previewBlob ?? null
  showShareCard.value = true
}

function onCloseShareCard() {
  showShareCard.value = false
  refocusEmulatorCanvas()
}

async function onOpenRoomShareCard() {
  let liveBlob = null
  if (isHostMode.value && booted.value) {
    liveBlob = await Promise.resolve(portalRef.value?.captureCoverBlob?.()).catch(() => null)
  }
  const hostPeer = Object.values(signalPeers).find((p) => p?.isHost)
  const hostUsername = isHostMode.value
    ? (authUser?.value?.username || hostPeer?.username || '')
    : (roomInfo.value?.hostUsername || hostPeer?.username || '')
  openShareCard({
    mode: isRoomMode.value ? 'room' : 'rom',
    roomCode: roomCode.value || '',
    roomName:
      roomInfo.value?.name ||
      (hostUsername ? `${hostUsername} 的 ${displayName.value}` : displayName.value),
    hostUsername,
    hasPassword: Boolean(roomInfo.value?.hasPassword || readRoomPassword(roomCode.value)),
    hasVacantP2: Boolean(roomAllowPlay.value && !p2PeerId.value),
    previewBlob: liveBlob,
  })
}

watch(authLoading, (loading) => {
  // A direct /play URL can mount Player before /api/auth/me resolves. Wait for
  // useInputMapping's user-specific localStorage refresh before freezing P2.
  if (!loading && !booted.value) {
    freezeBootMappings()
  }
}, { flush: 'sync' })
// Merge P2 bindings when hosting netplay so guest input maps cleanly without
// letting a local gamepad hijack the remote guest's Player 2 slot.
const retroarchConfig = computed(() => {
  const base = inputCfg.value || {}
  if (isRoomMode.value && signalMe.value?.isHost) {
    return {
      ...base,
      ...buildPlayer2RetroarchConfig(player2KeyMap.value),
      input_player2_joypad_index: UNASSIGNED_JOYPAD_INDEX,
    }
  }
  return base
})

// -- Load ROM meta --
async function loadMeta() {
  const id = Number(props.id)
  const seq = ++metaLoadSeq
  try { metaAbort?.abort() } catch {}
  metaAbort = typeof AbortController === 'function' ? new AbortController() : null
  const signalOpt = metaAbort?.signal ? { signal: metaAbort.signal } : undefined
  try {
    if (isRoomMode.value) {
      const found = await handleJoinRoomMeta()
      if (seq !== metaLoadSeq || instanceUnmounted) return false
      romMeta.value = found
      siblings.value = [found]
      return true
    }

    if (!Number.isInteger(id) || id <= 0) {
      fatalError.value = '未找到该游戏或你无权访问'
      fatalErrorNeedsLogin.value = false
      fatalErrorCanRetry.value = false
      return
    }

    const found = await api.romDetail(id, signalOpt)
    if (seq !== metaLoadSeq || instanceUnmounted) return
    if (!found) {
      fatalError.value = '未找到该游戏或你无权访问'
      fatalErrorNeedsLogin.value = false
      fatalErrorCanRetry.value = false
      return false
    }
    romMeta.value = found
    offerLegacySaveImport()
    // Load sibling versions for the top-bar switcher. Runtime dependencies are
    // already fixed by the active build returned above.
    try {
      const seedId = found.parentRomId || found.id
      const { versions } = await api.romVersions(seedId, signalOpt)
      if (seq !== metaLoadSeq || instanceUnmounted) return
      siblings.value = versions || []
    } catch {
      if (seq !== metaLoadSeq || instanceUnmounted) return
      siblings.value = [found]
    }
    return true
  } catch (err) {
    if (seq !== metaLoadSeq || instanceUnmounted || err?.aborted) return false
    if (
      isRoomMode.value
      && (
        err?.code === 'room_password_required'
        || err?.code === 'bad_room_password'
        || err?.data?.needsPassword
        || (err?.status === 401 && err?.code !== 'guest_play_disabled')
      )
    ) {
      const hadPw = Boolean(readRoomPassword(roomCode.value))
      promptRoomPassword(hadPw ? formatRoomApiError(err, '房间密码不正确') : '')
      return false
    }
    console.error('[player] loadMeta failed', err)
    if (isRoomMode.value) {
      fatalError.value = formatRoomApiError(err)
      fatalErrorNeedsLogin.value = err?.code === 'guest_play_disabled'
      fatalErrorCanRetry.value = !['room_not_found', 'room_closed', 'guest_play_disabled', 'netplay_disabled'].includes(err?.code)
    } else {
      setFatalErrorFrom(err)
    }
    return false
  }
}

function onSubmitDirectRoomPassword() {
  return submitDirectRoomPassword((found) => {
    romMeta.value = found
    siblings.value = [found]
  })
}

const currentVersionLabel = computed(() => {
  if (!romMeta.value) return ''
  if (!romMeta.value.parentRomId) return '原版'
  return romMeta.value.versionLabel || '变体'
})

async function switchVersion(v) {
  versionMenuOpen.value = false
  if (isRoomMode.value) return
  if (!v || v.id === romMeta.value?.id) return
  exiting = true
  await flushProgressBeforeExit()
  router.push(`/play/${v.id}`)
}

// -- Save states (delegated to usePlayerSaves composable) --

function refocusEmulatorCanvas() {
  // The click that opens a dialog also bubbles to the page background; keys must not reach the game.
  if (activeDialog.value || showInput.value || showShareCard.value) return
  const overlayStillOpen = Boolean(
    showControls.value || showSaves.value || versionMenuOpen.value,
  )
  if (
    overlayStillOpen &&
    typeof document !== 'undefined' &&
    document.documentElement?.dataset?.gamepadNav === '1'
  ) {
    return
  }
  const active = typeof document !== 'undefined' ? document.activeElement : null
  if (active && !isEditableEventTarget(active)) {
    try { active.blur?.() } catch {}
  }
  try { portalRef.value?.canvas?.focus?.({ preventScroll: true }) } catch {}
}

function onBackgroundClick() {
  showControls.value = false
  showSaves.value = false
  versionMenuOpen.value = false
  refocusEmulatorCanvas()
}

function toggleSaveDrawer() {
  showControls.value = false
  playerSaves.toggleSaveDrawer()
}

function toggleControlsMenu() {
  showControls.value = !showControls.value
  if (showControls.value) showSaves.value = false
  else refocusEmulatorCanvas()
}

function openInputSettings() {
  showControls.value = false
  showSaves.value = false
  showInput.value = true
}

const canSetCover = computed(() => Boolean(
  isAuthed?.value &&
  booted.value &&
  !isGuestMode.value &&
  romMeta.value?.id &&
  (
    authUser?.value?.role === 'admin' ||
    (authUser?.value?.id != null && romMeta.value?.userId === authUser.value.id)
  ),
))

function openKeymapHintFromMenu() {
  showControls.value = false
  scheduleKeymapHint(null, { manual: true })
  refocusEmulatorCanvas()
}

async function onSetCurrentFrameAsCover() {
  if (!canSetCover.value || settingCover.value || !romMeta.value?.id) return
  settingCover.value = true
  try {
    let coverBlob = await portalRef.value?.captureCoverBlob?.()
    if (!coverBlob) {
      const bundle = await captureCurrentStateBundle()
      coverBlob = bundle?.thumbnail ?? null
    }
    if (!coverBlob) {
      showToast('截取当前画面失败')
      return
    }
    const updated = await api.romUploadThumbnail(romMeta.value.id, coverBlob)
    if (updated && romMeta.value?.id === updated.id) {
      romMeta.value = { ...romMeta.value, thumbnailUrl: updated.thumbnailUrl, thumbnailMatchKind: updated.thumbnailMatchKind }
    }
    showControls.value = false
    showToast('已将当前画面设为游戏封面')
  } catch (err) {
    showToast(err?.message || '设置封面失败')
  } finally {
    settingCover.value = false
    refocusEmulatorCanvas()
  }
}

function onTogglePause() {
  if (isGuestMode.value || !booted.value || applyingInput.value) return
  portalRef.value?.togglePause?.()
  showToast(portalRef.value?.isPaused ? '已暂停' : '继续游戏')
  refocusEmulatorCanvas()
}

function onToggleMute() {
  if (isGuestMode.value) {
    const v = remoteVideoRef.value
    if (!v) return
    if (isMuted.value) {
      unmuteRemote()
    } else {
      setRemoteVideoMuted(true)
    }
    refocusEmulatorCanvas()
    return
  }
  audioMuted.value = !audioMuted.value
  try { localStorage?.setItem?.(MUTED_STORAGE_KEY, audioMuted.value ? '1' : '0') } catch {}
  showToast(audioMuted.value ? '已静音' : '已取消静音')
  refocusEmulatorCanvas()
}

function onUpdateVolume(nextVal) {
  const clamped = Math.min(100, Math.max(0, Math.round(Number(nextVal) || 0)))
  audioVolume.value = clamped
  try { localStorage?.setItem?.(VOLUME_STORAGE_KEY, String(clamped)) } catch {}
  if (remoteVideoRef.value) {
    remoteVideoRef.value.volume = clamped / 100
  }
  if (clamped > 0 && audioMuted.value && !isGuestMode.value) {
    audioMuted.value = false
    try { localStorage?.setItem?.(MUTED_STORAGE_KEY, '0') } catch {}
  }
}

function onToggleFastForward() {
  if (isRoomMode.value || isGuestMode.value || !booted.value || applyingInput.value) return
  portalRef.value?.toggleFastForward?.()
  showToast(portalRef.value?.isFastForward ? '倍速快进已开启' : '已恢复原速')
  refocusEmulatorCanvas()
}

function onResetGame() {
  if (isGuestMode.value || !booted.value || applyingInput.value) return
  showControls.value = false
  portalRef.value?.restart?.()
  showToast('游戏已重置')
  refocusEmulatorCanvas()
}

async function onHotApplyInput() {
  showInput.value = false
  if (!booted.value || isGuestMode.value || applyingInput.value) return
  applyingInput.value = true
  releaseHeldNetplayP2Buttons()
  releaseMappedPulses()
  showToast('正在应用新键位…')
  try {
    const sramBytes = portalRef.value?.extractSram?.()
    if (sramBytes) {
      await saveManager.syncSramIfChanged(sramBytes).catch(() => {})
      initialSram.value = new Blob([sramBytes], { type: 'application/octet-stream' })
    }
    const stateSnapshot = await portalRef.value?.saveState?.().catch(() => null)
    freezeBootMappings()
    if (typeof portalRef.value?.reboot === 'function') {
      await portalRef.value.reboot({
        retroarchConfig: retroarchConfig.value,
        sram: initialSram.value,
        state: stateSnapshot,
      })
    }
    if (isHostMode.value) {
      disposeHostCaptureStream()
      for (const p of Object.values(signalPeers)) {
        if (!p.isHost && p.id !== signalMe.value?.peerId) queueGuestInvite(p.id)
      }
      drainPendingGuestInvites()
    }
    showToast('新键位已立即生效')
  } catch (err) {
    console.warn('[input] hot apply failed', err)
    if (!portalRef.value?.canvas) booted.value = false
    showToast('热重载键位失败，重新进入游戏后生效')
  } finally {
    applyingInput.value = false
    refocusEmulatorCanvas()
  }
}

// -- Navigation / misc --
function notifyError(msg) {
  toast.error(msg)
  const inFullscreen = typeof document !== 'undefined'
    && Boolean(document.fullscreenElement || document.webkitFullscreenElement)
  if (inFullscreen) showToast(msg)
}

function shouldPromptHostRoomExit() {
  return Boolean(
    isRoomMode.value
    && isHostMode.value
    && !roomClosed.value
    && !fatalError.value
    && !roomPasswordRequired.value
  )
}

async function leaveAndExit({ navigate = true, sendLeave = true } = {}) {
  if (exiting) return false
  exiting = true
  try {
    await flushProgressBeforeExit()
  } finally {
    if (isRoomMode.value) {
      leaveRoom({ sendLeave })
      if (navigate) router.push('/rooms')
    } else if (navigate) {
      router.push('/')
    }
  }
  return true
}

async function promptHostRoomExit({ navigate = true } = {}) {
  if (exitConfirmOpen || exiting) return false
  exitConfirmOpen = true
  try {
    const others = guestCount.value
    const message = others > 0
      ? `房间里还有 ${others} 位朋友，离开会影响他们的游玩。\n暂时离开：保留房间，超过 10 分钟会自动关闭，回来可从联机大厅「我当房主的房间」继续。\n关闭房间：立即结束房间，所有朋友都会被请出。`
      : '暂时离开：保留房间，超过 10 分钟会自动关闭，回来可从联机大厅「我当房主的房间」继续。\n关闭房间：立即结束房间。'
    const action = await dialog.confirm({
      title: '离开房间',
      message,
      confirmText: '暂时离开',
      confirmValue: 'leave',
      secondaryText: '关闭房间',
      secondaryValue: 'close',
      secondaryDanger: true,
      cancelText: '取消',
      cancelValue: 'cancel',
      defaultFocus: 'cancel',
    })
    if (instanceUnmounted) return false
    if (action === 'leave') {
      return await leaveAndExit({ navigate, sendLeave: true })
    }
    if (action === 'close') {
      if (roomClosed.value) {
        return await leaveAndExit({ navigate, sendLeave: false })
      }
      const code = roomCode.value
      await flushProgressBeforeExit()
      if (instanceUnmounted) return false
      setHostClosingRoom(true)
      try {
        await api.roomClose(code)
      } catch (err) {
        setHostClosingRoom(false)
        notifyError(formatRoomApiError(err, '关闭房间失败，请稍后重试'))
        refocusEmulatorCanvas()
        return false
      }
      exiting = true
      leaveRoom({ sendLeave: false })
      if (navigate) router.push('/rooms')
      return true
    }
    refocusEmulatorCanvas()
    return false
  } finally {
    exitConfirmOpen = false
  }
}

async function goBack() {
  if (exiting || exitConfirmOpen) return
  if (shouldPromptHostRoomExit()) {
    await promptHostRoomExit({ navigate: true })
    return
  }
  await leaveAndExit({ navigate: true, sendLeave: true })
}
async function onFullscreen() {
  const fullscreenElement = document.fullscreenElement || document.webkitFullscreenElement
  if (fullscreenElement) {
    if (document.exitFullscreen) await document.exitFullscreen()
    else if (document.webkitExitFullscreen) document.webkitExitFullscreen()
    return
  }

  const player = playerRef.value
  if (player?.requestFullscreen) await player.requestFullscreen()
  else if (player?.webkitRequestFullscreen) player.webkitRequestFullscreen()
}
function showToast(text) {
  toastText.value = text
  if (toastTimer) clearTimeout(toastTimer)
  toastTimer = setTimeout(() => {
    toastText.value = ''
    toastTimer = null
  }, 2200)
}

function isEmulatorCanvasFocused() {
  const active = typeof document !== 'undefined' ? document.activeElement : null
  const canvasEl = portalRef.value?.canvas
  return Boolean(canvasEl && active === canvasEl)
}

async function confirmExitGame() {
  if (exitConfirmOpen || exiting) return
  if (shouldPromptHostRoomExit()) {
    await promptHostRoomExit({ navigate: true })
    return
  }
  exitConfirmOpen = true
  try {
    const ok = await dialog.confirm({
      title: isRoomMode.value ? '离开房间' : '退出游戏',
      message: isRoomMode.value
        ? '确定要离开当前联机房间返回联机大厅吗？'
        : '确定要退出当前游戏返回列表吗？未手动保存的进度可能会丢失。',
      confirmText: isRoomMode.value ? '离开房间' : '退出游戏',
      cancelText: '继续游玩',
    })
    if (ok) await leaveAndExit({ navigate: true, sendLeave: true })
    else refocusEmulatorCanvas()
  } finally {
    exitConfirmOpen = false
  }
}

function onKeyDown(e) {
  if (exitConfirmOpen) return
  if (isEditableEventTarget(e.target)) {
    if (e.key === 'Escape') e.target.blur?.()
    return
  }
  if (e.key === 'Escape') {
    if (showInput.value || exitConfirmOpen) return
    if (showShareCard.value) {
      e.preventDefault()
      showShareCard.value = false
      refocusEmulatorCanvas()
      return
    }
    if (versionMenuOpen.value) {
      e.preventDefault()
      versionMenuOpen.value = false
      refocusEmulatorCanvas()
      return
    }
    if (showControls.value) {
      e.preventDefault()
      showControls.value = false
      refocusEmulatorCanvas()
      return
    }
    if (showSaves.value) {
      e.preventDefault()
      showSaves.value = false
      refocusEmulatorCanvas()
      return
    }
    if (showKeymapHint.value) {
      e.preventDefault()
      dismissKeymapHint({ markSeen: true })
      refocusEmulatorCanvas()
      return
    }
    if (showRoom.value) {
      e.preventDefault()
      showRoom.value = false
      refocusEmulatorCanvas()
      return
    }
    const fullscreenEl = document.fullscreenElement || document.webkitFullscreenElement
    if (!fullscreenEl) {
      e.preventDefault()
      confirmExitGame()
    }
    return
  }

  const soloExtraKeyboards = isRoomMode.value
    ? []
    : [
        localPlayerKeyMaps.value?.[2],
        localPlayerKeyMaps.value?.[3],
        localPlayerKeyMaps.value?.[4],
      ]

  const hk = resolvePlayerHotkey(e, {
    inputModalOpen: Boolean(
      showInput.value || showShareCard.value || showSaves.value || showControls.value || versionMenuOpen.value,
    ),
    canvasFocused: isEmulatorCanvasFocused(),
    isRoomMode: isRoomMode.value,
    isGuestMode: Boolean(isGuestMode.value),
    canSave: canUseSaves.value,
    player1Keyboard: player1KeyMap.value,
    extraKeyboards: soloExtraKeyboards,
  })
  if (!hk) return
  if (hk.preventDefault) e.preventDefault()

  if (hk.action === 'quick-save') onSaveToSlot(saveManager.activeManualSlot.value, { confirmOverwrite: false })
  else if (hk.action === 'quick-load') onQuickLoad()
  else if (hk.action === 'toggle-save-drawer') toggleSaveDrawer()
  else if (hk.action === 'toggle-mute') onToggleMute()
  else if (hk.action === 'toggle-pause') onTogglePause()
  else if (hk.action === 'fast-forward-on') portalRef.value?.setFastForward?.(true)
}

function onKeyUp(e) {
  const soloExtraKeyboards = isRoomMode.value
    ? []
    : [
        localPlayerKeyMaps.value?.[2],
        localPlayerKeyMaps.value?.[3],
        localPlayerKeyMaps.value?.[4],
      ]
  const hk = resolvePlayerHotkey(e, {
    inputModalOpen: Boolean(
      showInput.value || showShareCard.value || showSaves.value || showControls.value || versionMenuOpen.value,
    ),
    canvasFocused: isEmulatorCanvasFocused(),
    isRoomMode: isRoomMode.value,
    isGuestMode: Boolean(isGuestMode.value),
    canSave: canUseSaves.value,
    player1Keyboard: player1KeyMap.value,
    extraKeyboards: soloExtraKeyboards,
  })
  if (!hk) return
  if (hk.preventDefault) e.preventDefault()
  if (hk.action === 'fast-forward-off') portalRef.value?.setFastForward?.(false)
}

function onVisibilityChange() {
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
    portalRef.value?.setFastForward?.(false)
    releaseAllGuestHeldButtons()
    onSavesVisibilityHidden()
  }
}

function onWindowBlur() {
  portalRef.value?.setFastForward?.(false)
  releaseAllGuestHeldButtons()
}

function onPageHide() {
  releaseAllGuestHeldButtons()
  onSavesPageHide()
}

let lastRecordedGuestRecentRomId = null
watch(
  [() => romMeta.value?.id, remoteStreamPlaying, () => Boolean(authLoading?.value)],
  ([romId, playing, loadingAuth]) => {
    if (!playing || loadingAuth || !romId) return
    if (lastRecordedGuestRecentRomId === romId) return
    lastRecordedGuestRecentRomId = romId
    recordRecentPlay(romId)
  },
)

watch(() => signalMe.value?.isHost, (isHost, wasHost) => {
  if (isHost && !wasHost) {
    freezeBootMappings()
  }
}, { flush: 'sync' })

watch(
  blockingOverlayOpen,
  (open) => {
    setNativeGamepadMask(gamepadOverlayMaskToken, open)
  },
  { immediate: true },
)

const gamepadMode = computed(() => {
  if (blockingOverlayOpen.value) return 'paused'
  return isGuestMode.value ? 'guest' : 'native'
})

function onGamepadMenuChord() {
  if (showInput.value) {
    showInput.value = false
    refocusEmulatorCanvas()
    return
  }
  if (versionMenuOpen.value) {
    versionMenuOpen.value = false
    refocusEmulatorCanvas()
    return
  }
  if (showSaves.value) {
    showSaves.value = false
    refocusEmulatorCanvas()
    return
  }
  toggleControlsMenu()
}

useGamepads({
  mode: gamepadMode,
  guestPadIndex: computed(() => mapping.value?.players?.[1]?.padIndex ?? null),
  onButton: guestButtonInterceptor,
  onMenuToggle: onGamepadMenuChord,
})

watch(() => props.id, (now, prev) => {
  if (!prev || now === prev) return
  onSavesPageHide()
  resetSavesForRomChange()
  lastRecordedGuestRecentRomId = null
  resetForRomChange()
  freezeBootMappings()
  clearFatalError()
  loadingProgress.reset()
  restartSlowTimer()
  showSaves.value = false
  showControls.value = false
  versionMenuOpen.value = false
  dismissKeymapHint()
  exiting = false
  romMeta.value = null
  siblings.value = []
  booted.value = false
  loadMeta()
})

let vpadObserver = null

function syncToastBottomOffset() {
  if (typeof document === 'undefined' || !document.documentElement?.style) return
  const vpadEl = playerRef.value?.querySelector?.('.vpad')
  const vpadH = vpadEl ? Math.round(vpadEl.getBoundingClientRect().height || 0) : 0
  if (vpadH > 0) {
    document.documentElement.style.setProperty('--pa-toast-bottom', `${vpadH + 12}px`)
    document.documentElement.style.setProperty('--vpad-h', `${vpadH}px`)
  } else {
    const keymapOffset = showKeymapHint.value ? 102 : 28
    document.documentElement.style.setProperty('--pa-toast-bottom', `${keymapOffset}px`)
    document.documentElement.style.setProperty('--vpad-h', '0px')
  }
}

watch(
  [() => Boolean(rom.value), isGuestMode, canGuestPlay, booted, showKeymapHint],
  () => { nextTick(syncToastBottomOffset) },
)

onMounted(() => {
  exiting = false
  syncToastBottomOffset()
  if (typeof window !== 'undefined') {
    window.addEventListener('resize', syncToastBottomOffset)
    if (typeof ResizeObserver === 'function' && playerRef.value) {
      vpadObserver = new ResizeObserver(syncToastBottomOffset)
      vpadObserver.observe(playerRef.value)
    }
  }
  if (window.innerWidth < 768 && window.innerHeight > window.innerWidth) {
    showRotateHint.value = true
    rotateHintTimer = setTimeout(() => {
      showRotateHint.value = false
      rotateHintTimer = null
    }, 3500)
  }
  if (typeof router?.beforeEach === 'function') {
    unregisterRouterGuard = router.beforeEach(async (to, from) => {
      if (exiting) return true
      const leavingPlay = Boolean(
        from?.path?.startsWith('/play/')
        && (
          to?.path !== from?.path
          || (Boolean(from?.query?.room) && to?.query?.room !== from?.query?.room)
        )
      )
      if (!leavingPlay) return true
      if (shouldPromptHostRoomExit()) {
        return await promptHostRoomExit({ navigate: false })
      }
      await flushProgressBeforeExit()
      return true
    })
  }
  document.addEventListener('keydown', onKeyDown, true)
  document.addEventListener('keyup', onKeyUp, true)
  document.addEventListener('visibilitychange', onVisibilityChange)
  window.addEventListener('blur', onWindowBlur)
  window.addEventListener('pagehide', onPageHide)
  sramSyncTimer = setInterval(() => {
    if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return
    syncDirtySram().catch(() => {})
  }, 30_000)
  const metaPromise = loadMeta()
  // If the emulator still hasn't booted after 30 s, surface a "long load" hint
  // so the user knows they can retry instead of staring at a spinner.
  restartSlowTimer()
  if (isRoomMode.value) {
    const handoff = consumePendingSoloShareHandoff()
    if (handoff) {
      openShareCard({
        mode: 'room',
        roomCode: handoff.code,
        roomName: handoff.roomName,
        hostUsername: handoff.hostUsername,
        hasPassword: handoff.hasPassword,
        hasVacantP2: handoff.hasVacantP2,
        previewBlob: handoff.previewBlob,
      })
    }
    metaPromise.then((ok) => {
      if (ok && !instanceUnmounted && isRoomMode.value && !roomPasswordRequired.value && !fatalError.value) {
        setupRoom()
        bindGuestKeyHandlers()
      }
    })
  }
})

onBeforeUnmount(() => {
  instanceUnmounted = true
  setNativeGamepadMask(gamepadOverlayMaskToken, false)
  onPageHide()
  try { unregisterRouterGuard?.() } catch {}
  unregisterRouterGuard = null
  artifactGeneration.invalidate()
  dismissKeymapHint()
  releaseHeldNetplayP2Buttons()
  releaseMappedPulses()
  clearGuestControlLocks()
  document.removeEventListener('keydown', onKeyDown, true)
  document.removeEventListener('keyup', onKeyUp, true)
  document.removeEventListener('visibilitychange', onVisibilityChange)
  window.removeEventListener('blur', onWindowBlur)
  window.removeEventListener('pagehide', onPageHide)
  if (sramSyncTimer) { clearInterval(sramSyncTimer); sramSyncTimer = null }
  if (slowTimer) { clearTimeout(slowTimer); slowTimer = null }
  if (toastTimer) { clearTimeout(toastTimer); toastTimer = null }
  if (rotateHintTimer) { clearTimeout(rotateHintTimer); rotateHintTimer = null }
  if (typeof window !== 'undefined') {
    window.removeEventListener('resize', syncToastBottomOffset)
  }
  try { vpadObserver?.disconnect() } catch {}
  vpadObserver = null
  if (typeof document !== 'undefined' && document.documentElement?.style) {
    document.documentElement.style.removeProperty('--pa-toast-bottom')
    document.documentElement.style.removeProperty('--vpad-h')
  }
  try { metaAbort?.abort() } catch {}
  metaAbort = null
  try { artifactAbort?.abort() } catch {}
  artifactAbort = null
  disposeRoom()
})
</script>

<style scoped>
.player-page {
  display: flex;
  flex-direction: column;
  height: 100vh;
  height: 100dvh;
  background: #000;
  position: relative;
  overflow: hidden;
  /* Kill iOS / WeChat long-press menus (复制/搜一搜/翻译 等) that steal
     pointer events mid-stroke and leave the stick/buttons in a stuck state. */
  -webkit-user-select: none;
  user-select: none;
  -webkit-touch-callout: none;
  -webkit-tap-highlight-color: transparent;
}
.player-page :deep(.portal-canvas) {
  -webkit-user-select: none;
  user-select: none;
  -webkit-touch-callout: none;
  touch-action: none;
}
.emu-area {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  position: relative;
  z-index: 1;
  min-height: 0;
  overflow: hidden;
}
.emu-frame { width: 100%; height: 100%; position: relative; overflow: hidden; }

.crt-display {
  isolation: isolate;
}
.crt-display.crt-enabled :deep(.portal-canvas),
.guest-view.crt-display.crt-enabled .remote-video {
  filter: contrast(1.08) saturate(1.1) brightness(0.96);
}
.crt-display.crt-enabled::before,
.crt-display.crt-enabled::after {
  content: '';
  position: absolute;
  inset: 0;
  z-index: 2;
  pointer-events: none;
}
.crt-display.crt-enabled::before {
  background: repeating-linear-gradient(
    180deg,
    transparent 0,
    transparent 2px,
    rgba(0, 0, 0, 0.26) 2px,
    rgba(0, 0, 0, 0.26) 3px
  );
  opacity: 0.52;
}
.crt-display.crt-enabled::after {
  background: radial-gradient(
    ellipse at center,
    transparent 55%,
    rgba(0, 0, 0, 0.12) 76%,
    rgba(0, 0, 0, 0.46) 100%
  );
  box-shadow: inset 0 0 18px rgba(0, 0, 0, 0.32);
}

.guest-view {
  position: absolute; inset: 0;
  display: flex; align-items: center; justify-content: center;
  background: #000;
}
.remote-video {
  width: 100%; height: 100%;
  max-width: 100%; max-height: 100%;
  background: #000;
  object-fit: contain;
  image-rendering: pixelated;
  image-rendering: crisp-edges;
  opacity: 0;
}
.remote-video.stream-visible { opacity: 1; }
.guest-waiting {
  position: absolute; inset: 0;
  display: flex; flex-direction: column;
  align-items: center; justify-content: center;
  gap: 12px;
  background: rgba(0,0,0,0.6);
  color: #fff;
  backdrop-filter: blur(6px);
  z-index: 4;
}
.guest-waiting p { margin: 0; font-size: 14px; }
.guest-waiting .muted { font-size: 12px; color: rgba(255,255,255,0.75); letter-spacing: 0.04em; }

/* Tap-to-unmute chip for guests — floats at top-right clear of VirtualGamepad */
.unmute-chip {
  position: absolute;
  top: 12px;
  right: 12px;
  min-height: 44px;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 8px 14px;
  border-radius: var(--r-sm);
  border: 1px solid color-mix(in srgb, var(--accent) 60%, transparent);
  background: rgba(8, 8, 12, 0.9);
  color: #A5F3FC;
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
  box-shadow: var(--shadow-sm);
  backdrop-filter: blur(8px);
  -webkit-backdrop-filter: blur(8px);
  z-index: 35;
  transition: background var(--t-fast) var(--ease-out), color var(--t-fast) var(--ease-out);
}
.unmute-chip:hover { color: #fff; background: color-mix(in srgb, var(--accent) 45%, transparent); }

.emu-error, .emu-loading {
  position: absolute; inset: 0;
  display: flex; flex-direction: column;
  align-items: center; justify-content: center;
  gap: 10px;
  background:
    radial-gradient(ellipse at 50% 42%, color-mix(in srgb, var(--accent) 18%, transparent) 0%, rgba(0,0,0,0) 60%),
    #000;
  z-index: 10;
  padding: 24px;
  text-align: center;
}
/* Faint CRT scanlines on the loading screen — on-brand for an arcade loader. */
.emu-loading::before {
  content: '';
  position: absolute;
  inset: 0;
  background: repeating-linear-gradient(
    180deg,
    rgba(255, 255, 255, 0) 0px,
    rgba(255, 255, 255, 0) 2px,
    rgba(255, 255, 255, 0.035) 2px,
    rgba(255, 255, 255, 0.035) 3px
  );
  pointer-events: none;
}

.loading-stack { position: relative; width: 40px; height: 40px; margin-bottom: 4px; }
.loading-glow {
  position: absolute;
  inset: -14px;
  border-radius: 50%;
  background: radial-gradient(circle, color-mix(in srgb, var(--accent) 55%, transparent) 0%, transparent 65%);
  filter: blur(6px);
  animation: glow-pulse 1.8s ease-in-out infinite;
}
@keyframes glow-pulse {
  0%, 100% { opacity: 0.5; transform: scale(0.92); }
  50%      { opacity: 1;   transform: scale(1.1);  }
}

.emu-loading-title {
  margin: 0;
  color: #F5F5F7;
  font-size: 13px;
  font-weight: 700;
  letter-spacing: 0.22em;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-variant-numeric: tabular-nums;
  animation: coin-blink 1.6s ease-in-out infinite;
}
@keyframes coin-blink {
  0%, 50%, 100% { opacity: 1; }
  60%, 90%      { opacity: 0.45; }
}
.emu-loading-title .dot {
  width: 5px; height: 5px;
  border-radius: 50%;
  background: #22D3EE;
  box-shadow: 0 0 6px var(--accent);
  animation: dot-bounce 1.2s ease-in-out infinite;
  animation-delay: calc(var(--i) * 140ms);
}
@keyframes dot-bounce {
  0%, 80%, 100% { transform: scale(0.4); opacity: 0.4; }
  40%           { transform: scale(1);   opacity: 1;   }
}

.emu-loading-game {
  margin: 0;
  color: #fff;
  font-size: 16px;
  font-weight: 600;
  letter-spacing: -0.01em;
  max-width: 320px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.emu-loading-game-en {
  margin: -2px 0 0;
  color: rgba(255, 255, 255, 0.58);
  font-size: 11px;
  line-height: 1.3;
  max-width: min(90vw, 420px);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.emu-loading-sub {
  margin: 0;
  color: rgba(255, 255, 255, 0.72);
  font-size: 12px;
  max-width: 320px;
  line-height: 1.55;
  letter-spacing: 0.01em;
  position: relative;
  z-index: 1;
}
.emu-progress-wrap {
  width: min(260px, 78vw);
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 2px;
  position: relative;
  z-index: 1;
}
.emu-progress-track {
  width: 100%;
  height: 6px;
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.14);
  overflow: hidden;
}
.emu-progress-bar {
  height: 100%;
  border-radius: 999px;
  background: linear-gradient(90deg, #0E7490, #22D3EE);
  transition: width 0.18s ease;
}
.emu-progress-bar.indeterminate {
  width: 38%;
  animation: progress-slide 1.2s ease-in-out infinite;
}
@keyframes progress-slide {
  0%   { transform: translateX(-100%); }
  100% { transform: translateX(300%); }
}
.emu-progress-meta {
  margin: 0;
  display: flex;
  justify-content: space-between;
  gap: 8px;
  font-family: ui-monospace, monospace;
  font-size: 11px;
  color: rgba(255, 255, 255, 0.78);
  font-variant-numeric: tabular-nums;
}
.emu-loading-retry {
  margin-top: 8px;
  min-height: 36px;
  background: rgba(255, 255, 255, 0.12);
  color: #F5F5F7;
  border-color: rgba(255, 255, 255, 0.24);
  position: relative; z-index: 1;
}
.emu-loading-retry:hover {
  background: rgba(255, 255, 255, 0.2);
  color: #fff;
}
.error-card {
  text-align: center;
  padding: 28px 32px;
  border-radius: 16px;
  background: #141416;
  border: 1px solid rgba(255,255,255,0.12);
  max-width: min(360px, calc(100vw - 32px));
  color: #fff;
  box-sizing: border-box;
}
.error-card p { color: rgba(255,255,255,0.86); font-size: 14px; margin: 0 0 18px; line-height: 1.55; }
.error-actions {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 10px;
  flex-wrap: wrap;
}
.error-actions .btn {
  min-height: 40px;
  padding: 8px 16px;
}

.spinner {
  position: relative;
  width: 40px; height: 40px;
  border-radius: 50%;
  border: 2.5px solid rgba(255, 255, 255, 0.08);
  border-top-color: #22D3EE;
  border-right-color: color-mix(in srgb, var(--accent) 50%, transparent);
  animation: spin 0.9s cubic-bezier(0.55, 0.15, 0.45, 0.85) infinite;
  z-index: 1;
}
@keyframes spin { to { transform: rotate(360deg); } }

.room-chip {
  position: relative;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 36px;
  min-height: 36px;
  padding: 0 12px;
  border-radius: 999px;
  border: 1px solid rgba(255,255,255,0.12);
  background: rgba(255,255,255,0.08);
  color: #fff;
  font-size: 12px;
  font-weight: 600;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.14s ease, color 0.14s ease;
}
.chip-unread {
  position: absolute;
  top: -5px;
  right: -5px;
  min-width: 18px;
  height: 18px;
  padding: 0 5px;
  border-radius: 999px;
  background: #dc2626;
  color: #fff;
  font-size: 10px;
  font-weight: 700;
  line-height: 18px;
  text-align: center;
  font-variant-numeric: tabular-nums;
  box-shadow: 0 0 0 2px #000;
}

.solo-coop-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 34px;
  padding: 0 11px;
  border-radius: 999px;
  border: 1px solid rgba(74, 222, 128, 0.38);
  background: rgba(52, 199, 89, 0.18);
  color: #dcfce7;
  font-size: 12px;
  font-weight: 650;
  font-family: inherit;
  white-space: nowrap;
  flex-shrink: 0;
  cursor: pointer;
  transition: background 0.14s ease, border-color 0.14s ease, color 0.14s ease;
}
.solo-coop-btn:hover:not(:disabled) {
  background: rgba(52, 199, 89, 0.3);
  border-color: rgba(74, 222, 128, 0.65);
  color: #fff;
}
.solo-coop-btn:disabled {
  opacity: 0.55;
  cursor: wait;
}

.ver-switch { position: relative; }
.ver-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 30px;
  padding: 0 10px;
  border-radius: 999px;
  border: 1px solid rgba(255,255,255,0.12);
  background: rgba(255,255,255,0.06);
  color: #fff;
  font-size: 12px;
  font-weight: 500;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.14s ease;
}
.ver-btn:hover { background: rgba(255,255,255,0.14); }
.ver-cur { color: rgba(255,255,255,0.9); }
.ver-menu {
  position: absolute;
  top: calc(100% + 6px);
  left: 0;
  min-width: 140px;
  max-height: min(60vh, calc(100dvh - 80px));
  overflow-y: auto;
  overscroll-behavior: contain;
  padding: 6px;
  background: rgba(22, 22, 24, 0.96);
  border: 1px solid rgba(255,255,255,0.08);
  border-radius: 10px;
  box-shadow: 0 10px 30px rgba(0,0,0,0.5);
  z-index: 40;
}
.ver-item {
  display: block;
  width: 100%;
  padding: 6px 10px;
  background: transparent;
  border: 0;
  border-radius: 6px;
  color: rgba(255,255,255,0.85);
  font-size: 12px;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
}
.ver-item:hover { background: rgba(255,255,255,0.08); color: #fff; }
.ver-item.active { background: color-mix(in srgb, var(--accent) 30%, transparent); color: #fff; }
.room-chip:hover { background: rgba(255,255,255,0.12); }
.room-chip.active { background: color-mix(in srgb, var(--accent) 30%, transparent); color: #fff; border-color: color-mix(in srgb, var(--accent) 50%, transparent); }
.chip-count {
  background: rgba(0,0,0,0.3);
  padding: 1px 6px;
  border-radius: 999px;
  font-size: 10px;
  font-weight: 700;
}
.chip-ping {
  font-family: ui-monospace, monospace;
  font-size: 10px;
  font-weight: 700;
  padding: 1px 5px;
  border-radius: 999px;
  font-variant-numeric: tabular-nums;
}
.chip-ping.ping-good { background: rgba(52, 199, 89, 0.22); color: #4ade80; }
.chip-ping.ping-fair { background: rgba(245, 158, 11, 0.24); color: #fbbf24; }
.chip-ping.ping-poor { background: rgba(239, 68, 68, 0.25); color: #f87171; }

.rotate-hint {
  position: fixed;
  left: 50%;
  top: calc(64px + env(safe-area-inset-top));
  transform: translateX(-50%);
  max-width: calc(100vw - 32px);
  padding: 9px 16px;
  border-radius: 999px;
  color: #fff;
  font-size: 13px;
  font-weight: 500;
  background: rgba(20, 20, 22, 0.92);
  backdrop-filter: blur(20px);
  border: 1px solid rgba(255,255,255,0.14);
  z-index: 100;
  pointer-events: auto;
  text-align: center;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  cursor: pointer;
}
.rotate-hint.is-bottom-dock {
  top: auto;
  bottom: calc(var(--vpad-h, 0px) + 12px + env(safe-area-inset-bottom));
}
.rotate-hint svg { animation: rotPhone 1.8s ease-in-out infinite; }
@keyframes rotPhone {
  0%, 100% { transform: rotate(0); }
  50%      { transform: rotate(90deg); }
}
.toast {
  position: fixed;
  left: 50%;
  bottom: calc(var(--pa-toast-bottom, 72px) + env(safe-area-inset-bottom));
  transform: translateX(-50%);
  max-width: calc(100vw - 32px);
  padding: 9px 16px;
  border-radius: 999px;
  color: #fff;
  font-size: 13px;
  font-weight: 500;
  background: rgba(20, 20, 22, 0.92);
  backdrop-filter: blur(20px);
  border: 1px solid rgba(255,255,255,0.14);
  z-index: 100;
  pointer-events: none;
  text-align: center;
}

.room-pw-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  min-width: min(340px, calc(100vw - 48px));
}
.room-pw-title {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
  color: #fff;
}
.room-pw-input {
  width: 100%;
  background: rgba(255, 255, 255, 0.08);
  border: 1px solid rgba(255, 255, 255, 0.16);
  color: #fff;
}
.room-pw-err {
  margin: 0;
  font-size: 12px;
  color: #f87171;
}
.room-pw-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}

.hint-enter-active, .hint-leave-active {
  transition: opacity 0.25s var(--ease-out), transform 0.25s var(--ease-out);
}
.hint-enter-from, .hint-leave-to {
  opacity: 0; transform: translateX(-50%) translateY(-10px);
}

@media (max-width: 768px) {
  .solo-coop-label { display: none; }
  .solo-coop-btn {
    width: 36px;
    min-width: 36px;
    height: 36px;
    padding: 0;
    justify-content: center;
    border-radius: 6px;
  }
}

@media (max-width: 480px) {
  .room-chip,
  .ver-btn,
  .solo-coop-btn {
    width: 28px;
    min-width: 28px;
    height: 36px;
    padding: 0;
    justify-content: center;
    border-radius: 6px;
  }
  .chip-count,
  .chip-ping,
  .ver-cur,
  .solo-coop-label { display: none; }
}

@media (max-width: 480px) {
  .emu-loading {
    padding: 12px 16px;
    gap: 6px;
  }
}

@media (max-width: 768px) and (orientation: portrait) {
  .emu-area {
    align-items: flex-start;
  }
  .guest-view {
    align-items: flex-start;
  }
  .remote-video {
    object-position: top center;
  }
}

@media (min-width: 769px) {
  .emu-area { padding: 16px 24px; }
  .emu-frame {
    max-width: 1100px;
    max-height: calc(100vh - 32px);
    margin: 0 auto;
    border-radius: 16px;
    border: 1px solid rgba(255,255,255,0.08);
    box-shadow: 0 20px 60px rgba(0, 0, 0, 0.55);
    overflow: hidden;
  }
}

/* The room panel floats at right: 16px / width: 332px. Reserve that space so chat never covers the game. */
@media (min-width: 1000px) and (pointer: fine) {
  .has-room-panel .emu-area { padding-right: 364px; }
}

.resume-banner {
  position: absolute;
  top: 12px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 25;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  justify-content: center;
  gap: 8px;
  max-width: calc(100% - 24px);
  padding: 8px 12px;
  border-radius: 12px;
  background: rgba(15, 23, 42, 0.92);
  border: 1px solid rgba(34, 211, 238, 0.55);
  color: #f8fafc;
  font-size: 13px;
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.45);
}
.resume-banner-text {
  line-height: 1.4;
}
.resume-banner-btn {
  min-height: 36px;
  padding: 5px 12px;
  border-radius: 8px;
  border: 1px solid rgba(255, 255, 255, 0.22);
  background: rgba(255, 255, 255, 0.12);
  color: #f8fafc;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  white-space: nowrap;
}
.resume-banner-btn:hover {
  background: rgba(255, 255, 255, 0.2);
}
.resume-banner-primary {
  background: #0E7490;
  border-color: #0E7490;
  color: #ffffff;
}
.resume-banner-primary:hover {
  background: #0B5C73;
}
@media (max-width: 768px), (pointer: coarse) {
  .resume-banner-btn {
    min-height: 44px;
    min-width: 44px;
  }
}
</style>
