import { ref } from 'vue'
import {
  useSaveSlots,
  slotLabel,
  SRAM_SLOT,
  DEFAULT_MAX_STATE_BYTES,
  validateStateBytes,
} from './useSaveSlots.js'
import { useDialog, useToast } from './useDialog.js'
import { fmtTime } from '../utils/format.js'

const AUTO_SAVE_VISIBILITY_COOLDOWN_MS = 10_000

/**
 * 播放器存档流程编排（从 Player.vue 抽离，降低多分支合并冲突）。
 */
export function usePlayerSaves({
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
  showInlineToast,
}) {
  const dialog = useDialog()
  const toast = useToast()

  const busySaveSlot = ref(null)
  const resumePrompt = ref(null)
  let lastVisibilityAutoSaveAt = 0
  let resumePromptCheckedForKey = null

  function notify(msg, type = 'info') {
    if (type === 'error') toast.error(msg)
    else if (type === 'success') toast.success(msg)
    else toast.info(msg)
    const inFullscreen = typeof document !== 'undefined'
      && Boolean(document.fullscreenElement || document.webkitFullscreenElement)
    if (inFullscreen && typeof showInlineToast === 'function') {
      showInlineToast(msg)
    }
  }

  function currentMaxStateBytes() {
    const val = Number(settings?.value?.maxStateBytes)
    return Number.isFinite(val) && val > 0 ? Math.floor(val) : DEFAULT_MAX_STATE_BYTES
  }

  const saveManager = useSaveSlots({
    getIdentity: () => {
      const build = romMeta.value?.activeBuild
      if (
        !romMeta.value?.id ||
        !build?.id ||
        !build?.core?.artifactFingerprint ||
        !build?.contentManifestSha256
      ) {
        return null
      }
      return {
        userId: authUser?.value?.id ?? 'guest',
        romId: romMeta.value.id,
        buildId: build.id,
        coreArtifactFingerprint: build.core.artifactFingerprint,
        contentManifestSha256: build.contentManifestSha256,
      }
    },
    isAuthenticated: () => Boolean(isAuthed?.value),
    getMaxStateBytes: currentMaxStateBytes,
  })

  function triggerDownloadBlob(blob, filename) {
    const url = URL.createObjectURL(blob)
    const link = document.createElement('a')
    link.href = url
    link.download = filename
    document.body.append(link)
    link.click()
    link.remove()
    setTimeout(() => URL.revokeObjectURL(url), 1000)
  }

  async function captureCurrentStateBundle() {
    if (typeof portalRef.value?.saveStateBundle === 'function') {
      return portalRef.value.saveStateBundle()
    }
    const state = await portalRef.value?.saveState?.()
    return state ? { state, thumbnail: null } : null
  }

  async function syncDirtySram() {
    if (!booted.value || isGuestMode.value || applyingInput.value) return false
    const bytes = portalRef.value?.extractSram?.()
    if (!bytes) return false
    return saveManager.syncSramIfChanged(bytes)
  }

  function toggleSaveDrawer() {
    if (!canUseSaves.value) {
      notify('客人模式不支持存档', 'info')
      return
    }
    showSaves.value = !showSaves.value
    if (showSaves.value) {
      saveManager.refreshSlots()
      if (isAuthed?.value) saveManager.loadOtherVersionSaves()
    } else {
      refocusEmulatorCanvas?.()
    }
  }

  function dismissResumePrompt() {
    resumePrompt.value = null
  }

  async function checkResumePromptOnBoot() {
    if (!canUseSaves.value || isGuestMode.value || !romMeta.value?.id) return
    const buildId = romMeta.value?.activeBuild?.id
    const uid = authUser?.value?.id ?? 'guest'
    const key = `${uid}:${romMeta.value.id}:${buildId}`
    if (resumePromptCheckedForKey === key) return
    resumePromptCheckedForKey = key

    try {
      await saveManager.refreshSlots()
      const auto = saveManager.slots.value.find((s) => s.slot === 0 && s.exists && !s.pendingDelete)
      const latest = auto || [...saveManager.slots.value]
        .filter((s) => s.exists && !s.pendingDelete)
        .sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))[0]
      if (!latest) return
      resumePrompt.value = {
        slot: latest.slot,
        label: latest.label,
        updatedAt: latest.updatedAt,
        size: latest.size,
        source: latest.source,
        pendingSync: latest.pendingSync,
      }
    } catch {}
  }

  async function onResumeLastProgress() {
    const target = resumePrompt.value
    resumePrompt.value = null
    if (!target) return
    await onLoadFromSlot(target.slot)
  }

  async function offerLegacySaveImport() {
    if (isRoomMode.value || typeof window === 'undefined') return
    try {
      const legacyItems = await saveManager.findLegacyUnscopedSaves()
      for (const item of legacyItems) {
        const label = slotLabel(item.slot)
        const confirmed = await dialog.confirm({
          title: '发现旧版未归属存档',
          message: `检测到本机有一份旧版 ${label}（未区分账号），是否导入到当前账号与当前游戏版本？请确认它确实属于您本人和这个版本。`,
          confirmText: '确认导入',
          cancelText: '暂不导入',
        })
        await saveManager.resolveLegacyUnscopedSave(item, confirmed)
        if (confirmed) {
          notify(`已导入旧版${label}（未自动读档）`, 'success')
        }
      }
    } catch {}
  }

  async function onSaveToSlot(slot = saveManager.activeManualSlot.value, { confirmOverwrite = true } = {}) {
    if (!canUseSaves.value) {
      notify('客人模式不支持存档', 'info')
      return
    }
    if (!booted.value || applyingInput.value) {
      notify('游戏尚未就绪', 'info')
      return
    }
    if (busySaveSlot.value !== null) return

    const existingSlot = saveManager.slots.value.find((s) => s.slot === slot)
    if (existingSlot?.hasConflict) {
      showSaves.value = true
      notify(`${slotLabel(slot)} 存在版本冲突，请先在存档管理中选择保留哪一份`, 'error')
      return
    }

    if (confirmOverwrite && existingSlot?.exists && !existingSlot.pendingDelete) {
      const ok = await dialog.confirm({
        title: `覆盖${slotLabel(slot)}`,
        message: `该槽位已有存档（${fmtTime(existingSlot.updatedAt, { withSeconds: true })}），覆盖后原进度无法恢复，确定继续吗？`,
        confirmText: '确认覆盖',
        cancelText: '取消',
        danger: true,
      })
      if (!ok) {
        refocusEmulatorCanvas?.()
        return
      }
    }

    busySaveSlot.value = slot
    try {
      await syncDirtySram().catch(() => {})
      const bundle = await captureCurrentStateBundle()
      if (!bundle?.state) {
        notify('存档失败', 'error')
        return
      }
      const res = await saveManager.saveToSlot(slot, bundle)
      dismissResumePrompt()
      if (res.conflict) {
        showSaves.value = true
        notify(`${slotLabel(slot)} 在云端有更新版本，两份均已保留，请选择要保留哪一份`, 'error')
      } else if (res.rejected) {
        notify(res.errorMessage || `云端拒收存档，已仅保存至本地`, 'error')
      } else if (res.warning) {
        notify(res.warning, 'info')
      } else if (res.source === 'cloud') {
        notify(`已存入${slotLabel(slot)}（云端）`, 'success')
      } else if (res.pendingSync) {
        notify(`网络异常，已存入${slotLabel(slot)}（本地待同步）`, 'info')
      } else {
        notify(`已存入${slotLabel(slot)}（本地）`, 'success')
      }
    } catch (err) {
      console.warn('[saves] save failed', err)
      notify(err?.message || '存档失败', 'error')
    } finally {
      busySaveSlot.value = null
      refocusEmulatorCanvas?.()
    }
  }

  async function onLoadFromSlot(slot) {
    if (!canUseSaves.value) {
      notify('客人模式不支持读档', 'info')
      return
    }
    if (!booted.value || applyingInput.value) {
      notify('游戏尚未就绪', 'info')
      return
    }
    if (busySaveSlot.value !== null) return
    busySaveSlot.value = slot
    try {
      await syncDirtySram().catch(() => {})
      const loaded = await saveManager.loadFromSlot(slot)
      if (!loaded?.blob) {
        notify('该槽位无存档', 'info')
        return
      }
      await portalRef.value?.loadState?.(loaded.blob)
      saveManager.markStateLoaded(slot)
      dismissResumePrompt()
      const suffix = loaded.source === 'cloud'
        ? '云端'
        : (loaded.pendingSync ? '本地待同步' : '本地')
      notify(`已读取${slotLabel(slot)}（${suffix}）`, 'success')
      if (saveManager.sramGuard.value.active) {
        notify('已暂停游戏内存档自动覆盖，以免旧存档覆盖更新进度', 'info')
      }
    } catch (err) {
      console.warn('[saves] load failed', err)
      notify(err?.message || '读档失败', 'error')
    } finally {
      busySaveSlot.value = null
      refocusEmulatorCanvas?.()
    }
  }

  async function onQuickLoad() {
    if (!canUseSaves.value) {
      notify('客人模式不支持读档', 'info')
      return
    }
    if (!romMeta.value || !booted.value || applyingInput.value || busySaveSlot.value !== null) return
    busySaveSlot.value = -99
    try {
      await syncDirtySram().catch(() => {})
      const loaded = await saveManager.quickLoadLatest()
      if (!loaded?.blob) {
        notify('无存档', 'info')
        return
      }
      await portalRef.value?.loadState?.(loaded.blob)
      saveManager.markStateLoaded(loaded.slot)
      dismissResumePrompt()
      notify(`已读取${slotLabel(loaded.slot)}（${loaded.source === 'cloud' ? '云端' : '本地'}）`, 'success')
      if (saveManager.sramGuard.value.active) {
        notify('已暂停游戏内存档自动覆盖，以免旧存档覆盖更新进度', 'info')
      }
    } catch (err) {
      console.warn('[saves] quick load failed', err)
      notify('读档失败', 'error')
    } finally {
      busySaveSlot.value = null
      refocusEmulatorCanvas?.()
    }
  }

  async function onDeleteSlot(slot) {
    if (!canUseSaves.value || busySaveSlot.value !== null) return
    const existing = saveManager.slots.value.find((s) => s.slot === slot)
    const ok = await dialog.confirm({
      title: `删除${slotLabel(slot)}`,
      message: existing?.exists
        ? `确定删除${slotLabel(slot)}（${fmtTime(existing.updatedAt, { withSeconds: true })}）吗？删除后无法恢复。`
        : `确定删除${slotLabel(slot)}吗？`,
      confirmText: '确认删除',
      cancelText: '取消',
      danger: true,
    })
    if (!ok) {
      refocusEmulatorCanvas?.()
      return
    }
    busySaveSlot.value = slot
    try {
      const res = await saveManager.deleteSlot(slot)
      if (res?.conflict) {
        showSaves.value = true
        notify('云端存档已在其他设备更新，请确认后再删除', 'error')
      } else if (res?.pendingDelete) {
        notify(res.errorMessage || '当前离线，已标记待删除，恢复联网后同步至云端', 'info')
      } else {
        notify(`已删除${slotLabel(slot)}`, 'success')
      }
    } catch (err) {
      notify(err?.message || '删除存档失败', 'error')
    } finally {
      busySaveSlot.value = null
      refocusEmulatorCanvas?.()
    }
  }

  async function onExportSlot(slot) {
    if (!canUseSaves.value || busySaveSlot.value !== null) return
    busySaveSlot.value = slot
    try {
      const loaded = await saveManager.loadFromSlot(slot)
      if (!loaded?.blob) {
        notify('该槽位无存档', 'info')
        return
      }
      const setName = romMeta.value?.setNameNormalized || romMeta.value?.id || 'rom'
      const buildId = romMeta.value?.activeBuild?.id || 'build'
      triggerDownloadBlob(loaded.blob, `${setName}-b${buildId}-slot${slot}.state`)
      notify(`已导出${slotLabel(slot)}`, 'success')
    } catch (err) {
      notify(err?.message || '导出失败', 'error')
    } finally {
      busySaveSlot.value = null
      refocusEmulatorCanvas?.()
    }
  }

  async function onExportConflictLocal(slot) {
    const entry = saveManager.conflicts.value[slot]
    const bytes = entry?.localRecord?.bytes
    if (!bytes?.byteLength) {
      notify('没有可导出的本地备份', 'info')
      return
    }
    const setName = romMeta.value?.setNameNormalized || romMeta.value?.id || 'rom'
    const buildId = romMeta.value?.activeBuild?.id || 'build'
    const ext = slot === SRAM_SLOT ? 'srm' : 'state'
    triggerDownloadBlob(
      new Blob([bytes], { type: 'application/octet-stream' }),
      `${setName}-b${buildId}-${slot === SRAM_SLOT ? 'sram' : `slot${slot}`}-local.${ext}`,
    )
    notify(`已导出本地${slotLabel(slot)}备份`, 'success')
  }

  async function onImportSlotFile({ slot, file }) {
    if (!canUseSaves.value || !file || busySaveSlot.value !== null || applyingInput.value) return
    busySaveSlot.value = slot
    try {
      const buf = await file.arrayBuffer()
      const bytes = new Uint8Array(buf)
      const validation = validateStateBytes(bytes, currentMaxStateBytes(), { strict: true })
      if (!validation.valid) {
        await dialog.alert({
          title: '无法导入存档',
          message: validation.message,
        })
        return
      }

      const existing = saveManager.slots.value.find((s) => s.slot === slot)
      if (existing?.exists && !existing.pendingDelete) {
        const ok = await dialog.confirm({
          title: `覆盖${slotLabel(slot)}`,
          message: `确定将「${file.name || '存档文件'}」导入并覆盖${slotLabel(slot)}吗？原存档将被替换。`,
          confirmText: '确认导入覆盖',
          cancelText: '取消',
          danger: true,
        })
        if (!ok) return
      }

      const blob = new Blob([bytes], { type: 'application/octet-stream' })
      // Try loading BEFORE writing to cloud/local so obvious load failures never clobber valid saves
      if (booted.value) {
        await syncDirtySram().catch(() => {})
        await portalRef.value?.loadState?.(blob)
      }

      const res = await saveManager.saveToSlot(slot, { state: blob, thumbnail: null })
      saveManager.markStateLoaded(slot)
      dismissResumePrompt()
      if (res.conflict) {
        showSaves.value = true
        notify('导入已保存至本地，但与云端版本冲突，请选择保留哪一份', 'error')
      } else if (res.rejected) {
        notify(res.errorMessage || '云端拒收此存档，已仅保存在本地', 'error')
      } else if (res.source === 'cloud') {
        notify(`已导入并加载至${slotLabel(slot)}（云端）`, 'success')
      } else {
        notify(`已导入并加载至${slotLabel(slot)}（本地待同步）`, 'info')
      }
    } catch (err) {
      notify(err?.message || '导入存档失败', 'error')
    } finally {
      busySaveSlot.value = null
      refocusEmulatorCanvas?.()
    }
  }

  async function onResolveConflict(slot, choice) {
    if (choice === 'export') {
      await onExportConflictLocal(slot)
      return
    }
    if (choice === 'cloud') {
      const ok = await dialog.confirm({
        title: '保留云端版本',
        message: `确定放弃本地未同步的${slotLabel(slot)}，并采用云端版本吗？建议先导出本地备份。`,
        confirmText: '保留云端',
        cancelText: '取消',
        danger: true,
      })
      if (!ok) return
    }
    try {
      const res = await saveManager.resolveConflict(slot, choice)
      if (res.ok) {
        notify(choice === 'local' ? `已保留本地 ${slotLabel(slot)} 并同步` : `已采用云端 ${slotLabel(slot)}`, 'success')
      } else {
        notify('处理冲突失败，请稍后重试', 'error')
      }
    } catch (err) {
      notify(err?.message || '处理冲突失败', 'error')
    }
  }

  async function onSyncPendingSlots() {
    if (!isAuthed?.value) {
      notify('请先登录后再同步至云端', 'info')
      return
    }
    const res = await saveManager.syncPendingSlots()
    if (res.conflicts > 0) {
      notify(`同步完成：${res.synced} 项成功，${res.conflicts} 项有冲突待处理`, 'error')
    } else if (res.failed > 0) {
      notify(`同步完成：${res.synced} 项成功，${res.failed} 项失败`, 'error')
    } else if (res.synced > 0) {
      notify(`已同步 ${res.synced} 项待上传存档`, 'success')
    } else {
      notify('所有存档已与云端同步', 'info')
    }
  }

  async function onAcceptSramOverwrite() {
    const ok = await dialog.confirm({
      title: '更新游戏内存档',
      message: '确定用当前游戏内的进度覆盖云端游戏内存档吗？',
      confirmText: '确认覆盖',
      cancelText: '取消',
      danger: true,
    })
    if (!ok) return
    const updated = await saveManager.acceptSramOverwrite()
    if (updated) notify('已更新游戏内存档', 'success')
  }

  function onRejectSramOverwrite() {
    saveManager.rejectSramOverwrite()
    notify('已保留原有游戏内存档', 'info')
  }

  async function onExportOtherSave(saveItem) {
    try {
      const blob = await saveManager.downloadOtherSave(saveItem)
      if (!blob) {
        notify('存档文件不存在', 'error')
        return
      }
      const setName = romMeta.value?.setNameNormalized || saveItem.romId || 'rom'
      triggerDownloadBlob(blob, `${setName}-b${saveItem.romBuildId}-slot${saveItem.slot}.state`)
      notify(`已导出其他版本存档（${slotLabel(saveItem.slot)}）`, 'success')
    } catch (err) {
      notify(err?.message || '导出失败', 'error')
    }
  }

  async function onDeleteOtherSave(saveItem) {
    const ok = await dialog.confirm({
      title: '删除其他版本存档',
      message: `确定删除旧版本（构建 #${saveItem.romBuildId}）的${slotLabel(saveItem.slot)}吗？删除后无法恢复。`,
      confirmText: '确认删除',
      cancelText: '取消',
      danger: true,
    })
    if (!ok) return
    try {
      await saveManager.deleteOtherSave(saveItem)
      notify('已删除旧版本存档', 'success')
    } catch (err) {
      notify(err?.message || '删除失败', 'error')
    }
  }

  async function flushProgressBeforeExit() {
    if (!booted.value || isGuestMode.value || applyingInput.value) return
    const task = (async () => {
      await syncDirtySram().catch(() => {})
      if (canUseSaves.value && saveManager.autoSaveOnExit.value) {
        const bundle = await captureCurrentStateBundle().catch(() => null)
        if (bundle?.state) {
          await saveManager.saveToSlot(0, bundle).catch(() => {})
        }
      }
    })()
    await Promise.race([
      task,
      new Promise((resolve) => setTimeout(resolve, 1500)),
    ])
  }

  function onVisibilityHidden() {
    syncDirtySram().catch(() => {})
    if (!canUseSaves.value || !saveManager.autoSaveOnExit.value) return
    if (!booted.value || isGuestMode.value || applyingInput.value || busySaveSlot.value !== null) return
    const now = Date.now()
    if (now - lastVisibilityAutoSaveAt < AUTO_SAVE_VISIBILITY_COOLDOWN_MS) return
    lastVisibilityAutoSaveAt = now
    captureCurrentStateBundle()
      .then((bundle) => {
        if (bundle?.state) {
          return saveManager.saveToSlot(0, bundle)
        }
        return null
      })
      .catch(() => {})
  }

  function onPageHide() {
    const bytes = portalRef.value?.extractSram?.()
    if (bytes) {
      saveManager.flushSramKeepalive(bytes)
    }
  }

  function resetForRomChange() {
    resumePrompt.value = null
    resumePromptCheckedForKey = null
  }

  return {
    saveManager,
    busySaveSlot,
    resumePrompt,
    syncDirtySram,
    captureCurrentStateBundle,
    toggleSaveDrawer,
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
    onVisibilityHidden,
    onPageHide,
    resetForRomChange,
  }
}
