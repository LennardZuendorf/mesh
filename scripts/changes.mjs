#!/usr/bin/env node
// Decides what CI and `task check` run for a set of changed files. The rules name what may be
// skipped; anything they do not know runs everything. Node built-ins and git only.
//
//   changes.mjs          print the plan; in Actions also write it to $GITHUB_OUTPUT
//   changes.mjs gate     the `ci` job: fail unless every job in $NEEDS did what the plan asked
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {execFileSync, spawn} from 'node:child_process';
import {appendFileSync} from 'node:fs';
import {dirname} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

// What a change can affect:
//   spec     the spec tree                      panel    the menu bar's JavaScript
//   rust     the Cargo workspace                brew     the Homebrew renderer
//   parity   the shared suite on the Rust CLI   app      the packaged Mesh.app
//   js       the shared suite on the Node CLI   scripts  the tests for these scripts
//   headless the CLI and daemon integration suites
export const PARTS = ['spec', 'rust', 'parity', 'headless', 'js', 'panel', 'brew', 'app', 'scripts'];

// First match wins. A path no rule matches selects every part.
const RULES = [
  [/^(docs\/(spec|superpowers)\/|\.vibe\/)/, ['spec']],
  [/^docs\/assets\/icon\.svg$/, ['panel', 'app']],
  // Prose no check reads.
  [/^(docs\/.+|[^/]+\.md|LICENSE|packaging\/.+\.md)$/, []],
  [/^skills\//, ['rust', 'headless']],
  [/^repo-sync\.mjs$/, ['js']],
  [/^repo-sync\.test\.mjs$/, ['js', 'parity']],
  [/^packaging\/homebrew\//, ['brew']],
  [/^packaging\/macos\/render-daemon\.py$/, ['headless', 'app']],
  [/^packaging\/macos\//, ['app']],
  [/^crates\/meshed-menu-bar\/tests\/[^/]+\.mjs$/, ['panel']],
  [/^crates\/meshed-menu-bar\/ui\//, ['panel', 'app']],
  [/^crates\/meshed-[a-z-]+\/tests\//, ['rust']],
  [/^tests\/(cli|backup)-daemon\.py$/, ['headless']],
  // Mesh.app links the core, client and protocol. The CLI and daemon run together in the integration tests.
  [/^crates\/meshed-cli\/src\//, ['rust', 'parity', 'headless']],
  [/^crates\/meshed-daemon\/src\//, ['rust', 'headless']],
  [/^crates\/meshed-(core|config|client|protocol)\/src\//, ['rust', 'parity', 'headless', 'app']],
  [/^crates\/meshed-menu-bar\/(src|icons|capabilities)\//, ['rust', 'app']],
];

// `files` is a list of paths, or null when there is nothing trustworthy to compare with.
export function detect({files, event}) {
  const everything = !files?.length || event === 'workflow_dispatch' || event === 'schedule';
  const selected = new Set(everything ? PARTS : []);
  for (const path of files ?? []) {
    const rule = RULES.find(([pattern]) => pattern.test(path));
    for (const part of rule ? rule[1] : PARTS) selected.add(part);
  }
  return Object.fromEntries(PARTS.map(part => [part, selected.has(part)]));
}

export function outputs(plan) {
  const test = plan.rust || plan.parity || plan.headless || plan.js || plan.panel || plan.brew || plan.scripts;
  return {
    spec: plan.spec,
    lint: test,
    rust: plan.rust,
    test,
    test_macos: plan.rust || plan.parity || plan.headless,
    e2e: plan.app,
    plan: JSON.stringify(plan),
  };
}

// A job may be skipped only when `changes` said there was nothing for it to do.
export function gate(needs) {
  const planned = needs.changes?.outputs ?? {};
  const wanted = {
    changes: true,
    spec: planned.spec !== 'false',
    lint: planned.lint !== 'false',
    test: planned.test !== 'false',
    'test-macos': planned.test_macos !== 'false',
    e2e: planned.e2e !== 'false',
  };
  const problems = [];
  for (const job of new Set([...Object.keys(wanted), ...Object.keys(needs)])) {
    const result = needs[job]?.result;
    if (result === 'success' || (result === 'skipped' && wanted[job] === false)) continue;
    problems.push(`${job}: ${result ?? 'missing'}`);
  }
  return problems;
}

const git = (root, ...args) => execFileSync('git', args, {cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe']});

export function validSubject(subject) {
  return /^(build|chore|ci|docs|feat|fix|perf|refactor|revert|style|test)(\([a-zA-Z0-9._/-]+\))?!?: \S/.test(subject);
}

export function checkTitle(current, head, base) {
  if (!head || !base || current.head !== head || current.base !== base) throw new Error('PR head or base changed');
  if (!validSubject(current.title)) throw new Error('PR title must start with a type and summary, e.g. fix(cli): handle spaces');
}

// Use the PR head to exclude the synthetic merge commit created by Actions.
export async function checkSubjects(root, base, head) {
  if (!base || !head) throw new Error('Missing PR base or head');
  // Mark the first line with NUL. Stream bodies so long histories cannot overflow execFileSync.
  const log = spawn('git', ['log', '--format=%x00%H %B', '--end-of-options', base + '..' + head, '--'],
    {cwd: root, stdio: ['ignore', 'pipe', 'inherit']});
  const invalid = [];
  const lines = createInterface({input: log.stdout});
  const [[code]] = await Promise.all([once(log, 'close'), (async () => {
    for await (const line of lines) {
      if (!line.startsWith('\0')) continue;
      const space = line.indexOf(' ');
      if (!validSubject(line.slice(space + 1))) invalid.push(line.slice(1, space));
    }
  })()]);
  if (code !== 0) throw new Error('Could not read PR commits');
  if (invalid.length) throw new Error('Expected type: summary in commits ' + invalid.join(', '));
}

// Changed paths since the merge base, both sides of a rename included. Locally the working
// tree counts too. Null when the comparison cannot be made.
export function changedFiles(root, base, {worktree = false} = {}) {
  if (!base || /^0+$/.test(base)) return null;
  try {
    const from = git(root, 'merge-base', '--end-of-options', base, 'HEAD').trim();
    const files = git(root, 'diff', '--name-only', '--no-renames', '-z', from, ...(worktree ? [] : ['HEAD'])).split('\0');
    if (worktree) files.push(...git(root, 'ls-files', '--others', '--exclude-standard', '-z').split('\0'));
    return files.filter(Boolean);
  } catch {
    return null;
  }
}

export const ROOT = dirname(dirname(fileURLToPath(import.meta.url)));

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  if (process.argv[2] === 'title') {
    checkTitle(JSON.parse(process.env.PR_CURRENT), process.env.PR_HEAD, process.env.PR_BASE_REF);
  } else if (process.argv[2] === 'gate') {
    const needs = JSON.parse(process.env.NEEDS);
    for (const [job, {result}] of Object.entries(needs)) console.log(`${job}: ${result}`);
    const problems = gate(needs);
    for (const problem of problems) console.error(`ci: ${problem}`);
    if (problems.length) process.exitCode = 1;
  } else {
    const event = process.env.GITHUB_EVENT_NAME;
    const base = process.env.BASE || (event ? '' : 'origin/main');
    if (event === 'pull_request') await checkSubjects(ROOT, base, process.env.PR_HEAD);
    const plan = detect({event, files: changedFiles(ROOT, base, {worktree: !event})});
    const lines = Object.entries(outputs(plan)).map(([key, value]) => `${key}=${value}`).join('\n');
    console.log(lines);
    if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `${lines}\n`);
  }
}
