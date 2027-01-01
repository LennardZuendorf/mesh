import test from 'node:test';
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, writeFileSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PARTS, detect, outputs, gate, changedFiles} from './changes.mjs';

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
