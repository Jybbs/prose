import path from 'node:path'

import { configDefaults, defineConfig } from 'vitest/config'

import * as paths from './lib/shared/paths.ts'

const ROOT = path.resolve(import.meta.dirname, '../..')

/** The suite of the release scripts under `.github/scripts/`, which runs under Bun. */
export default defineConfig({
  cacheDir: paths.cacheDirFrom(ROOT, 'vitest-scripts'),
  test: {
    allowOnly: false,
    dir: path.join(ROOT, 'tests/scripts'),
    expect: { requireAssertions: true },
    forceRerunTriggers: [
      ...configDefaults.forceRerunTriggers,
      '**/.github/PULL_REQUEST_TEMPLATE.md',
      '**/.github/labels.toml',
      '**/.github/rulesets/*.json',
      '**/.github/settings.toml',
      '**/.mise/tasks/repo/release',
      '**/.mise/tasks/repo/rulesets.py',
      '**/crate/Cargo.toml'
    ],
    include: ['**/*.test.ts'],
    pool: 'threads',
    restoreMocks: true,
    root: ROOT,
    unstubEnvs: true,
    unstubGlobals: true
  }
})
