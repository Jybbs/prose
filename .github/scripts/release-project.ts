/**
 * What this repository sets for `release.ts`, whose run it starts: the version
 * `crate/Cargo.toml` names on `main`, the form a version takes and the bare tag
 * it carries, the draft workflow and its name, whether Dependabot alerts are
 * read, the comparison of GitHub with the tracked settings, the runs and the
 * install that confirm a release, the releases a run reads, the milestone each
 * minor line closes, and the words and command of the pull request that numbers
 * the next release, which merges on its own.
 */
import { join } from 'node:path'

import { $ } from 'bun'

import { type Gh, answerOf, ghOf, jsonOf, notFound, outputOf } from './gh.ts'
import * as release from './release.ts'

/**
 * One call `repo:rulesets` sends: its endpoint, its method, and its body, or
 * no body where the method alone turns a toggle on or off.
 */
type Call = [endpoint: string, method: string, body: Record<string, unknown> | null]

/**
 * What the tracked files declare GitHub holds, as `repo:rulesets` reads them.
 */
interface Declared {
  calls: Call[]
  rulesets: Named[]
}

/**
 * A label as the registry declares it and as `gh label list` prints it.
 */
interface Label {
  color: string
  description: string
}

/**
 * A ruleset, by the name that pairs a declared one with its live copy.
 */
interface Named {
  name: string
}

/**
 * A workflow run as `gh run list` prints it.
 */
interface Run {
  conclusion: string
  createdAt: string
  databaseId: number
  status: string
  url: string
}

/**
 * The repository as `gh api` addresses it.
 */
const REPOSITORY = 'repos/{owner}/{repo}'

const INDEX = 'https://pypi.org/simple'
const LABELS = '.github/labels.toml'
const PACKAGE = 'prose-formatter'
const RULESETS = '.github/rulesets'
const SETTINGS = '.github/settings.toml'
const TASK = '.mise/tasks/repo/rulesets.py'

/**
 * Whether `live` holds everything `declared` names, reading each table key by
 * key and every other value whole.
 */
const holds = (live: unknown, declared: unknown): boolean =>
  declared !== null && typeof declared === 'object' && !Array.isArray(declared)
    ? Object.entries(declared).every(([key, value]) =>
        holds((live as Record<string, unknown> | undefined)?.[key], value)
      )
    : Bun.deepEquals(live, declared)

/**
 * What GitHub answers at `endpoint`, an empty table for an answer with no body,
 * or nothing for a 404.
 */
const liveOf = async (gh: Gh, endpoint: string) => {
  const args = ['api', endpoint]
  const answer = await gh(args)
  if (answer.code && notFound(answer.stderr)) return
  const body = outputOf(answer, ['gh', ...args]).trim()
  return (body ? JSON.parse(body) : {}) as Record<string, unknown>
}

/**
 * Each way GitHub differs from the call that would set it.
 */
const callProblems = async (gh: Gh, [endpoint, method, body]: Call) => {
  const live = await liveOf(gh, endpoint)
  const setting = endpoint.replace(`${REPOSITORY}/`, '')
  if (!body) {
    const on = live !== undefined && live['enabled'] !== false
    return on === (method === 'PUT') ? [] : [`${setting} on GitHub differs from ${SETTINGS}`]
  }
  if (endpoint.endsWith('/topics')) {
    const same = Bun.deepEquals(new Set(live?.['names'] as string[]), new Set(body['names'] as string[]))
    return same ? [] : ['the topics on GitHub differ from crate/pyproject.toml']
  }
  const where = endpoint === REPOSITORY ? 'repository' : setting
  return Object.entries(body)
    .filter(([key, value]) => !holds(live?.[key], value))
    .map(([key]) => `${key} of ${where} on GitHub differs from the tracked files`)
}

/**
 * Each declared ruleset missing or different on GitHub, and each live one no
 * file declares.
 */
const rulesetProblems = async (gh: Gh, declared: Named[]) => {
  const listed = await jsonOf<{ id: number }[]>(gh, ['api', `${REPOSITORY}/rulesets?includes_parents=false`])
  const live = await Promise.all(listed.map(({ id }) => jsonOf<Named>(gh, ['api', `${REPOSITORY}/rulesets/${id}`])))
  return [
    ...declared.flatMap(ruleset => {
      const found = live.find(({ name }) => name === ruleset.name)
      if (!found) return [`the ruleset ${ruleset.name} is not on GitHub`]
      const same = Object.entries(ruleset).every(([key, value]) => Bun.deepEquals(found[key as keyof Named], value))
      return same ? [] : [`the ruleset ${ruleset.name} on GitHub differs from ${RULESETS}`]
    }),
    ...live
      .filter(({ name }) => !declared.some(ruleset => ruleset.name === name))
      .map(({ name }) => `the ruleset ${name} on GitHub is missing from ${RULESETS}`)
  ]
}

/**
 * Each label the registry declares that is missing or different on GitHub, and
 * each live label it omits.
 */
const labelProblems = async (gh: Gh, root: string) => {
  const registry = Bun.TOML.parse(await Bun.file(join(root, LABELS)).text()) as { labels: Record<string, Label> }
  const args = ['label', 'list', '--json', 'name,color,description', '--limit', '1000']
  const live = await jsonOf<(Label & Named)[]>(gh, args)
  return [
    ...Object.entries(registry.labels).flatMap(([name, { color, description }]) => {
      const found = live.find(label => label.name === name)
      if (!found) return [`the label ${name} is not on GitHub`]
      const same = found.color === color && found.description === description
      return same ? [] : [`the label ${name} on GitHub differs from ${LABELS}`]
    }),
    ...live
      .filter(({ name }) => !(name in registry.labels))
      .map(({ name }) => `the label ${name} on GitHub is missing from ${LABELS}`)
  ]
}

/**
 * Each way GitHub differs from the settings, the rulesets, the About box, and
 * the labels the repository rooted at `root` tracks.
 */
const driftOf = async (gh: Gh, root: string) => {
  const reading = answerOf(await $`${join(root, TASK)} --declared`.cwd(root).nothrow().quiet())
  const { calls, rulesets } = JSON.parse(outputOf(reading, [TASK, '--declared'])) as Declared
  const found = await Promise.all([
    ...calls.map(call => callProblems(gh, call)),
    rulesetProblems(gh, rulesets),
    labelProblems(gh, root)
  ])
  return found.flat()
}

/**
 * The runs of `workflow` that `flags` select, the newest first.
 */
const runsOf = (gh: Gh, workflow: string, ...flags: string[]) =>
  jsonOf<Run[]>(gh, [
    'run',
    'list',
    '--workflow',
    workflow,
    ...flags,
    '--limit',
    '100',
    '--json',
    'conclusion,createdAt,databaseId,status,url'
  ])

/**
 * The run of `release.yml` that the tag started, or nothing where none has.
 */
const releaseRunOf = async ({ commit, gh, tag }: release.Shipped) => {
  const [latest] = await runsOf(gh, 'release.yml', '--branch', tag, '--commit', commit, '--event', 'push')
  return latest
}

/**
 * What a run still going answers.
 */
const waitingOn = (workflow: string, { databaseId, url }: Run): release.Verdict => ({
  for: `the ${workflow} workflow`,
  runId: databaseId,
  state: 'waiting',
  url
})

/**
 * The verdict of the workflow that builds the wheels and publishes them.
 */
const releaseVerdict = async (shipped: release.Shipped): Promise<release.Verdict> => {
  const run = await releaseRunOf(shipped)
  if (!run) return { for: 'the Release workflow to start', state: 'waiting' }
  if (run.status !== 'completed') return waitingOn('Release', run)
  if (run.conclusion === 'success') return { state: 'done' }
  return { state: 'failed', why: `the Release workflow ended in ${run.conclusion}, so rerun it at ${run.url}` }
}

/**
 * The verdict of the deploy of the docs site, which the Release workflow
 * dispatches on `main`, so a run counts where it was dispatched after that one
 * was.
 */
const deployVerdict = async (shipped: release.Shipped): Promise<release.Verdict> => {
  const started = await releaseRunOf(shipped)
  const dispatched = started
    ? (await runsOf(shipped.gh, 'deploy.yml', '--branch', 'main', '--event', 'workflow_dispatch')).filter(
        run => run.createdAt >= started.createdAt
      )
    : []
  if (dispatched.some(run => run.conclusion === 'success')) return { state: 'done' }
  const going = dispatched.find(run => run.status !== 'completed')
  if (going) return waitingOn('Deploy', going)
  const [latest] = dispatched
  if (!latest) return { for: 'the Deploy workflow to start', state: 'waiting' }
  return { state: 'failed', why: `the Deploy workflow ended in ${latest.conclusion}, so rerun it at ${latest.url}` }
}

/**
 * The verdict of installing the version from PyPI into a throwaway environment
 * and running it, which waits while PyPI does not show the version yet.
 */
const installVerdict = async ({ run, version }: release.Shipped): Promise<release.Verdict> => {
  const pinned = `${PACKAGE}==${version}`
  const { code, stderr, stdout } = await run([
    'uv',
    'tool',
    'run',
    '--no-config',
    '--no-cache',
    '--isolated',
    '--default-index',
    INDEX,
    '--from',
    pinned,
    'prose',
    '--version'
  ])
  if (!code) {
    const printed = stdout.trim()
    return printed === `prose ${version}`
      ? { state: 'done' }
      : { state: 'failed', why: `the installed ${PACKAGE} prints ${printed} rather than prose ${version}` }
  }
  // `uv` wraps its report at the terminal's width, so the lines are joined first.
  const report = stderr.replaceAll(/[\s│╰─▶]+/g, ' ')
  if (report.includes(`there is no version of ${pinned}`)) return { for: `PyPI to show ${pinned}`, state: 'waiting' }
  return { state: 'failed', why: `installing ${pinned} failed with ${stderr.trim()}` }
}

export const PROJECT: release.Project = {
  branch: 'main',
  draftName: 'Draft',
  draftWorkflow: 'draft.yml',
  manifest: 'crate/Cargo.toml',
  readsAlerts: true,
  repository: REPOSITORY,
  tagPrefix: '',
  versionForm: /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/,
  versionIn: manifest => (Bun.TOML.parse(manifest) as { package: { version: string } }).package.version,

  bump: {
    auto: true,
    command: next => ['mise', 'run', 'bump', next],
    label: '🗜️ build',
    template: '.github/PULL_REQUEST_TEMPLATE.md',

    body: next =>
      [
        'The version `main` names has published, so the `🪻 Draft` workflow fails on every push. ' +
          `Moving the version to \`${next}\` lets it open the next draft.`,
        '',
        '### Requirements',
        '',
        `1. Move \`[package].version\` in \`crate/Cargo.toml\`, then the \`prose\` entry of \`Cargo.lock\`, to \`${next}\``,
        '2. Change nothing else'
      ].join('\n'),

    commit: next => `chore(build): bump version to ${next}`,

    sections: next => ({
      'Quick Summary': `Numbers the next release \`${next}\`, so no change lands under a version already published.`,
      'Key Changes': `- Moves \`crate/Cargo.toml\` and the \`prose\` entry of \`Cargo.lock\` to \`${next}\``
    })
  },

  checks: [{ pass: 'GitHub matches the tracked settings and labels.', problems: driftOf, step: 'settings' }],

  confirms: [
    { pass: 'The Release workflow published the wheels.', step: 'release-workflow', verdict: releaseVerdict },
    { pass: 'The Deploy workflow rebuilt the docs site.', step: 'deploy-workflow', verdict: deployVerdict },
    { pass: `The ${PACKAGE} wheel installs from PyPI and runs.`, step: 'install', verdict: installVerdict }
  ],

  lineOf: version => {
    const [major, minor, patch] = partsOf(version)
    return patch === 0 ? `${major}.${minor}` : undefined
  },

  nextLineOf: version => {
    const [major, minor] = partsOf(version)
    return `${major}.${minor + 1}`
  },

  // A published release that a later one followed is finished, so only the newest is read.
  releases: async gh => {
    const args = ['api', '--paginate', '--slurp', `${REPOSITORY}/releases`]
    const listed = (await jsonOf<release.ListedRelease[][]>(gh, args)).flat()
    const newest = listed.find(each => !each.draft)
    return listed.filter(each => each.draft || each === newest)
  }
}

/**
 * The major, minor, and patch numbers of `version`.
 */
const partsOf = (version: string) => version.split('.').map(Number) as [number, number, number]

if (import.meta.main) {
  process.exitCode = await release.release(
    process.argv.slice(2),
    ghOf,
    release.gitOf('.'),
    console.log,
    PROJECT,
    '.',
    release.confirmOf(),
    { ask: release.askOf() }
  )
}
