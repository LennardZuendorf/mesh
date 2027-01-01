import test from 'node:test';
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {copyFileSync, mkdirSync, mkdtempSync, writeFileSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PARTS, detect, outputs, gate, changedFiles, validSubject, checkTitle, checkSubjects} from './changes.mjs';

const selected = (files, event = 'pull_request') => PARTS.filter(part => detect({files, event})[part]).join(' ');
const all = PARTS.join(' ');

test('each changed path selects only the parts it can affect', () => {
  for (const [path, expected] of [
    ['README.md', ''],
    ['docs/operators/operations.md', ''],
    ['docs/assets/icon.svg', 'panel app'],
    ['packaging/macos/README.md', ''],
    ['docs/spec/tech.md', 'spec'],
    ['docs/superpowers/plans/x.md', 'spec'],
    ['skills/mesh/SKILL.md', 'rust headless'],
    ['repo-sync.mjs', 'js'],
    ['repo-sync.test.mjs', 'parity js'],
    ['packaging/homebrew/render', 'brew'],
    ['packaging/macos/build.py', 'app'],
    ['packaging/macos/render-daemon.py', 'headless app'],
    ['crates/meshed-menu-bar/ui/panel.css', 'panel app'],
    ['crates/meshed-menu-bar/tests/panel.test.mjs', 'panel'],
    ['crates/meshed-daemon/tests/ipc.rs', 'rust'],
    ['crates/meshed-daemon/src/ipc.rs', 'rust headless'],
    ['crates/meshed-cli/src/main.rs', 'rust parity headless'],
    ['crates/meshed-config/src/lib.rs', 'rust parity headless app'],
    ['crates/meshed-client/src/lib.rs', 'rust parity headless app'],
    ['tests/cli-daemon.py', 'headless'],
    ['tests/backup-daemon.py', 'headless'],
    ['crates/meshed-core/src/git.rs', 'rust parity headless app'],
    ['crates/meshed-protocol/src/lib.rs', 'rust parity headless app'],
    ['crates/meshed-core/Cargo.toml', all],
    ['crates/meshed-menu-bar/tauri.conf.json', all],
    ['Cargo.lock', all],
    ['.github/workflows/ci.yml', all],
    ['scripts/changes.mjs', all],
    ['Taskfile.yml', all],
    ['something/new', all],
  ]) assert.equal(selected([path]), expected, path);
  assert.equal(selected(['README.md', 'repo-sync.mjs', 'docs/spec/plan.md']), 'spec js');
});

test('headless fixtures select the test job independently', () => {
  const plan = detect({files: ['tests/backup-daemon.py']});
  assert.equal(outputs(plan).test, true);
  assert.equal(outputs(plan).test_macos, true);
  assert.equal(outputs(detect({files: ['packaging/macos/render-daemon.py']})).test_macos, true);
  assert.equal(outputs(plan).e2e, false);
});

test('a missing comparison, an empty one and a manual run select everything', () => {
  assert.equal(selected(null), all);
  assert.equal(selected([]), all);
  assert.equal(selected(['README.md'], 'workflow_dispatch'), all);
});

test('the ci gate accepts a skipped job only when the plan skipped it', () => {
  const planned = Object.fromEntries(Object.entries(outputs(detect({files: ['docs/spec/tech.md']}))).map(([k, v]) => [k, String(v)]));
  const needs = {changes: {result: 'success', outputs: planned}, spec: {result: 'success'}};
  for (const job of ['lint', 'test', 'test-macos', 'e2e']) needs[job] = {result: 'skipped'};
  assert.deepEqual(gate(needs), []);
  assert.deepEqual(gate({...needs, spec: {result: 'skipped'}}), ['spec: skipped']);
  assert.deepEqual(gate({...needs, test: {result: 'failure'}}), ['test: failure']);
  // A failed `changes` job has no outputs: nothing may count as skipped.
  assert.equal(gate({changes: {result: 'failure'}, spec: {result: 'skipped'}}).length, 6);
});

test('changed files cover renames, deletions and, locally, untracked files', t => {
  const root = mkdtempSync(join(tmpdir(), 'changes-test-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  const git = (...args) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false', ...args], {cwd: root, encoding: 'utf8'}).trim();
  git('init', '-q');
  writeFileSync(join(root, 'old'), 'content\n');
  writeFileSync(join(root, 'gone'), 'other\n');
  git('add', '.');
  git('commit', '-qm', 'base');
  const base = git('rev-parse', 'HEAD');
  git('mv', 'old', 'new');
  git('rm', '-q', 'gone');
  git('commit', '-qm', 'change');
  writeFileSync(join(root, 'loose'), 'x\n');
  assert.deepEqual(changedFiles(root, base).sort(), ['gone', 'new', 'old']);
  assert.deepEqual(changedFiles(root, base, {worktree: true}).sort(), ['gone', 'loose', 'new', 'old']);
  for (const missing of ['', '0'.repeat(40), 'f'.repeat(40)]) assert.equal(changedFiles(root, missing), null);
});

test('PR titles and commit subjects require a conventional prefix and a summary', () => {
  for (const subject of ['docs: explain setup', 'fix(cli): handle spaces', 'feat!: change output',
    'chore(deps)!: upgrade', 'ci: check $(title)', 'test(ui/Menu-1.0_core): check panel']) {
    assert.equal(validSubject(subject), true, subject);
  }
  for (const subject of ['', 'Add setup', 'Fix: typo', 'foo: typo', 'docs:', 'fix:  ',
    'fix(menu bar): spaces', 'fix(a,b): comma', 'fix(ü): non-ASCII', 'fix:no space', 'docs(): empty scope', 'bad\nfix: hidden', 'fix: \nbody']) {
    assert.equal(validSubject(subject), false, subject);
  }
});

test('only commits introduced by the PR count, including earlier commits in the range', async t => {
  const root = mkdtempSync(join(tmpdir(), 'subjects-test-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  const git = (...args) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false', ...args], {cwd: root, encoding: 'utf8'}).trim();
  git('init', '-q');
  const commit = message => {
    git('commit', '--allow-empty', '-qm', message);
    return git('rev-parse', 'HEAD');
  };
  const base = commit('old history');
  const bad = commit('missing prefix\n\nfix: only in body');
  const head = commit('docs: update guide\n\nFree-form body');
  commit('synthetic merge');
  await assert.rejects(() => checkSubjects(root, base, head), new RegExp(bad));
  await assert.rejects(() => checkSubjects(root, bad, ''), /Missing/);
  await assert.rejects(() => checkSubjects(root, bad, 'f'.repeat(40)), /Could not read PR commits/);
  await checkSubjects(root, bad, head);
  // Exercise Actions and local entry points without touching the actual checkout or job outputs.
  mkdirSync(join(root, 'scripts'));
  copyFileSync(new URL('./changes.mjs', import.meta.url), join(root, 'scripts', 'changes.mjs'));
  const run = (args, env) => execFileSync(process.execPath, ['scripts/changes.mjs', ...args], {
    cwd: root, stdio: 'pipe', env: {PATH: process.env.PATH, BASE: base, PR_HEAD: head, ...env},
  });
  const pr = {GITHUB_EVENT_NAME: 'pull_request'};
  assert.throws(() => run([], pr), /Expected type: summary/);
  run([], {...pr, BASE: bad});
  run([], {GITHUB_EVENT_NAME: 'push'});
  run([], {});
  const metadata = title => ({PR_BASE_REF: 'main', PR_CURRENT: JSON.stringify({head, base: 'main', title})});
  run(['title'], metadata('fix: valid'));
  assert.throws(() => run(['title'], metadata('invalid')), /PR title/);

  writeFileSync(join(root, 'message'), 'fix: large body\n\n' + 'x'.repeat(1024 * 1024));
  git('commit', '--allow-empty', '-qF', 'message');
  await checkSubjects(root, 'HEAD^', 'HEAD');
});

test('reruns validate the current PR title and reject a changed head or target', () => {
  const pr = {title: 'fix: valid', head: 'abc', base: 'main'};
  const rerun = () => checkTitle(pr, 'abc', 'main');
  rerun();
  pr.title = 'missing prefix';
  assert.throws(rerun, /PR title/);
  pr.title = 'docs: corrected';
  rerun();
  assert.throws(() => checkTitle(pr, 'old', 'main'), /head or base/);
  assert.throws(() => checkTitle(pr, 'abc', 'other'), /head or base/);
});
