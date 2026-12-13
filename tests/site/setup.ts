import { disableAutoUnmount, enableAutoUnmount } from '@vue/test-utils'
import { disposeMdItInstance }                   from 'vitepress'

// Without isolation a worker keeps every module a mocking file evaluated, the
// auto-unmount hook, the VitePress renderer, and a file's last spies and stubs
// until the next test starts, so each file ends by clearing all of them.
disableAutoUnmount()
enableAutoUnmount(afterEach)
afterAll(() => {
  disableAutoUnmount()
  disposeMdItInstance()
  vi.restoreAllMocks()
  vi.unstubAllEnvs()
  vi.unstubAllGlobals()
  vi.resetModules()
})
