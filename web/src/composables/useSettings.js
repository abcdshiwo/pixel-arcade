import { ref, computed, watch } from 'vue'
import { api } from '../api/client.js'

export const DEFAULTS = {
  siteTitle: '像素游戏厅',
  siteSubtitle: 'Pixel Arcade 在线怀旧游戏厅',
  registrationEnabled: true,
  defaultUserQuotaBytes: 0,
  netplayEnabled: true,
  guestPlayEnabled: false,
  allowUserPublicUpload: false,
  maxUploadBytes: 100 * 1024 * 1024,
}

const settings = ref({ ...DEFAULTS })
const loaded = ref(false)
let primed = false

function coerceBool(val, fallback) {
  if (typeof val === 'boolean') return val
  if (typeof val === 'number') return val !== 0
  if (typeof val === 'string') {
    const s = val.trim().toLowerCase()
    if (s === '1' || s === 'true') return true
    if (s === '0' || s === 'false') return false
  }
  return fallback
}

export function normalizeSettings(raw) {
  const out = { ...DEFAULTS, ...raw }
  out.registrationEnabled = coerceBool(out.registrationEnabled, DEFAULTS.registrationEnabled)
  out.netplayEnabled = coerceBool(out.netplayEnabled, DEFAULTS.netplayEnabled)
  out.guestPlayEnabled = coerceBool(out.guestPlayEnabled, DEFAULTS.guestPlayEnabled)
  out.allowUserPublicUpload = coerceBool(out.allowUserPublicUpload, DEFAULTS.allowUserPublicUpload)

  const parsedQuota = Number(out.defaultUserQuotaBytes)
  out.defaultUserQuotaBytes =
    out.defaultUserQuotaBytes !== '' &&
    out.defaultUserQuotaBytes !== null &&
    out.defaultUserQuotaBytes !== undefined &&
    Number.isFinite(parsedQuota) &&
    parsedQuota >= 0
      ? Math.floor(parsedQuota)
      : DEFAULTS.defaultUserQuotaBytes

  const parsedMax = Number(out.maxUploadBytes)
  out.maxUploadBytes = Number.isFinite(parsedMax) && parsedMax > 0
    ? Math.floor(parsedMax)
    : DEFAULTS.maxUploadBytes
  return out
}

async function refresh() {
  try {
    const data = await api.settings()
    if (data && typeof data === 'object') settings.value = normalizeSettings(data)
  } catch {}
  finally { loaded.value = true }
}

watch(
  () => settings.value.siteTitle,
  (title) => {
    if (typeof document !== 'undefined' && title) document.title = title
  },
  { immediate: true },
)

export function useSettings() {
  if (!primed) {
    primed = true
    refresh()
  }
  return {
    settings: computed(() => settings.value),
    loaded: computed(() => loaded.value),
    refresh,
    updateLocal(patch) {
      settings.value = normalizeSettings({ ...settings.value, ...patch })
    },
  }
}
