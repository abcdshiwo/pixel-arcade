<template>
  <nav v-if="total > 0" class="adm-pager" :aria-label="label">
    <div class="adm-pager-info">
      共 <strong class="mono">{{ total }}</strong> 条 · 第 <strong class="mono">{{ page }}</strong> / <strong class="mono">{{ totalPages }}</strong> 页
    </div>
    <div class="adm-pager-btns">
      <button
        type="button"
        class="btn btn-sm adm-pager-btn"
        :disabled="loading || page <= 1"
        @click="$emit('change', page - 1)"
      >
        上一页
      </button>
      <button
        type="button"
        class="btn btn-sm adm-pager-btn"
        :disabled="loading || !hasMore && page >= totalPages"
        @click="$emit('change', page + 1)"
      >
        下一页
      </button>
    </div>
  </nav>
</template>

<script setup>
import { computed } from 'vue'

const props = defineProps({
  total: { type: Number, default: 0 },
  page: { type: Number, default: 1 },
  limit: { type: Number, default: 20 },
  hasMore: { type: Boolean, default: false },
  loading: { type: Boolean, default: false },
  label: { type: String, default: '分页导航' },
})

defineEmits(['change'])

const totalPages = computed(() => Math.max(1, Math.ceil(props.total / Math.max(1, props.limit))))
</script>

<style scoped>
.adm-pager {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding-top: 16px;
  margin-top: 12px;
  border-top: 1px solid var(--border);
  flex-wrap: wrap;
}
.adm-pager-info {
  font-size: 13px;
  color: var(--text-secondary);
}
.adm-pager-info strong {
  color: var(--text-primary);
  font-weight: 600;
}
.adm-pager-btns {
  display: flex;
  gap: 8px;
}
@media (max-width: 768px), (pointer: coarse) {
  .adm-pager-btn {
    min-height: 44px;
    padding: 0 16px;
  }
}
</style>
