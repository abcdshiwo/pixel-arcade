<template>
  <main class="auth-page">
    <div class="auth-card">
      <div class="auth-brand">
        <span class="orb-brand" aria-hidden="true">{{ (settings?.siteTitle || '像').slice(0, 1) }}</span>
        <div class="brand-text">
          <h1 class="brand-name">{{ settings?.siteTitle || '像素游戏厅' }}</h1>
          <p class="brand-sub">{{ activeMode === 'login' ? '欢迎回来' : '创建一个账号，开始一起玩' }}</p>
        </div>
      </div>

      <p v-if="redirectHint" class="redirect-hint" role="status" data-testid="auth-redirect-hint">
        {{ redirectHint }}
      </p>

      <div v-if="registrationOpen" class="seg auth-seg" role="tablist" aria-label="登录或注册" data-testid="auth-mode-seg">
        <button
          type="button"
          role="tab"
          class="seg-btn"
          :class="{ active: activeMode === 'login' }"
          :aria-selected="activeMode === 'login'"
          @click="switchMode('login')"
        >
          登录
        </button>
        <button
          type="button"
          role="tab"
          class="seg-btn"
          :class="{ active: activeMode === 'register' }"
          :aria-selected="activeMode === 'register'"
          @click="switchMode('register')"
        >
          注册
        </button>
      </div>

      <form class="auth-form" @submit.prevent="submit" novalidate>
        <div class="field">
          <label class="label" for="auth-username">用户名</label>
          <input
            id="auth-username"
            v-model.trim="username"
            class="input"
            name="username"
            autocomplete="username"
            autocapitalize="none"
            spellcheck="false"
            :aria-describedby="activeMode === 'register' ? 'auth-username-hint' : undefined"
            placeholder="请输入用户名"
            required
          />
          <p v-if="activeMode === 'register'" id="auth-username-hint" class="field-hint">
            3–32 位字母、数字、下划线或连字符（暂不支持中文）
          </p>
        </div>
        <div class="field">
          <label class="label" for="auth-password">密码</label>
          <input
            id="auth-password"
            v-model="password"
            class="input"
            name="password"
            type="password"
            :autocomplete="activeMode === 'login' ? 'current-password' : 'new-password'"
            :aria-describedby="activeMode === 'register' ? 'auth-password-hint' : undefined"
            :placeholder="activeMode === 'register' ? '至少 8 位，不能全是空格' : '请输入密码'"
            required
          />
          <p v-if="activeMode === 'register'" id="auth-password-hint" class="field-hint">
            至少 8 位字符，不能全是空格
          </p>
        </div>
        <div v-if="error" class="err" role="alert" data-testid="auth-error">{{ error }}</div>
        <button type="submit" class="btn btn-primary btn-lg btn-submit" :disabled="submitting">
          {{ submitting ? '处理中…' : (activeMode === 'login' ? '登录' : '创建账号') }}
        </button>
      </form>

      <p v-if="registrationOpen" class="foot-tip">
        {{ activeMode === 'login' ? '还没有账号？' : '已经有账号？' }}
        <a href="#" @click.prevent="switchMode(activeMode === 'login' ? 'register' : 'login')">
          {{ activeMode === 'login' ? '立即注册' : '前往登录' }}
        </a>
      </p>
    </div>
  </main>
</template>

<script setup>
import { computed, ref, watch } from 'vue'
import { useRouter, useRoute } from 'vue-router'
import { useAuth } from '../composables/useAuth.js'
import { useSettings } from '../composables/useSettings.js'

const USERNAME_RE = /^[a-zA-Z0-9_-]{3,32}$/

function safeRedirect(raw) {
  if (typeof raw !== 'string') return ''
  const trimmed = raw.trim()
  if (!trimmed.startsWith('/') || trimmed.startsWith('//') || trimmed.startsWith('/auth')) return ''
  return trimmed
}

const { login, register } = useAuth()
const { settings } = useSettings()
const router = useRouter()
const route = useRoute()

const registrationOpen = computed(() => (
  settings.value?.registrationEnabled !== false && settings.value?.registrationEnabled !== '0'
))

const mode = ref(route?.query?.mode === 'register' && registrationOpen.value ? 'register' : 'login')
const activeMode = computed(() => (registrationOpen.value ? mode.value : 'login'))

const redirectTarget = computed(() => safeRedirect(route?.query?.redirect))
const redirectHint = computed(() => {
  const dest = redirectTarget.value
  if (!dest) return ''
  if (dest.startsWith('/play/')) return '登录后即可开始游玩，完成后将自动进入游戏'
  if (dest.startsWith('/join/') || dest.startsWith('/rooms')) return '登录后即可进入联机房间一起玩'
  if (dest.startsWith('/my')) return '登录后即可管理你上传的游戏'
  if (dest.startsWith('/admin')) return '请使用管理员账号登录'
  return '登录后将自动返回刚才的页面'
})

watch(
  registrationOpen,
  (open) => {
    if (!open && mode.value === 'register') {
      mode.value = 'login'
    }
  },
  { immediate: true },
)

const username = ref('')
const password = ref('')
const error = ref('')
const submitting = ref(false)

function switchMode(next) {
  mode.value = next
  error.value = ''
}

function formatAuthError(err) {
  const code = err?.code || err?.data?.code
  if (code === 'rate_limited' || err?.status === 429) {
    return '尝试次数过多，请稍后再试'
  }
  return err?.message || '操作失败，请稍后重试'
}

async function submit() {
  error.value = ''
  const name = username.value.trim()
  if (!name) {
    error.value = '请输入用户名'
    return
  }
  if (activeMode.value === 'register') {
    if (!USERNAME_RE.test(name)) {
      error.value = '用户名须为 3–32 位字母、数字、下划线或连字符（暂不支持中文）'
      return
    }
    if (password.value.length < 8 || password.value.trim().length === 0) {
      error.value = '密码至少 8 位，且不能全是空格'
      return
    }
  } else {
    if (!password.value) {
      error.value = '请输入密码'
      return
    }
  }

  submitting.value = true
  try {
    if (activeMode.value === 'login') await login(name, password.value)
    else await register(name, password.value)
    const dest = redirectTarget.value || '/'
    if (typeof router.replace === 'function') await router.replace(dest)
    else await router.push(dest)
  } catch (err) {
    error.value = formatAuthError(err)
  } finally {
    submitting.value = false
  }
}
</script>

<style scoped>
.auth-page {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 32px 20px;
}
.auth-card {
  width: 100%;
  max-width: 400px;
  padding: 30px 28px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-sm);
}

.auth-brand {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-bottom: 20px;
}
.auth-brand .orb-brand { width: 40px; height: 40px; font-size: 16px; }
.brand-text { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
.brand-name {
  margin: 0;
  font-size: 18px;
  font-weight: 600;
  color: var(--text-primary);
  letter-spacing: -0.01em;
}
.brand-sub {
  margin: 0;
  font-size: 13px;
  color: var(--text-tertiary);
}

.redirect-hint {
  margin: 0 0 16px;
  padding: 9px 12px;
  border-radius: var(--r-sm);
  background: var(--accent-soft);
  color: var(--text-primary);
  border: 1px solid color-mix(in srgb, var(--accent) 30%, transparent);
  font-size: 13px;
  line-height: 1.45;
}

.auth-seg { display: flex; width: 100%; margin-bottom: 20px; }
.auth-seg .seg-btn { flex: 1; height: 32px; }

.auth-form { display: flex; flex-direction: column; gap: 14px; }
.field-hint {
  margin: 5px 0 0;
  font-size: 12px;
  color: var(--text-tertiary);
  line-height: 1.4;
}
.err {
  padding: 9px 12px;
  border-radius: var(--r-sm);
  background: color-mix(in srgb, var(--error) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--error) 35%, transparent);
  color: var(--error-text, var(--error));
  font-size: 13px;
}
.btn-submit { width: 100%; margin-top: 4px; }

.foot-tip {
  text-align: center;
  margin: 18px 0 0;
  font-size: 13px;
  color: var(--text-tertiary);
}
.foot-tip a { color: var(--accent); font-weight: 500; }
.foot-tip a:hover { color: var(--accent-hover); }
</style>
