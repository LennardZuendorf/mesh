#!/usr/bin/env node
// The checks themselves, so CI and `task check` run the same commands.
//
//   check.mjs spec|lint|test|test-macos|e2e   one CI job ($PLAN from changes.mjs, else all of it)
//   check.mjs [--all] [--base <ref>]          what a pull request runs for your changes
import {execFileSync} from 'node:child_process';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
import {PARTS, ROOT, changedFiles, detect, outputs} from './changes.mjs';

const CI = Boolean(process.env.GITHUB_ACTIONS);
const has = cmd => { try { execFileSync(cmd, ['--version'], {stdio: 'ignore'}); return true; } catch { return false; } };
function run(cmd, args, env = {}) {
  console.log(`$ ${[...Object.entries(env).map(([k, v]) => `${k}=${v}`), cmd, ...args].join(' ')}`);
  execFileSync(cmd, args, {cwd: ROOT, stdio: 'inherit', env: {...process.env, ...env}});
}
const tracked = pattern => execFileSync('git', ['ls-files', '-z', '--', pattern], {cwd: ROOT, encoding: 'utf8'})
  .split('\0').filter(Boolean);
// A tool CI must have; on a developer machine its absence is reported, not hidden.
function optional(cmd, what) {
  if (CI || has(cmd)) return true;
  console.log(`SKIPPED ${what}: ${cmd} is not on PATH`);
  return false;
}

let panelBuilt = false;
function buildPanel() {
  if (panelBuilt) return;
  const ui = 'crates/meshed-menu-bar/ui';
  run('npm', ['--prefix', ui, 'ci', '--ignore-scripts']);
  run('npm', ['--prefix', ui, 'run', 'build']);
  panelBuilt = true;
}

const clippy = () => run('cargo', ['clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings']);
const cargoTest = () => run('cargo', ['test', '--workspace', '--all-targets', '--locked']);
// The shared suite, against one engine. Set MESHED_BIN if Cargo builds outside `target/`.
function shared(engine) {
  if (engine === 'rust') run('cargo', ['build', '-p', 'meshed-cli', '--locked']);
  run('node', ['--test', 'repo-sync.test.mjs'], {MESHED_ENGINE: engine});
}

function headless() {
  run('cargo', ['build', '--locked', '-p', 'meshed-cli', '-p', 'meshed-daemon']);
  const debug = resolve(ROOT, process.env.CARGO_TARGET_DIR || 'target', 'debug');
  const pair = [resolve(debug, 'mesh'), resolve(debug, 'meshed-daemon')];
  run('python3', ['tests/cli-daemon.py', ...pair]);
  run('python3', ['tests/backup-daemon.py', ...pair, resolve(debug, 'meshed')]);
}

// Every change gets the scan, prose included. A developer machine also scans what is not yet committed.
function secretScan() {
  run('bash', ['scripts/secret-scan.sh']);
  if (!CI) run('bash', ['scripts/secret-scan.sh', '--worktree']);
}

export const jobs = {
  spec() {
    const tool = ['vibe', 'vibe-spec'].find(has);
    if (!tool) throw new Error('neither vibe nor vibe-spec is on PATH');
    run(tool, [...(tool === 'vibe' ? ['spec'] : []), 'validate', '--strict']);
  },

  lint(plan) {
    if (plan.rust && process.platform === 'darwin') buildPanel();
    if (plan.rust) { run('cargo', ['fmt', '--all', '--', '--check']); clippy(); }
    for (const file of tracked('*.mjs')) run('node', ['--check', file]);
    const posix = ['packaging/homebrew/render', 'packaging/homebrew/render.test.sh'];
    for (const file of posix) run('sh', ['-n', file]);
    if (optional('shellcheck', 'shell analysis')) run('shellcheck', ['--severity=warning', ...tracked('*.sh'), posix[0]]);
    secretScan();
    if (optional('actionlint', 'workflow syntax')) run('actionlint', []);
  },

  test(plan) {
    if (plan.panel || (plan.rust && process.platform === 'darwin')) buildPanel();
    if (plan.panel) run('npm', ['--prefix', 'crates/meshed-menu-bar/ui', 'test']);
    if (plan.scripts) {
      run('node', ['--test', 'scripts/changes.test.mjs', 'scripts/secret-scan.test.mjs']);
      run('python3', ['-B', 'packaging/test_release_docs.py']);
    }
    if (plan.rust) cargoTest();
    if (plan.parity) shared('rust');
    if (plan.headless) headless();
    if (plan.js) shared('js');
    if (plan.panel) run('node', ['--test', 'crates/meshed-menu-bar/tests/panel.test.mjs']);
    if (plan.brew) run('sh', ['packaging/homebrew/render.test.sh']);
  },

  // Code behind cfg(target_os = "macos"), and the LaunchAgent cases that need plutil.
  'test-macos'(plan) {
    if (plan.rust) { buildPanel(); clippy(); cargoTest(); }
    if (plan.parity) shared('rust');
    if (plan.headless) headless();
  },

  e2e() {
    if (process.platform !== 'darwin') {
      if (CI) throw new Error('e2e needs macOS');
      return console.log('SKIPPED e2e: Mesh.app builds on macOS only');
    }
    run('python3', ['-B', 'packaging/macos/test_build.py']);
    run('python3', ['packaging/macos/build.py']);
  },
};

const everything = () => Object.fromEntries(PARTS.map(part => [part, true]));

function main(argv) {
  const job = Object.hasOwn(jobs, argv[0]) ? argv.shift() : undefined;
  let all = false, base = 'origin/main';
  while (argv.length) {
    const arg = argv.shift();
    if (arg === '--all') all = true;
    else if (arg === '--base' && argv.length) base = argv.shift();
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (job) return jobs[job](process.env.PLAN ? JSON.parse(process.env.PLAN) : everything());

  const plan = all ? everything() : detect({files: changedFiles(ROOT, base, {worktree: true})});
  const wanted = outputs(plan);
  // `test` already covers on this machine what `test (macos)` runs apart from clippy, which `lint` has.
  const selected = ['spec', 'lint', 'test', 'e2e'].filter(name => wanted[name]);
  console.log(`running: ${selected.join(' ') || 'only the secret scan, only prose changed'}`);
  if (!wanted.lint) secretScan(); // otherwise part of `lint`
  for (const name of selected) jobs[name](plan);
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`check: ${error.message}`);
    process.exitCode = 1;
  }
}
