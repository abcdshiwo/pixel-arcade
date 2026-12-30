<template>
  <section class="stats-wrap" aria-label="站点概览统计">
    <div v-if="error && !hideError" class="stats-error" role="alert" data-testid="admin-stats-error">
      <span>概览统计加载失败：{{ error }}</span>
      <button type="button" class="btn btn-sm stats-retry-btn" @click="$emit('retry')">重试</button>
    </div>

    <div class="stats-row" :aria-busy="loading ? 'true' : 'false'">
      <div class="stat-card" data-testid="admin-stat-users">
        <span class="stat-icon icon-blue" aria-hidden="true">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>
        </span>
        <div class="stat-body">
          <div class="stat-label">活跃用户</div>
          <div v-if="loading && !stats" class="skeleton stat-skel"></div>
          <div v-else class="stat-value">{{ displayNum(stats?.userCount) }}</div>
          <div v-if="stats" class="stat-sub">
            管理员 {{ stats.adminCount ?? 0 }} · 已禁用 {{ stats.disabledUserCount ?? 0 }}
          </div>
        </div>
      </div>

      <div class="stat-card" data-testid="admin-stat-roms">
        <span class="stat-icon icon-orange" aria-hidden="true">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 10h18"/><circle cx="8" cy="15" r="1"/><circle cx="16" cy="15" r="1"/></svg>
        </span>
        <div class="stat-body">
          <div class="stat-label">在架游戏</div>
          <div v-if="loading && !stats" class="skeleton stat-skel"></div>
          <div v-else class="stat-value">{{ displayNum(stats?.romCount) }}</div>
          <div v-if="stats" class="stat-sub">公开 {{ stats.publicRomCount ?? 0 }}</div>
        </div>
      </div>

      <div class="stat-card" data-testid="admin-stat-rooms">
        <span class="stat-icon icon-green" aria-hidden="true">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg>
        </span>
        <div class="stat-body">
          <div class="stat-label">活跃房间</div>
          <div v-if="loading && !stats" class="skeleton stat-skel"></div>
          <div v-else class="stat-value">{{ displayNum(stats?.activeRoomCount) }}</div>
          <div v-if="stats" class="stat-sub">实时在线 {{ stats.onlineRoomCount ?? 0 }}</div>
        </div>
      </div>

      <div class="stat-card" data-testid="admin-stat-storage">
        <span class="stat-icon icon-purple" aria-hidden="true">
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M21 12c0 1.66-4 3-9 3s-9-1.34-9-3"/><path d="M3 5v14c0 1.66 4 3 9 3s9-1.34 9-3V5"/></svg>
        </span>
        <div class="stat-body">
          <div class="stat-label">已用空间</div>
          <div v-if="loading && !stats" class="skeleton stat-skel"></div>
          <div v-else class="stat-value stat-value-size">{{ stats ? fmtSize(stats.totalUsedBytes) : '—' }}</div>
          <div v-if="stats" class="stat-sub">云端存档 {{ stats.saveCount ?? 0 }}</div>
        </div>
      </div>
    </div>
  </section>
</template>

<script setup>
import { fmtSize } from '../../utils/format.js'

defineProps({
  stats: { type: Object, default: null },
  loading: { type: Boolean, default: false },
  error: { type: String, default: '' },
  hideError: { type: Boolean, default: false },
})

defineEmits(['retry'])

function displayNum(val) {
  return val === null || val === undefined ? '—' : val
}
</script>

<style scoped>
.stats-wrap {
  margin-bottom: 20px;
}
.stats-error {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 14px;
  margin-bottom: 12px;
  border-radius: var(--r-md);
  border: 1px solid color-mix(in srgb, var(--error) 35%, var(--border));
  background: color-mix(in srgb, var(--error) 10%, var(--bg-1));
  color: var(--error-text);
  font-size: 13px;
  flex-wrap: wrap;
}
.stats-row {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 12px;
}
.stat-card {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 14px 16px;
  background: var(--bg-1);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-xs);
  min-width: 0;
}
.stat-icon {
  width: 40px;
  height: 40px;
  border-radius: var(--r-md);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}
.icon-blue   { background: color-mix(in srgb, var(--sys-blue) 14%, transparent);   color: #1D4ED8; }
.icon-orange { background: color-mix(in srgb, var(--sys-orange) 14%, transparent); color: var(--warn-text); }
.icon-green  { background: color-mix(in srgb, var(--sys-green) 14%, transparent);  color: var(--success-text); }
.icon-purple { background: color-mix(in srgb, var(--sys-purple) 14%, transparent); color: #6D28D9; }
:global(html[data-theme="dark"]) .icon-blue   { color: #93C5FD; }
:global(html[data-theme="dark"]) .icon-purple { color: #C4B5FD; }

.stat-body { min-width: 0; flex: 1; }
.stat-label { font-size: 12px; color: var(--text-secondary); margin-bottom: 2px; }
.stat-value {
  font-size: 22px;
  font-weight: 600;
  letter-spacing: -0.01em;
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
  line-height: 1.2;
}
.stat-value-size {
  font-size: 19px;
}
.stat-sub {
  margin-top: 2px;
  font-size: 12px;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.stat-skel {
  height: 24px;
  width: 64px;
  margin-top: 2px;
}

@media (max-width: 900px) {
  .stats-row { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (max-width: 480px) {
  .stat-card { padding: 12px; gap: 10px; align-items: flex-start; }
  .stat-icon { width: 34px; height: 34px; margin-top: 2px; }
  .stat-value { font-size: 19px; }
  .stat-value-size { font-size: 16px; }
  .stat-sub { white-space: normal; overflow-wrap: anywhere; line-height: 1.3; }
}
@media (max-width: 768px), (pointer: coarse) {
  .stats-retry-btn { min-height: 44px; padding: 0 14px; }
}
</style>
