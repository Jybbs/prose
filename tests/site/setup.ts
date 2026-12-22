import { disableAutoUnmount, enableAutoUnmount } from '@vue/test-utils'
import { disposeMdItInstance } from 'vitepress'

// Without isolation a worker keeps every module a mocking file evaluated, the
// auto-unmount hook, the VitePress renderer, the URL hash a file wrote, and a
// file's last spies and stubs, so each file ends by clearing all of them.
disableAutoUnmount()
enableAutoUnmount(afterEach)
afterAll(() => {
  disableAutoUnmount()
  disposeMdItInstance()
  vi.restoreAllMocks()
  vi.unstubAllEnvs()
  vi.unstubAllGlobals()
  vi.resetModules()
  if (typeof window !== 'undefined') window.history.replaceState(null, '', window.location.pathname)
})
