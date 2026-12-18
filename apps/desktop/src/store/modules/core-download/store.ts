        if (current && taskIdentity(current) === taskIdentity(pending)) {
          this.hideProgress()
          await queryClient.invalidateQueries({ queryKey: queryKeys.cores })
          invalidated = true
          const finished = this.task
          if (!finished || taskIdentity(finished) !== taskIdentity(pending))
            return false
          this.task = { ...finished, coreId: core.id, status: 'success', percentage: 100 }
          this.presentDownloaded()
        }
      }
      catch (error) {
        console.error('[CoreDownload] download failed:', error)
        const current = this.task
        if (current?.tag === pending.tag) {
          this.task = { ...current, status: 'failed', error: String(error) }
          this.hideProgress()
          this.presentFailure()
        }
      }
      finally {
        unlisten?.()
        if (!invalidated)
          await queryClient.invalidateQueries({ queryKey: queryKeys.cores })
      }
    },

    /** 下载完成的结果气泡：直接给出切换入口，免得用户回到面板里再找这一行 */
    presentDownloaded() {
      const current = this.task
      if (!current)
        return
      const { tag } = current
      toast(i18next.t('core.downloaded_toast', { version: current.version }), {
        variant: 'success',
        timeout: 10_000,
        actionProps: {
          children: i18next.t('core.download_switch'),
          onPress: () => void this.activate(tag),
        },
      })
    },

    presentFailure() {
      const current = this.task
      if (!current)
        return
      const { tag } = current
      toast(i18next.t('core.download_failed'), {
        variant: 'danger',
        timeout: 10_000,
        description: current.error,
        actionProps: {
          children: i18next.t('app.retry'),
          onPress: () => void this.retry(tag),
        },
      })
    },

    /** 切换到刚下载的核心并重启服务；重启失败由 harness 自身上报 */
    async activate(tag: string) {
      const current = this.task
      if (!current || taskIdentity(current) !== identity || current.status !== 'success')
        return false
      if (current.format !== setting.core_asar)
        return false
      this.task = { ...current, status: 'switching' }
      try {
        await invoke<HarnessCore>('set_active_core', { id: current.coreId })
      }
      catch (error) {
        console.error('[CoreDownload] switch failed:', error)
        this.task = { ...current, status: 'failed', error: String(error) }
        this.presentFailure()
        return
      }
      this.task = null
      // 不等待列表重拉：那个查询会走 GitHub，失败还要回退 git tags，让重启排在它后面
      // 等于把「已经切好了的核心」晾在旧服务上（与 config/core.tsx 的约定一致）。
      void queryClient.invalidateQueries({ queryKey: queryKeys.cores })
      await harness.restart()
    },
  },
})
