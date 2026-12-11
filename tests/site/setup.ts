import { disableAutoUnmount, enableAutoUnmount } from '@vue/test-utils'

// Without isolation a worker keeps every module a mocking file evaluated and
// the auto-unmount hook, so each file ends by clearing both.
disableAutoUnmount()
enableAutoUnmount(afterEach)
afterAll(() => {
  disableAutoUnmount()
  vi.resetModules()
})
