import { disableAutoUnmount, enableAutoUnmount } from '@vue/test-utils'
import { disposeMdItInstance }                   from 'vitepress'

// Without isolation a worker keeps every module a mocking file evaluated, the
// auto-unmount hook, and the VitePress renderer, and a file's last stubs stay until the next test starts, so
// each file ends by clearing all of them.
disableAutoUnmount()
enableAutoUnmount(afterEach)
afterAll(() => {
  disableAutoUnmount()
  disposeMdItInstance()
  vi.unstubAllEnvs()
  vi.unstubAllGlobals()
  vi.resetModules()
})
