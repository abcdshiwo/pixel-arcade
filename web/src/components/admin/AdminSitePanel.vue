<template>
  <section class="panel-card panel" role="tabpanel" id="panel-site" aria-labelledby="tab-site">
    <div class="panel-head">
      <h2 class="panel-title">站点设置</h2>
      <span v-if="loaded && isDirty" class="dirty-badge" role="status" data-testid="admin-site-dirty">
        有未保存的修改
      </span>
    </div>

    <div v-if="loading && !loaded" class="state-box" role="status">
      <div class="skeleton skel-line"></div>
      <div class="skeleton skel-line short"></div>
      <div class="skeleton skel-line"></div>
      <p class="state-text">正在加载站点设置…</p>
    </div>

    <div v-else-if="loadError && !loaded" class="error-box" role="alert" data-testid="admin-site-load-error">
      <p class="error-msg">站点设置加载失败：{{ loadError }}</p>
      <p class="error-sub">{{ loadErrorSub }}</p>
      <div class="error-actions">
        <button
          v-if="loadErrorKind === 'unauthorized'"
          type="button"
          class="btn btn-primary touch-btn"
          @click="goLogin"
        >
          重新登录
        </button>
        <button
          v-else-if="loadErrorKind === 'forbidden'"
          type="button"
          class="btn btn-primary touch-btn"
          @click="goHome"
        >
          返回游戏库
        </button>
        <button
          type="button"
          class="btn touch-btn"
          :class="{ 'btn-primary': loadErrorKind !== 'unauthorized' && loadErrorKind !== 'forbidden' }"
          @click="loadSettings"
        >
          重试
        </button>
      </div>
    </div>

    <form v-else novalidate @submit.prevent="saveSite">
      <div v-if="fieldErrors._form" class="inline-banner err-banner" role="alert" data-testid="admin-site-error">
        {{ fieldErrors._form }}
      </div>

      <div class="field">
        <label class="label" for="admin-site-title">网站名称</label>
        <input
          id="admin-site-title"
          ref="siteTitleRef"
          v-model="form.siteTitle"
          class="input"
          :class="{ 'is-invalid': fieldErrors.siteTitle }"
          maxlength="200"
          placeholder="像素游戏厅"
          :aria-invalid="fieldErrors.siteTitle ? 'true' : 'false'"
          :aria-describedby="fieldErrors.siteTitle ? 'err-siteTitle' : undefined"
          @input="clearFieldError('siteTitle')"
        />
        <p v-if="fieldErrors.siteTitle" id="err-siteTitle" class="field-err" role="alert" data-testid="admin-field-error-siteTitle">
          {{ fieldErrors.siteTitle }}
        </p>
      </div>

      <div class="field">
        <label class="label" for="admin-site-subtitle">副标题</label>
        <input
          id="admin-site-subtitle"
          ref="siteSubtitleRef"
          v-model="form.siteSubtitle"
          class="input"
          :class="{ 'is-invalid': fieldErrors.siteSubtitle }"
          maxlength="200"
          placeholder="Pixel Arcade 在线怀旧游戏厅"
          :aria-invalid="fieldErrors.siteSubtitle ? 'true' : 'false'"
          :aria-describedby="fieldErrors.siteSubtitle ? 'err-siteSubtitle' : undefined"
          @input="clearFieldError('siteSubtitle')"
        />
        <p v-if="fieldErrors.siteSubtitle" id="err-siteSubtitle" class="field-err" role="alert" data-testid="admin-field-error-siteSubtitle">
          {{ fieldErrors.siteSubtitle }}
        </p>
      </div>

      <div class="field">
        <label class="label" for="admin-default-quota-mb">
          玩家默认存储配额（0 表示不限）
        </label>
        <div class="quota-input-row">
          <input
            id="admin-default-quota-mb"
            ref="defaultQuotaRef"
            v-model="form.defaultQuotaValue"
            type="number"
            min="0"
            step="any"
            inputmode="decimal"
            class="input quota-num"
            :class="{ 'is-invalid': fieldErrors.defaultUserQuotaBytes }"
            data-testid="admin-default-quota-input"
            placeholder="0"
            :aria-invalid="fieldErrors.defaultUserQuotaBytes ? 'true' : 'false'"
            :aria-describedby="fieldErrors.defaultUserQuotaBytes ? 'err-defaultUserQuotaBytes' : 'hint-defaultUserQuotaBytes'"
            @input="clearFieldError('defaultUserQuotaBytes')"
          />
          <label for="admin-default-quota-unit" class="sr-only">默认配额单位</label>
          <select
            id="admin-default-quota-unit"
            :value="form.defaultQuotaUnit"
            class="input quota-unit"
            data-testid="admin-default-quota-unit"
            @change="onUnitChange($event.target.value)"
          >
            <option v-for="u in QUOTA_UNITS" :key="u.id" :value="u.id">{{ u.label }}</option>
          </select>
        </div>
        <p id="hint-defaultUserQuotaBytes" class="field-hint">
          当前已生效：<strong>{{ savedDefaultQuotaLabel }}</strong>。设为 0 表示不限制空间（可能快速消耗磁盘，保存时会二次确认）。
        </p>
        <p
          v-if="fieldErrors.defaultUserQuotaBytes"
          id="err-defaultUserQuotaBytes"
          class="field-err"
          role="alert"
          data-testid="admin-field-error-defaultUserQuotaBytes"
        >
          {{ fieldErrors.defaultUserQuotaBytes }}
        </p>
      </div>

      <label class="toggle-row" for="admin-registration-toggle">
        <div class="toggle-sw">
          <input
            id="admin-registration-toggle"
            v-model="form.registrationEnabled"
            type="checkbox"
            data-testid="admin-registration-toggle"
            @change="clearFieldError('registrationEnabled')"
          />
          <span class="sw-track"><span class="sw-thumb"></span></span>
        </div>
        <div class="toggle-text">
          <div class="tr-t">开放新用户公开注册</div>
          <div class="tr-s">关闭后隐藏注册入口，仅允许已有账号登录</div>
          <p v-if="fieldErrors.registrationEnabled" class="field-err" role="alert">{{ fieldErrors.registrationEnabled }}</p>
        </div>
      </label>

      <label class="toggle-row" for="admin-netplay-toggle">
        <div class="toggle-sw">
          <input
            id="admin-netplay-toggle"
            v-model="form.netplayEnabled"
            type="checkbox"
            @change="clearFieldError('netplayEnabled')"
          />
          <span class="sw-track"><span class="sw-thumb"></span></span>
        </div>
        <div class="toggle-text">
          <div class="tr-t">开启联机功能</div>
          <div class="tr-s">关闭后玩家无法创建或加入房间；管理员不受影响</div>
          <p v-if="fieldErrors.netplayEnabled" class="field-err" role="alert">{{ fieldErrors.netplayEnabled }}</p>
        </div>
      </label>

      <label class="toggle-row" for="admin-guest-play-toggle">
        <div class="toggle-sw">
          <input
            id="admin-guest-play-toggle"
            v-model="form.guestPlayEnabled"
            type="checkbox"
            @change="clearFieldError('guestPlayEnabled')"
          />
          <span class="sw-track"><span class="sw-thumb"></span></span>
        </div>
        <div class="toggle-text">
          <div class="tr-t">允许游客试玩与观战</div>
          <div class="tr-s">开启后未登录访客可以试玩公开游戏及进入公开房观战；存档与创建房间仍需登录</div>
          <p v-if="fieldErrors.guestPlayEnabled" class="field-err" role="alert">{{ fieldErrors.guestPlayEnabled }}</p>
        </div>
      </label>

      <label class="toggle-row" for="admin-public-upload-toggle">
        <div class="toggle-sw">
          <input
            id="admin-public-upload-toggle"
            v-model="form.allowUserPublicUpload"
            type="checkbox"
            @change="clearFieldError('allowUserPublicUpload')"
          />
          <span class="sw-track"><span class="sw-thumb"></span></span>
        </div>
        <div class="toggle-text">
          <div class="tr-t">允许玩家公开手动上传的游戏</div>
          <div class="tr-s">开启后玩家可将自己上传的游戏设为公开；关闭时仅管理员可公开</div>
          <p v-if="fieldErrors.allowUserPublicUpload" class="field-err" role="alert">{{ fieldErrors.allowUserPublicUpload }}</p>
        </div>
      </label>

      <div class="row-end">
        <button
          type="button"
          class="btn btn-primary touch-btn"
          data-testid="admin-save-site-btn"
          :disabled="saving || !loaded || loading"
          @click="saveSite"
        >
          {{ saving ? '保存中…' : '保存设置' }}
        </button>
        <button
          v-if="isDirty && loaded"
          type="button"
          class="btn touch-btn"
          :disabled="saving"
          @click="resetFormToSaved"
        >
          撤销修改
        </button>
        <Transition name="saved">
          <span v-if="siteSaved" class="saved" role="status">已保存</span>
        </Transition>
      </div>
    </form>
  </section>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../../api/client.js'
import { useDialog, useToast } from '../../composables/useDialog.js'
import { useSettings } from '../../composables/useSettings.js'
import { fmtSize } from '../../utils/format.js'
import { classifyAdminError, formatAdminError } from './adminErrors.js'
import { bytesToQuotaDraft, convertQuotaUnit, parseQuotaDraft, QUOTA_UNITS } from './adminQuota.js'

const emit = defineEmits(['saved-quota', 'dirty-change', 'load-error', 'load-ok'])

const router = useRouter()
const dialog = useDialog()
const toast = useToast()
const { updateLocal } = useSettings()

const siteTitleRef = ref(null)
const siteSubtitleRef = ref(null)
const defaultQuotaRef = ref(null)

const loading = ref(false)
const loaded = ref(false)
const loadError = ref('')
const loadErrorKind = ref('other')
const saving = ref(false)
const siteSaved = ref(false)

const loadErrorSub = computed(() => {
  if (loadErrorKind.value === 'unauthorized') return '请重新登录管理员账号后重试，为避免覆盖配置已禁用保存。'
  if (loadErrorKind.value === 'forbidden') return '当前账号无管理员权限，无法查看或修改站点设置。'
  if (loadErrorKind.value === 'network') return '网络连接失败，请检查网络后点击重试；恢复前保存已禁用。'
  return '为避免误用默认值覆盖线上配置，保存按钮已暂时禁用。'
})

function goLogin() {
  router?.push?.({ path: '/auth', query: { redirect: '/admin' } })
}

function goHome() {
  router?.push?.('/')
}

let savedTimer = null
let loadAbort = null
let loadEpoch = 0

const savedSnapshot = reactive({
  siteTitle: '',
  siteSubtitle: '',
  registrationEnabled: true,
  defaultUserQuotaBytes: 0,
  netplayEnabled: true,
  guestPlayEnabled: false,
  allowUserPublicUpload: false,
})

const form = reactive({
  siteTitle: '',
  siteSubtitle: '',
  registrationEnabled: true,
  defaultQuotaValue: '0',
  defaultQuotaUnit: 'MB',
  netplayEnabled: true,
  guestPlayEnabled: false,
  allowUserPublicUpload: false,
})

const fieldErrors = reactive({
  _form: '',
  siteTitle: '',
  siteSubtitle: '',
  defaultUserQuotaBytes: '',
  registrationEnabled: '',
  netplayEnabled: '',
  guestPlayEnabled: '',
  allowUserPublicUpload: '',
})

function parseBoolSetting(val, fallback) {
  if (typeof val === 'boolean') return val
  if (typeof val === 'number') return val !== 0
  if (typeof val === 'string') {
    const s = val.trim().toLowerCase()
    if (s === '1' || s === 'true') return true
    if (s === '0' || s === 'false') return false
  }
  return fallback
}

function clearAllErrors() {
  for (const key of Object.keys(fieldErrors)) {
    fieldErrors[key] = ''
  }
}

function clearFieldError(field) {
  if (field in fieldErrors) fieldErrors[field] = ''
  fieldErrors._form = ''
}

function applyServerSettings(s) {
  savedSnapshot.siteTitle = String(s.siteTitle ?? '')
  savedSnapshot.siteSubtitle = String(s.siteSubtitle ?? '')
  savedSnapshot.registrationEnabled = parseBoolSetting(s.registrationEnabled, true)
  const rawQuota = Number(s.defaultUserQuotaBytes ?? 0)
  savedSnapshot.defaultUserQuotaBytes = Number.isFinite(rawQuota) && rawQuota >= 0 ? Math.round(rawQuota) : 0
  savedSnapshot.netplayEnabled = parseBoolSetting(s.netplayEnabled, true)
  savedSnapshot.guestPlayEnabled = parseBoolSetting(s.guestPlayEnabled, false)
  savedSnapshot.allowUserPublicUpload = parseBoolSetting(s.allowUserPublicUpload, false)
  resetFormToSaved()
  emit('saved-quota', savedSnapshot.defaultUserQuotaBytes)
}

function resetFormToSaved() {
  form.siteTitle = savedSnapshot.siteTitle
  form.siteSubtitle = savedSnapshot.siteSubtitle
  form.registrationEnabled = savedSnapshot.registrationEnabled
  const draft = bytesToQuotaDraft(savedSnapshot.defaultUserQuotaBytes, { defaultUnit: 'MB' })
  form.defaultQuotaValue = draft.value
  form.defaultQuotaUnit = draft.unit
  form.netplayEnabled = savedSnapshot.netplayEnabled
  form.guestPlayEnabled = savedSnapshot.guestPlayEnabled
  form.allowUserPublicUpload = savedSnapshot.allowUserPublicUpload
  clearAllErrors()
}

const parsedDraftQuota = computed(() => parseQuotaDraft(form.defaultQuotaValue, form.defaultQuotaUnit, { allowEmpty: false }))

const isDirty = computed(() => {
  if (!loaded.value) return false
  if (form.siteTitle.trim() !== savedSnapshot.siteTitle.trim()) return true
  if (form.siteSubtitle.trim() !== savedSnapshot.siteSubtitle.trim()) return true
  if (form.registrationEnabled !== savedSnapshot.registrationEnabled) return true
  if (form.netplayEnabled !== savedSnapshot.netplayEnabled) return true
  if (form.guestPlayEnabled !== savedSnapshot.guestPlayEnabled) return true
  if (form.allowUserPublicUpload !== savedSnapshot.allowUserPublicUpload) return true
  if (!parsedDraftQuota.value.ok) return true
  return parsedDraftQuota.value.bytes !== savedSnapshot.defaultUserQuotaBytes
})

watch(isDirty, (val) => emit('dirty-change', val), { immediate: true })

const savedDefaultQuotaLabel = computed(() => (
  savedSnapshot.defaultUserQuotaBytes > 0 ? fmtSize(savedSnapshot.defaultUserQuotaBytes) : '不限'
))

function onUnitChange(nextUnit) {
  form.defaultQuotaValue = convertQuotaUnit(form.defaultQuotaValue, form.defaultQuotaUnit, nextUnit)
  form.defaultQuotaUnit = nextUnit
  clearFieldError('defaultUserQuotaBytes')
}

async function loadSettings() {
  loadAbort?.abort()
  const controller = new AbortController()
  loadAbort = controller
  const epoch = ++loadEpoch
  loading.value = true
  loadError.value = ''
  loadErrorKind.value = 'other'
  try {
    const s = await api.adminSettings({ signal: controller.signal })
    if (epoch !== loadEpoch) return
    if (!s || typeof s !== 'object') {
      throw new Error('返回的设置数据格式不正确')
    }
    applyServerSettings(s)
    loaded.value = true
    emit('load-ok', 'site')
  } catch (err) {
    if (epoch !== loadEpoch || err?.aborted) return
    const kind = classifyAdminError(err)
    const msg = formatAdminError(err, '无法加载站点设置，请重试')
    loadErrorKind.value = kind
    loadError.value = msg
    emit('load-error', { source: 'site', kind, message: msg })
  } finally {
    if (epoch === loadEpoch) loading.value = false
  }
}

function focusField(field) {
  if (field === 'siteTitle') siteTitleRef.value?.focus()
  else if (field === 'siteSubtitle') siteSubtitleRef.value?.focus()
  else if (field === 'defaultUserQuotaBytes') defaultQuotaRef.value?.focus()
}

async function saveSite() {
  if (!loaded.value || saving.value) return
  clearAllErrors()
  siteSaved.value = false

  const siteTitle = form.siteTitle.trim()
  const siteSubtitle = form.siteSubtitle.trim()
  let firstInvalid = ''

  if (!siteTitle) {
    fieldErrors.siteTitle = '网站名称不能为空'
    firstInvalid = firstInvalid || 'siteTitle'
  } else if (siteTitle.length > 200) {
    fieldErrors.siteTitle = '网站名称不能超过 200 个字符'
    firstInvalid = firstInvalid || 'siteTitle'
  }

  if (!siteSubtitle) {
    fieldErrors.siteSubtitle = '副标题不能为空'
    firstInvalid = firstInvalid || 'siteSubtitle'
  } else if (siteSubtitle.length > 200) {
    fieldErrors.siteSubtitle = '副标题不能超过 200 个字符'
    firstInvalid = firstInvalid || 'siteSubtitle'
  }

  const quotaParsed = parseQuotaDraft(form.defaultQuotaValue, form.defaultQuotaUnit, { allowEmpty: false })
  if (!quotaParsed.ok) {
    fieldErrors.defaultUserQuotaBytes = quotaParsed.error
    firstInvalid = firstInvalid || 'defaultUserQuotaBytes'
  }

  if (firstInvalid) {
    focusField(firstInvalid)
    return
  }

  const defaultUserQuotaBytes = quotaParsed.bytes
  if (defaultUserQuotaBytes === 0 && savedSnapshot.defaultUserQuotaBytes > 0) {
    const confirmed = await dialog.confirm({
      title: '确认将默认配额设为不限？',
      message: `将默认配额从 ${fmtSize(savedSnapshot.defaultUserQuotaBytes)} 改为 0（不限）后，所有使用默认配额的玩家均可无限上传游戏，可能迅速消耗磁盘或对象存储空间。`,
      confirmText: '确认设为不限',
      danger: true,
    })
    if (!confirmed) return
  }

  saving.value = true
  try {
    const next = await api.adminUpdateSettings({
      siteTitle,
      siteSubtitle,
      registrationEnabled: form.registrationEnabled,
      defaultUserQuotaBytes,
      netplayEnabled: form.netplayEnabled,
      guestPlayEnabled: form.guestPlayEnabled,
      allowUserPublicUpload: form.allowUserPublicUpload,
    })
    const merged = {
      siteTitle: next?.siteTitle ?? siteTitle,
      siteSubtitle: next?.siteSubtitle ?? siteSubtitle,
      registrationEnabled: next?.registrationEnabled ?? form.registrationEnabled,
      defaultUserQuotaBytes: next?.defaultUserQuotaBytes ?? defaultUserQuotaBytes,
      netplayEnabled: next?.netplayEnabled ?? form.netplayEnabled,
      guestPlayEnabled: next?.guestPlayEnabled ?? form.guestPlayEnabled,
      allowUserPublicUpload: next?.allowUserPublicUpload ?? form.allowUserPublicUpload,
    }
    applyServerSettings(merged)
    updateLocal?.({
      siteTitle: savedSnapshot.siteTitle,
      siteSubtitle: savedSnapshot.siteSubtitle,
      registrationEnabled: savedSnapshot.registrationEnabled,
      defaultUserQuotaBytes: savedSnapshot.defaultUserQuotaBytes,
      netplayEnabled: savedSnapshot.netplayEnabled,
      guestPlayEnabled: savedSnapshot.guestPlayEnabled,
      allowUserPublicUpload: savedSnapshot.allowUserPublicUpload,
    })
    siteSaved.value = true
    toast.success('站点设置已保存')
    if (savedTimer !== null) clearTimeout(savedTimer)
    savedTimer = setTimeout(() => { siteSaved.value = false }, 2400)
  } catch (err) {
    const msg = formatAdminError(err, '保存站点设置失败，请重试')
    if (err?.code === 'invalid_setting' && err?.data?.field && err.data.field in fieldErrors) {
      fieldErrors[err.data.field] = msg
      focusField(err.data.field)
    } else {
      fieldErrors._form = msg
    }
    toast.error(msg)
  } finally {
    saving.value = false
  }
}

defineExpose({ reload: loadSettings })

onMounted(loadSettings)

onBeforeUnmount(() => {
  loadAbort?.abort()
  if (savedTimer !== null) clearTimeout(savedTimer)
})
</script>

<style scoped>
.panel { padding: 24px; }
.panel-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  margin-bottom: 18px;
  flex-wrap: wrap;
}
.panel-title { font-size: 16px; font-weight: 600; margin: 0; }
.dirty-badge {
  display: inline-flex;
  align-items: center;
  padding: 3px 10px;
  border-radius: var(--r-pill);
  font-size: 12px;
  font-weight: 600;
  background: color-mix(in srgb, var(--warn) 14%, transparent);
  color: var(--warn-text);
}

.state-box {
  display: flex;
  flex-direction: column;
  gap: 10px;
  max-width: 480px;
}
.skel-line { height: 34px; width: 100%; }
.skel-line.short { width: 70%; }
.state-text { margin: 4px 0 0; font-size: 13px; color: var(--text-secondary); }

.error-box {
  padding: 16px;
  border-radius: var(--r-md);
  border: 1px solid color-mix(in srgb, var(--error) 35%, var(--border));
  background: color-mix(in srgb, var(--error) 8%, var(--bg-1));
  max-width: 520px;
}
.error-msg { margin: 0 0 6px; font-size: 14px; font-weight: 600; color: var(--error-text); }
.error-sub { margin: 0 0 14px; font-size: 13px; color: var(--text-secondary); }
.error-actions { display: flex; flex-wrap: wrap; gap: 8px; }

.inline-banner {
  padding: 10px 14px;
  border-radius: var(--r-sm);
  margin-bottom: 16px;
  font-size: 13px;
  max-width: 520px;
}
.err-banner {
  border: 1px solid color-mix(in srgb, var(--error) 35%, var(--border));
  background: color-mix(in srgb, var(--error) 10%, var(--bg-1));
  color: var(--error-text);
}

.field { margin-bottom: 16px; max-width: 520px; }
.input.is-invalid {
  border-color: var(--error-text);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--error) 20%, transparent);
}
.field-hint {
  margin: 6px 0 0;
  font-size: 12px;
  color: var(--text-secondary);
  line-height: 1.5;
}
.field-err {
  margin: 6px 0 0;
  font-size: 12px;
  font-weight: 500;
  color: var(--error-text);
}

.quota-input-row {
  display: flex;
  gap: 8px;
  align-items: center;
}
.quota-num { flex: 1; min-width: 0; }
.quota-unit { width: 92px; flex-shrink: 0; }

.toggle-row {
  display: flex;
  align-items: center;
  gap: 14px;
  margin: 14px 0;
  padding: 14px 16px;
  background: var(--bg-2);
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  cursor: pointer;
  max-width: 520px;
}
.toggle-sw { position: relative; flex-shrink: 0; }
.toggle-sw input {
  position: absolute;
  inset: -6px;
  opacity: 0;
  cursor: pointer;
  margin: 0;
}
.sw-track {
  display: block;
  width: 44px;
  height: 26px;
  border-radius: 13px;
  background: var(--bg-3);
  border: 1px solid var(--border-strong);
  position: relative;
  transition: all var(--t);
}
.sw-thumb {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 20px;
  height: 20px;
  background: #fff;
  border-radius: 50%;
  box-shadow: var(--shadow-xs);
  transition: transform var(--t) var(--ease-spring);
}
.toggle-sw input:checked + .sw-track {
  background: var(--success-text);
  border-color: var(--success-text);
}
.toggle-sw input:checked + .sw-track .sw-thumb { transform: translateX(18px); }
.toggle-sw input:focus-visible + .sw-track { box-shadow: var(--shadow-focus); }
.toggle-text { min-width: 0; flex: 1; }
.tr-t { font-size: 14px; font-weight: 600; color: var(--text-primary); }
.tr-s { font-size: 12px; color: var(--text-secondary); margin-top: 2px; line-height: 1.45; }

.row-end {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-top: 20px;
  flex-wrap: wrap;
}
.saved { color: var(--success-text); font-size: 13px; font-weight: 600; }
.saved-enter-active, .saved-leave-active { transition: all 0.2s var(--ease-out); }
.saved-enter-from, .saved-leave-to { opacity: 0; transform: translateY(4px); }

@media (max-width: 600px) {
  .panel { padding: 16px; }
  .toggle-row { padding: 12px; gap: 12px; }
}
@media (max-width: 768px), (pointer: coarse) {
  .touch-btn { min-height: 44px; padding: 0 18px; }
  .quota-num, .quota-unit { min-height: 44px; }
}
</style>
