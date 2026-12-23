import { beforeEach, expect, it, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  toast: vi.fn(),
  launchAndWait: vi.fn(async () => {}),
  listenInstallProgress: vi.fn(async () => () => {}),
  prepareInstall: vi.fn(),
  fail: vi.fn(),
  setting: { core_asar: true },
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: mocks.invoke }))
vi.mock('i18next', () => ({
  default: { t: (key: string) => key },
  t: (key: string, options?: { tag?: string }) => options?.tag === undefined ? key : `${key}:${options.tag}`,
}))
vi.mock('@/utils/toast', () => ({ toast: Object.assign(mocks.toast, { clear: vi.fn() }) }))
function mockBackend(checkResult: unknown) {
  mocks.invoke.mockImplementation(async (command: string) => command === 'get_core_asar' ? mocks.setting.core_asar : checkResult)
}
vi.mock('../harness', () => ({
  harness: {
    $state: {},
    listenInstallProgress: mocks.listenInstallProgress,
    prepareInstall: mocks.prepareInstall,
    launchAndWait: mocks.launchAndWait,
    fail: mocks.fail,
    status: 'ready',
  },
}))

const UPDATE = { version: '0.2.2-rc.3' }

let harnessUpdater: (typeof import('./store'))['harnessUpdater']

beforeEach(async () => {
  vi.resetModules()
  mocks.invoke.mockReset()
  mocks.toast.mockReset()
  mocks.setting.core_asar = true
  ;({ harnessUpdater } = await import('./store'))
})

it('keeps the discovered update so the shell can render a prompt', async () => {
  mockBackend(UPDATE)
  await harnessUpdater.checkForUpdate()
  expect(mocks.invoke).toHaveBeenNthCalledWith(1, 'check_dsh_update')
  expect(mocks.invoke).toHaveBeenNthCalledWith(2, 'get_core_asar')
  expect(harnessUpdater.updateInfo).toEqual(UPDATE)
})

it('clears a stale prompt when the backend reports no update', async () => {
  harnessUpdater.updateInfo = UPDATE
  mockBackend(null)
  await harnessUpdater.checkForUpdate()
  expect(harnessUpdater.updateInfo).toBeNull()
})

it('keeps the failed check observable instead of throwing into the caller', async () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
  mocks.invoke.mockRejectedValue(new Error('DSH_ATOM: connection refused'))
  await expect(harnessUpdater.checkForUpdate()).resolves.toBeUndefined()
  expect(warn).toHaveBeenCalledWith('[Harness] update check skipped:', expect.any(Error))
  warn.mockRestore()
})

it('renders the prompt with the version and replays the update action', async () => {
  mockBackend(UPDATE)
  await harnessUpdater.checkForUpdate()
  const onUpdate = vi.fn()
  harnessUpdater.showToast(onUpdate)
  expect(mocks.toast).toHaveBeenCalledTimes(1)
  const [message, options] = mocks.toast.mock.calls[0] as [string, { actionProps: { onPress: () => void } }]
  expect(message).toBe('update.available:0.2.2-rc.3')
  options.actionProps.onPress()
  expect(onUpdate).toHaveBeenCalledTimes(1)
})

it('keeps the prompt reference stable while the same version keeps coming back', async () => {
  mockBackend(UPDATE)
  await harnessUpdater.checkForUpdate()
  const announced = harnessUpdater.updateInfo
  await harnessUpdater.checkForUpdate()
  harnessUpdater.showToast(() => {})
  await harnessUpdater.checkForUpdate()
  // 定时复查每轮都会拿到内容相同的新对象；引用不变，界面层才不会重复弹提示
  expect(harnessUpdater.updateInfo).toBe(announced)
  expect(mocks.toast).toHaveBeenCalledTimes(1)
})

it('surfaces a newer release after the announced one', async () => {
  mockBackend(UPDATE)
  await harnessUpdater.checkForUpdate()
  const announced = harnessUpdater.updateInfo
  const newer = { version: '0.2.2-rc.4' }
  mockBackend(newer)
  await harnessUpdater.checkForUpdate()
  expect(harnessUpdater.updateInfo).not.toBe(announced)
  expect(harnessUpdater.updateInfo).toEqual(newer)
})

it('discards a stale update prompt after the core channel changes', async () => {
  mockBackend(UPDATE)
  await harnessUpdater.checkForUpdate()
  mocks.setting.core_asar = false
  mockBackend(null)

  expect(await harnessUpdater.handleUpdate()).toBe(false)
  expect(mocks.invoke).toHaveBeenCalledWith('check_dsh_update')
  expect(mocks.invoke).not.toHaveBeenCalledWith('install_dependencies')
  expect(harnessUpdater.updateInfo).toBeNull()
})

it('ignores a second click while the first update is still checking the core format', async () => {
  let releaseCoreFormat = () => {}
  mocks.invoke.mockImplementation((command: string) => {
    if (command === 'get_core_asar') {
      return new Promise((resolve) => {
        releaseCoreFormat = () => {
          resolve(true)
        }
      })
    }
    if (command === 'install_dependencies')
      return Promise.resolve(true)
    return Promise.resolve(null)
  })
  mocks.listenInstallProgress.mockClear()
  harnessUpdater.updateInfo = UPDATE
  const first = harnessUpdater.handleUpdate()
  expect(await harnessUpdater.handleUpdate()).toBe(false)
  releaseCoreFormat()
  expect(await first).toBe(true)
  expect(mocks.invoke).toHaveBeenCalledTimes(2)
  expect(mocks.invoke).toHaveBeenNthCalledWith(1, 'get_core_asar')
  expect(mocks.invoke).toHaveBeenNthCalledWith(2, 'install_dependencies')
  expect(mocks.listenInstallProgress).toHaveBeenCalledTimes(1)
  expect(harnessUpdater.updating).toBe(false)
})
