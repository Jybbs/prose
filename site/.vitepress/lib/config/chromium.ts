import { execFile } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { promisify } from 'node:util'

const run = promisify(execFile)

// Use the revision installed from the site lock for every Chromium client.
export function chromiumSession() {
  const session = ['--session', `prose-${randomUUID()}`]
  // Chromium appends a profile directory and SingletonSocket to TMPDIR.
  // A nested runner directory can exceed Linux's Unix socket path limit.
  const env = process.platform === 'linux' ? { ...process.env, TMPDIR: '/tmp' } : process.env
  const command = async (...args: string[]) => {
    const { stdout } = await run('agent-browser', [...session, ...args], { env })
    return stdout.trim()
  }
  return {
    async close() {
      await command('close')
    },
    async open(url: string) {
      const shell = process.env.PROSE_CHROMIUM
      if (!shell) throw new Error('Missing the pinned Chromium headless shell')
      await command('--executable-path', shell, '--args', '--mute-audio', 'open', url)
    },
    endpoint: () => command('get', 'cdp-url'),
    async viewport(width: number, height: number) {
      await command('set', 'viewport', String(width), String(height))
    }
  }
}
