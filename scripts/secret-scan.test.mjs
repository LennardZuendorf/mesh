import test from 'node:test';
import assert from 'node:assert/strict';
import {execFileSync, spawnSync} from 'node:child_process';
import {copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, join} from 'node:path';

// Built at run time, so this file holds nothing the scan would report.
const TOKEN = `ghp_${'a1'.repeat(18)}`;
// No inherited Git routing (a hook sets GIT_DIR) and no user configuration or hooks.
const ENV = {
  ...Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_'))),
  GIT_CONFIG_NOSYSTEM: '1',
  GIT_CONFIG_GLOBAL: '/dev/null',
};

function repo(t, files) {
  const root = mkdtempSync(join(tmpdir(), 'scan-test-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  const write = more => {
    for (const [path, text] of Object.entries(more)) {
      mkdirSync(dirname(join(root, path)), {recursive: true});
      writeFileSync(join(root, path), text);
    }
  };
  mkdirSync(join(root, 'scripts'));
  copyFileSync(new URL('./secret-scan.sh', import.meta.url), join(root, 'scripts/secret-scan.sh'));
  write(files);
  const git = (...args) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false', ...args], {cwd: root, env: ENV, encoding: 'utf8'}).trim();
  git('init', '-q');
  git('add', '-f', '.');
  git('commit', '-qm', 'files');
  const scan = (...args) => {
    const run = spawnSync('bash', ['scripts/secret-scan.sh', ...args], {cwd: root, env: ENV, encoding: 'utf8'});
    return {status: run.status, output: run.stdout + run.stderr};
  };
  return {root, git, write, scan};
}

test('a clean commit and an example env file pass', t => {
  assert.equal(repo(t, {'a.md': 'hello\n', '.env.example': 'KEY=\n', 'app/.env.example': 'KEY=\n'}).scan().status, 0);
});

test('a forbidden path is reported at any depth, whatever its name is made of', t => {
  for (const path of ['.env', 'a/b/.env', 'a/.env.local', 'a/id_rsa', 'a/id_ed25519', 'a/secrets/x',
    'a/repos.local.json', 'a/key.pem', 'geheïm/.env', 'secrets/ü']) {
    assert.equal(repo(t, {[path]: 'x\n'}).scan().status, 1, path);
  }
});

test('a credential is reported by place, without printing it', t => {
  for (const path of ['a.md', 'geheïm "x".md']) {
    const {status, output} = repo(t, {[path]: `one\nkey ${TOKEN}\n`}).scan();
    assert.equal(status, 1);
    assert.ok(output.includes(`${path}:2`), output);
    assert.ok(!output.includes(TOKEN));
  }
});

test('a scan that git cannot finish is not reported as clean', t => {
  const {root, git, scan} = repo(t, {'a.md': 'hello\n'});
  const blob = git('rev-parse', 'HEAD:a.md');
  rmSync(join(root, '.git/objects', blob.slice(0, 2), blob.slice(2)));
  assert.equal(scan().status, 2);
});

test('a revision that does not exist cannot be scanned', t => {
  assert.equal(repo(t, {'a.md': 'x\n'}).scan('--rev', 'nope').status, 2);
});

test('only the working tree scan sees uncommitted and new files', t => {
  const {write, scan} = repo(t, {'a.md': 'x\n'});
  write({'new.md': `${TOKEN}\n`});
  assert.equal(scan().status, 0);
  assert.equal(scan('--worktree').status, 1);
});

test('the allowlist is read from what is scanned and matches whole paths', t => {
  const allow = "[[allowlists]]\npaths = [\n  '''^a\\.md$''',\n]\n";
  assert.equal(repo(t, {'a.md': `${TOKEN}\n`, '.gitleaks.toml': allow}).scan().status, 0);
  const {write, scan} = repo(t, {'a.md': `${TOKEN}\n`});
  write({'.gitleaks.toml': allow});
  assert.equal(scan().status, 1);
  assert.equal(repo(t, {'a.md:b': `${TOKEN}\n`, '.gitleaks.toml': allow}).scan().status, 1);
});

test('the working tree scan sees a tracked file that .gitignore matches, once', t => {
  const {write, scan} = repo(t, {'.gitignore': '.env.*\n', '.env.example': 'KEY=\n'});
  write({'.env.example': `KEY=${TOKEN}\n`, 'new.md': `${TOKEN}\n`});
  const {status, output} = scan('--worktree');
  assert.equal(status, 1);
  assert.match(output, /\.env\.example:1/);
  assert.match(output, /2 finding/);
});

test('the working tree scan sees a credential that is staged and then edited away', t => {
  const {git, write, scan} = repo(t, {'a.md': 'x\n'});
  write({'a.md': `${TOKEN}\n`});
  git('add', 'a.md');
  write({'a.md': 'x\n'});
  assert.equal(scan('--worktree').status, 1);
});

test('the working tree scan reports a forbidden file that is staged but gone from disk', t => {
  const {root, git, write, scan} = repo(t, {'a.md': 'x\n'});
  write({'.env': 'x\n'});
  git('add', '-f', '.env');
  rmSync(join(root, '.env'));
  assert.equal(scan('--worktree').status, 1);
});
