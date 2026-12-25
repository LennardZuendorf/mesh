import test from 'node:test';
import assert from 'node:assert/strict';
import {mkdtempSync, mkdirSync, writeFileSync, readFileSync, existsSync, rmSync, renameSync, symlinkSync, realpathSync, readdirSync, lstatSync, readlinkSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve, dirname} from 'node:path';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';

const script = realpathSync(resolve(import.meta.dirname, 'repo-sync.mjs'));
function engineCommand(env = process.env) {
  const engine=env.MESHED_ENGINE ?? 'js';
  if(engine==='js') return {executable:realpathSync(process.execPath),prefixArgs:[script]};
  if(engine==='rust') return {executable:realpathSync(env.MESHED_BIN ?? resolve(import.meta.dirname,'target/debug/meshed')),prefixArgs:[]};
  throw new Error(`Unknown engine: ${engine}`);
}
function fixture(t, {preflight = true, preflightEnv = process.env} = {}) {
  if (preflight) engineCommand(preflightEnv);
  const dir = mkdtempSync(join(tmpdir(), 'repo-sync-test-'));
  t.after(() => rmSync(dir, {recursive:true, force:true}));
  const env = {...process.env, HOME:join(dir,'home'), GIT_CONFIG_NOSYSTEM:'1', GIT_CONFIG_GLOBAL:'/dev/null'};
  mkdirSync(env.HOME);
  const git = (cwd, ...args) => {
    const r = spawnSync('/usr/bin/git', args, {cwd, env, encoding:'utf8'});
    assert.equal(r.status,0,`${args.join(' ')}: ${r.stderr}`);
    return r.stdout.trim();
  };
  const repo = join(dir,'work');
  mkdirSync(repo);
  git(repo,'init','-b','main');
  git(repo,'config','user.name','Fixture');
  git(repo,'config','user.email','fixture@example.test');
  git(repo,'config','commit.gpgsign','false');
  writeFileSync(join(repo,'.gitignore'),'.env\nignored/\n');
  writeFileSync(join(repo,'tracked.txt'),'before\n');
  writeFileSync(join(repo,'delete.txt'),'delete me\n');
  git(repo,'add','.'); git(repo,'commit','-m','chore: initial');
  const remotes = ['origin','mirror'].map(name => {
    const path=join(dir,`${name}.git`);
    git(dir,'init','--bare','-b','main',path);
    git(repo,'remote','add',name,path);
    git(repo,'push',name,'main');
    return {name,url:path};
  });
  const config={version:1, repos:[{id:'brain',path:repo,branch:'main',commitMessage:'chore(sync): save changes',remotes}]};
  const configPath=join(dir,'repos.json');
  const save=() => writeFileSync(configPath,JSON.stringify(config));
  save();
  const invokeWithEnv=(args,overrides={}) => {const selectedEnv={...env,...overrides};const {executable,prefixArgs}=engineCommand(selectedEnv);return spawnSync(executable,[...prefixArgs,'--config',configPath,'--state-dir',join(dir,'state'),'--log-dir',join(dir,'logs'),...args],{env:selectedEnv,encoding:'utf8',timeout:20000});};
  const invoke=(...args) => invokeWithEnv(args);
  return {dir,env,git,repo,remotes,config,configPath,save,invoke,invokeWithEnv};
}
const head = f => f.git(f.repo,'rev-parse','HEAD');
function allEqual(f) {const sha=head(f); for(const r of f.remotes) assert.equal(f.git(f.dir,'--git-dir',r.url,'rev-parse','main'),sha);}
const remoteHead=(f,name)=>f.git(f.dir,'--git-dir',f.remotes.find(r=>r.name===name).url,'rev-parse','main');
function writer(f,name) {
  const clone=mkdtempSync(join(f.dir,`${name}-writer-`));
  f.git(f.dir,'clone',f.remotes.find(r=>r.name===name).url,clone);
  f.git(clone,'config','user.name','Fixture');f.git(clone,'config','user.email','fixture@example.test');f.git(clone,'config','commit.gpgsign','false');
  return clone;
}
function advance(f,name,files) {
  const clone=writer(f,name);
  for(const [path,contents] of Object.entries(files)){mkdirSync(dirname(join(clone,path)),{recursive:true});writeFileSync(join(clone,path),contents);}
  f.git(clone,'add','.');f.git(clone,'commit','-m',`chore: remote ${name}`);f.git(clone,'push','origin','main');
  return f.git(clone,'rev-parse','HEAD');
}
const remoteHeads=f=>f.remotes.map(r=>remoteHead(f,r.name));
function backupClaims(f,roots,privatePaths=[]) {
  const state=join(f.dir,'state');
  mkdirSync(state,{recursive:true,mode:0o700});
  const registry=join(realpathSync(state),'registry.json');
  const claims=roots.map((root,i)=>{
    const {dev,ino}=lstatSync(root,{bigint:true});
    const common_dir=existsSync(join(root,'.git')) ? realpathSync(f.git(root,'rev-parse','--path-format=absolute','--git-common-dir')) : null;
    return {source_id:'src-'+i,root:realpathSync(root),dev:String(dev),ino:String(ino),common_dir};
  });
  const data=JSON.stringify({registry,revision:1,private_paths:privatePaths.map(p=>realpathSync(p)),claims});
  const sha256=createHash('sha256').update(data).digest('hex');
  const marker=join(state,'backup-claims.required'),payload=join(state,'backup-claims.json');
  writeFileSync(marker,JSON.stringify({version:1,registry,revision:1,sha256}),{mode:0o600});
  writeFileSync(payload,data,{mode:0o600});
  return {marker,payload};
}

test('backup claims block a newly scheduled repository before fetch but allow its sibling', t=>{
  const f=fixture(t),sibling=fixture(t);
  f.config.repos.push({...sibling.config.repos[0],id:'sibling'});
  f.save();
  backupClaims(f,[f.repo]);
  const before=head(f),index=readFileSync(join(f.repo,'.git/index')),other=head(sibling);
  for(const item of [f,sibling])writeFileSync(join(item.repo,'tracked.txt'),'new work');
  const r=f.invoke();
  assert.equal(r.status,1,r.stdout+r.stderr);
  assert.match(r.stderr,/brain: FAILED: .*backup/i);
  assert.equal(head(f),before);
  assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);
  assert.equal(existsSync(join(f.repo,'.git/FETCH_HEAD')),false);
  assert.notEqual(head(sibling),other);
  allEqual(sibling);
});
test('backup claims exclude ancestors, aliases, linked worktrees and private storage', t=>{
  const f=fixture(t),nested=join(f.repo,'nested'),alias=join(f.dir,'alias'),linked=join(f.dir,'linked');
  mkdirSync(nested);
  symlinkSync(f.repo,alias);
  f.git(f.repo,'worktree','add','-b','linked',linked);
  for(const [path,roots,privatePaths] of [[f.repo,[nested]],[alias,[f.repo]],[f.repo,[linked]],[linked,[f.repo]],[f.repo,[],[nested]]]){
    f.config.repos[0].path=path;
    f.save();
    backupClaims(f,roots,privatePaths);
    const r=f.invoke('--dry-run');
    assert.equal(r.status,1,r.stdout+r.stderr);
    assert.match(r.stderr,/backup/i);
  }
});
test('backup claims protect renamed roots by identity and original paths by reservation',t=>{
  const f=fixture(t),moved=join(f.dir,'renamed');
  backupClaims(f,[f.repo]);
  renameSync(f.repo,moved);
  mkdirSync(f.repo);
  for(const path of [moved,f.repo]){
    f.config.repos[0].path=path;
    f.save();
    const r=f.invoke('--dry-run');
    assert.equal(r.status,1,r.stdout+r.stderr);
    assert.match(r.stderr,/backup/i);
  }
});
test('backup claims reject duplicate keys and invalid identities even with a matching digest',t=>{
  const f=fixture(t),folder=join(f.dir,'folder');
  mkdirSync(folder);
  for(const invalid of [
    s=>s.replace('"revision":1','"revision":1,"revision":1'),
    s=>s.replace('"revision":1','"revision":-1'),
    s=>s.replace('"revision":1','"revision":1,"unknown":0'),
    s=>s.replace('"revision":1','"revision":1,"claims":[]'),
    s=>s.replace(/"ino":"[0-9]+"/,'"ino":"18446744073709551616"'),
  ]){
    const {marker,payload}=backupClaims(f,[folder]);
    const data=invalid(readFileSync(payload,'utf8'));
    const pin=JSON.parse(readFileSync(marker,'utf8'));
    pin.sha256=createHash('sha256').update(data).digest('hex');
    pin.revision=JSON.parse(data).revision;
    writeFileSync(marker,JSON.stringify(pin));
    writeFileSync(payload,data);
    const r=f.invoke('--dry-run');
    assert.equal(r.status,1,r.stdout+r.stderr);
    assert.match(r.stderr,/backup/i);
  }
});
test('backup claims fail closed globally on missing, stale, malformed or substituted state',t=>{
  const f=fixture(t),folder=join(f.dir,'folder');
  mkdirSync(folder);
  const before=head(f);
  writeFileSync(join(f.repo,'tracked.txt'),'new work');
  for(const target of ['marker','payload'])for(const kind of ['missing','stale','malformed','symlink']){
    const path=backupClaims(f,[folder])[target];
    const data=readFileSync(path,'utf8');
    rmSync(path);
    if(kind==='stale')writeFileSync(path,data.replace('"revision":1','"revision":2'),{mode:0o600});
    if(kind==='malformed')writeFileSync(path,'{',{mode:0o600});
    if(kind==='symlink'){
      const copy=path+'.copy';
      writeFileSync(copy,data,{mode:0o600});
      symlinkSync(copy,path);
    }
    const r=f.invoke();
    assert.equal(r.status,1,r.stdout+r.stderr);
    assert.match(r.stderr,/backup/i);
    assert.equal(head(f),before);
    assert.equal(existsSync(join(f.repo,'.git/FETCH_HEAD')),false);
    if(kind==='symlink')rmSync(path);
  }
});
const shellQuote=value=>"'"+value.replaceAll("'","'\\''")+"'";

test('engine_selector_preserves_js_default_and_runs_selected_rust_binary', t => {
  const f=fixture(t,{preflight:false}), bin=join(f.dir,'recorder');
  writeFileSync(bin, '#!/bin/sh\nprintf "%s\\n" "$@"\n', {mode:0o755});
  assert.deepEqual(engineCommand({}), {executable:realpathSync(process.execPath),prefixArgs:[script]});
  const r=f.invokeWithEnv(['--check'], {MESHED_ENGINE:'rust',MESHED_BIN:bin});
  assert.equal(r.status,0,r.stderr);
  assert.deepEqual(r.stdout.trim().split('\n'),['--config',f.configPath,'--state-dir',join(f.dir,'state'),'--log-dir',join(f.dir,'logs'),'--check']);
});
test('engine_selector_routes_custom_environment_invocations', t => {
  const f=fixture(t,{preflight:false}), bin=join(f.dir,'recorder');
  writeFileSync(bin, '#!/bin/sh\nprintf "%s\\n" "$GIT_DIR" "$GIT_WORK_TREE" "$@"\n', {mode:0o755});
  const r=f.invokeWithEnv([], {MESHED_ENGINE:'rust',MESHED_BIN:bin,GIT_DIR:join(f.dir,'foreign','.git'),GIT_WORK_TREE:f.repo});
  assert.equal(r.status,0,r.stderr);
  assert.deepEqual(r.stdout.trim().split('\n'),[join(f.dir,'foreign','.git'),f.repo,'--config',f.configPath,'--state-dir',join(f.dir,'state'),'--log-dir',join(f.dir,'logs')]);
});
test('engine_selector_rejects_unknown_or_missing_binary', t => {
  assert.throws(()=>fixture(t,{preflightEnv:{MESHED_ENGINE:'unknown'}}), /engine/i);
  assert.throws(()=>fixture(t,{preflightEnv:{MESHED_ENGINE:'rust',MESHED_BIN:'/nonexistent/meshed'}}), /ENOENT|binary/i);
  const f=fixture(t,{preflight:false});
  assert.throws(()=>f.invokeWithEnv([], {MESHED_ENGINE:'unknown'}), /engine/i);
  assert.throws(()=>f.invokeWithEnv([], {MESHED_ENGINE:'rust',MESHED_BIN:join(f.dir,'missing')}), /ENOENT|binary/i);
});

test('commits edits additions deletions and odd names; excludes ignored files', t => {
  const f=fixture(t); const before=head(f);
  writeFileSync(join(f.repo,'tracked.txt'),'after\n');
  rmSync(join(f.repo,'delete.txt'));
  writeFileSync(join(f.repo,'hö g\nfile.txt'),'odd\n');
  writeFileSync(join(f.repo,'.env'),'do not commit\n');
  const r=f.invoke(); assert.equal(r.status,0,r.stdout+r.stderr);
  assert.notEqual(head(f),before); allEqual(f);
  const paths=f.git(f.repo,'ls-tree','-rz','--name-only','HEAD').split('\0');
  assert.ok(paths.includes('hö g\nfile.txt')); assert.ok(!paths.includes('.env')); assert.ok(!paths.includes('delete.txt'));
  assert.equal(f.git(f.repo,'log','-1','--format=%s'),'chore(sync): save changes');
});
for(const kind of ['file','symlink'])for(const staged of [false,true])test(`ignored parent deletion commits without including ignored siblings (${kind}, ${staged?'staged':'unstaged'})`, t => {
  const f=fixture(t),directory=join(f.repo,'.claude/skills'),path='.claude/skills/deleted\nentry';
  mkdirSync(directory,{recursive:true});
  if(kind==='symlink')symlinkSync('/missing-target',join(f.repo,path));else writeFileSync(join(f.repo,path),'formerly tracked\n');
  f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: track old skill');
  if(staged)f.git(f.repo,'rm','--',path);else rmSync(join(f.repo,path));
  mkdirSync(directory,{recursive:true});writeFileSync(join(directory,'private.txt'),'keep private\n');
  writeFileSync(join(f.repo,'.gitignore'),'.env\nignored/\n.claude/skills/\n');writeFileSync(join(f.repo,'new\nfile.txt'),'eligible\n');
  const before=head(f),index=readFileSync(join(f.repo,'.git/index')),tips=remoteHeads(f),objects=readdirSync(join(f.repo,'.git/objects'),{recursive:true}).sort();
  const dry=f.invoke('--dry-run');assert.equal(dry.status,0,dry.stdout+dry.stderr);
  assert.equal(head(f),before);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);assert.deepEqual(remoteHeads(f),tips);
  assert.deepEqual(readdirSync(join(f.repo,'.git/objects'),{recursive:true}).sort(),objects);
  const result=f.invoke();assert.equal(result.status,0,result.stdout+result.stderr);allEqual(f);
  const paths=f.git(f.repo,'ls-tree','-rz','--name-only','HEAD').split('\0');
  assert.ok(!paths.includes(path));assert.ok(!paths.includes('.claude/skills/private.txt'));assert.ok(paths.includes('new\nfile.txt'));
  assert.equal(f.git(f.repo,'show','HEAD:new\nfile.txt'),'eligible');assert.equal(readFileSync(join(directory,'private.txt'),'utf8'),'keep private\n');
  assert.equal(f.git(f.repo,'status','--porcelain'),'');
});
for(const kind of ['file','symlink'])test(`recreated ignored staged deletion refuses overlapping versions (${kind})`, t => {
  const f=fixture(t),directory=join(f.repo,'.claude/skills'),path='.claude/skills/recreated';
  mkdirSync(directory,{recursive:true});writeFileSync(join(f.repo,path),'tracked before\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: track old skill');
  f.git(f.repo,'rm','--',path);mkdirSync(directory,{recursive:true});
  writeFileSync(join(f.repo,'.gitignore'),'.env\nignored/\n.claude/skills/\n');
  if(kind==='symlink')symlinkSync('/missing-secret',join(f.repo,path));else writeFileSync(join(f.repo,path),'recreated secret\n');
  const before=head(f),index=readFileSync(join(f.repo,'.git/index')),tips=remoteHeads(f);
  for(const args of [['--dry-run'],[]]){
    const result=f.invoke(...args);assert.equal(result.status,1,result.stdout+result.stderr);assert.match(result.stdout,/overlap|staged.*unstaged/i);
    assert.equal(head(f),before);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);assert.deepEqual(remoteHeads(f),tips);
    if(kind==='symlink'){assert.ok(lstatSync(join(f.repo,path)).isSymbolicLink());assert.equal(readlinkSync(join(f.repo,path)),'/missing-secret');}
    else assert.equal(readFileSync(join(f.repo,path),'utf8'),'recreated secret\n');
  }
});
test('tracked ignored edits and prestaged additions preserve grouped snapshots', t => {
  const f=fixture(t),directory=join(f.repo,'.claude/skills');mkdirSync(directory,{recursive:true});mkdirSync(join(f.repo,'other'));
  writeFileSync(join(directory,'tracked.txt'),'old\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: track old skill');
  writeFileSync(join(f.repo,'.gitignore'),'.env\nignored/\n.claude/skills/\n');writeFileSync(join(directory,'tracked.txt'),'tracked edit\n');
  writeFileSync(join(directory,'approved\nnew.txt'),'prestaged\n');f.git(f.repo,'add','-f','--','.claude/skills/approved\nnew.txt');
  writeFileSync(join(directory,'private.txt'),'keep private\n');writeFileSync(join(f.repo,'other/new.txt'),'other staged\n');f.git(f.repo,'add','other/new.txt');
  const evidence=join(f.dir,'staged-evidence');writeFileSync(join(f.repo,'.git/hooks/pre-commit'),`#!/bin/sh\nGIT_INDEX_FILE=${shellQuote(join(f.repo,'.git/index'))} git show :other/new.txt >> ${shellQuote(evidence)}\n`,{mode:0o700});
  f.config.repos[0].groups=[{path:'.claude',commitMessage:'chore(skills): sync files'},{path:'other',commitMessage:'chore(other): sync files'}];f.save();
  const result=f.invoke();assert.equal(result.status,0,result.stdout+result.stderr);allEqual(f);
  assert.equal(f.git(f.repo,'show','HEAD:.claude/skills/tracked.txt'),'tracked edit');assert.equal(f.git(f.repo,'show','HEAD:.claude/skills/approved\nnew.txt'),'prestaged');
  assert.equal(readFileSync(join(directory,'private.txt'),'utf8'),'keep private\n');assert.ok(!f.git(f.repo,'ls-tree','-rz','--name-only','HEAD').split('\0').includes('.claude/skills/private.txt'));
  assert.equal(readFileSync(evidence,'utf8'),'other staged\nother staged\nother staged\n');
  assert.deepEqual(f.git(f.repo,'log','-3','--format=%s').split('\n'),['chore(sync): save changes','chore(other): sync files','chore(skills): sync files']);
  assert.equal(f.git(f.repo,'status','--porcelain'),'');
});
for(const ignored of [true,false])test(`recreated deletion between groups blocks the later commit and both pushes (${ignored?'ignored':'not ignored'})`, t => {
  const f=fixture(t),path='.claude/skills/recreated',directory=join(f.repo,'.claude/skills');mkdirSync(directory,{recursive:true});mkdirSync(join(f.repo,'a'));
  writeFileSync(join(f.repo,path),'tracked before\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: track old skill');f.git(f.repo,'rm','--',path);
  writeFileSync(join(f.repo,'.gitignore'),'.env\nignored/\n'+(ignored?'.claude/skills/\n':''));writeFileSync(join(f.repo,'a/new.txt'),'first group\n');
  writeFileSync(join(f.repo,'.git/hooks/post-commit'),'#!/bin/sh\nmkdir -p .claude/skills\nprintf "concurrent secret\\n" > .claude/skills/recreated\n',{mode:0o700});
  f.config.repos[0].groups=[{path:'a',commitMessage:'chore(a): sync files'},{path:'.claude',commitMessage:'chore(skills): sync files'}];f.save();
  const tips=remoteHeads(f),result=f.invoke();assert.equal(result.status,1,result.stdout+result.stderr);assert.match(result.stdout,/overlap|staged.*unstaged/i);
  assert.deepEqual(remoteHeads(f),tips);assert.equal(f.git(f.repo,'log','-1','--format=%s'),'chore(a): sync files');
  assert.equal(f.git(f.repo,'show',`HEAD:${path}`),'tracked before');assert.equal(readFileSync(join(f.repo,path),'utf8'),'concurrent secret\n');
  assert.equal(f.git(f.repo,'diff','--cached','--name-only','--diff-filter=D'),path);
});
test('failed fetch leaves local state and both remotes untouched while attempting the other fetch', t => {
  const f=fixture(t),offline=f.remotes[0].url+'.offline';
  const mirror=advance(f,'mirror',{'remote.txt':'mirror update\n'});
  writeFileSync(join(f.repo,'tracked.txt'),'local pending\n');
  const sha=head(f),index=readFileSync(join(f.repo,'.git/index')),tips=remoteHeads(f);
  renameSync(f.remotes[0].url,offline);
  const r=f.invoke();renameSync(offline,f.remotes[0].url);
  assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);
  assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);assert.equal(readFileSync(join(f.repo,'tracked.txt'),'utf8'),'local pending\n');
  assert.deepEqual(remoteHeads(f),tips);assert.equal(f.git(f.repo,'rev-parse','refs/remotes/mirror/main'),mirror);
  assert.match(r.stdout,/origin.*fetch.*FAILED/i);assert.match(r.stdout,/mirror.*fetch.*OK/i);
  const retry=f.invoke();assert.equal(retry.status,0,retry.stdout+retry.stderr);allEqual(f);
});
test('local edits survive a nonconflicting remote merge', t => {
  const f=fixture(t),remote=advance(f,'origin',{'remote.txt':'remote\n'});
  writeFileSync(join(f.repo,'local.txt'),'local\n');
  f.git(f.repo,'config','pull.rebase','true');f.git(f.repo,'config','merge.autoStash','true');f.git(f.repo,'config','merge.ff','only');
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);
  assert.equal(readFileSync(join(f.repo,'local.txt'),'utf8'),'local\n');assert.equal(readFileSync(join(f.repo,'remote.txt'),'utf8'),'remote\n');
  f.git(f.repo,'merge-base','--is-ancestor',remote,'HEAD');assert.equal(f.git(f.repo,'rev-parse','HEAD^2'),remote);
  assert.equal(f.git(f.repo,'log','-1','--format=%s'),'chore(sync): merge origin');
  assert.equal(f.git(f.repo,'config','pull.rebase'),'true');assert.equal(f.git(f.repo,'stash','list'),'');
});
test('dry run reports changes without changing index HEAD or remotes', t => {
  const f=fixture(t);writeFileSync(join(f.repo,'tracked.txt'),'dry\n');
  const sha=head(f), index=readFileSync(join(f.repo,'.git/index'));
  const r=f.invoke('--dry-run');assert.equal(r.status,0,r.stdout+r.stderr);assert.match(r.stdout,/dry.run/i);
  assert.equal(head(f),sha);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);allEqual(f);
});
for (const state of ['branch','detached','merge','gitlink','remote']) test(`rejects unsafe ${state} before staging`, t => {
  const f=fixture(t);
  if(state==='branch')f.git(f.repo,'checkout','-b','other');
  if(state==='detached')f.git(f.repo,'checkout','--detach');
  if(state==='merge')writeFileSync(join(f.repo,'.git/MERGE_HEAD'),head(f)+'\n');
  if(state==='gitlink')f.git(f.repo,'update-index','--add','--cacheinfo',`160000,${head(f)},nested`);
  if(state==='remote')f.git(f.repo,'remote','set-url','mirror',join(f.dir,'wrong.git'));
  writeFileSync(join(f.repo,'tracked.txt'),'unsafe\n');
  const sha=head(f),index=readFileSync(join(f.repo,'.git/index'));const r=f.invoke();
  assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);
});
test('stale per-repository lock remains unchanged and prevents Git writes', t => {
  const f=fixture(t),state=join(f.dir,'state');mkdirSync(state);
  const key=createHash('sha256').update(realpathSync(f.repo)).digest('hex');const lock=join(state,`repo-${key}.lock`);writeFileSync(lock,'foreign owner');
  writeFileSync(join(f.repo,'tracked.txt'),'blocked\n');const sha=head(f);
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);assert.equal(head(f),sha);assert.equal(readFileSync(lock,'utf8'),'foreign owner');
});
test('failed commit hook blocks both pushes and preserves signing policy', t => {
  const f=fixture(t);writeFileSync(join(f.repo,'.git/hooks/pre-commit'),'#!/bin/sh\nexit 1\n',{mode:0o700});
  writeFileSync(join(f.repo,'tracked.txt'),'hook\n');const sha=head(f);
  const r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);allEqual(f);
  assert.equal(f.git(f.repo,'config','commit.gpgsign'),'false');
});
test('path groups preserve other staged changes and create separate commits', t => {
  const f=fixture(t);mkdirSync(join(f.repo,'agent-five'));mkdirSync(join(f.repo,'agent-six'));
  writeFileSync(join(f.repo,'agent-five','new\nfile.md'),'pa');writeFileSync(join(f.repo,'agent-six','new.md'),'pm');writeFileSync(join(f.repo,'shared.md'),'shared');
  f.git(f.repo,'add','agent-six','shared.md');
  f.config.repos[0].groups=[{path:'agent-five',commitMessage:'chore(agent-five): sync files'},{path:'agent-six',commitMessage:'chore(agent-six): sync files'}];f.save();
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);
  const messages=f.git(f.repo,'log','-3','--format=%s').split('\n');
  assert.deepEqual(messages,['chore(sync): save changes','chore(agent-six): sync files','chore(agent-five): sync files']);
  assert.equal(f.git(f.repo,'show','--format=','--name-only','HEAD~1'),'agent-six/new.md');
  assert.equal(f.git(f.repo,'status','--porcelain'),'');
});
test('a parent-tracked folder can contain old nested Git metadata without losing new exports', t => {
  const f=fixture(t);mkdirSync(join(f.repo,'Raw'));mkdirSync(join(f.repo,'Raw','meetings'));
  writeFileSync(join(f.repo,'Raw','meetings','old.md'),'old');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: archive');
  f.git(join(f.repo,'Raw','meetings'),'init','-b','old');
  const nested=readFileSync(join(f.repo,'Raw','meetings','.git','HEAD'));
  writeFileSync(join(f.repo,'Raw','meetings','old.md'),'changed');writeFileSync(join(f.repo,'Raw','meetings','new.md'),'new');
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);
  assert.deepEqual(readFileSync(join(f.repo,'Raw','meetings','.git','HEAD')),nested);
  assert.match(f.git(f.repo,'ls-files','Raw/meetings'),/new.md/);
});
test('one unsafe repo does not stop the next configured repository', t => {
  const f=fixture(t);f.config.repos.unshift({...f.config.repos[0],id:'bad',path:join(f.dir,'missing')});f.save();writeFileSync(join(f.repo,'tracked.txt'),'good\n');
  const r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);allEqual(f);assert.equal(f.git(f.repo,'show','HEAD:tracked.txt'),'good');
});
test('rejects invalid config before any repository changes', t => {
  const f=fixture(t);f.config.unexpected=true;f.save();const sha=head(f);
  const r=f.invoke('--check');assert.equal(r.status,1,r.stdout+r.stderr);assert.match(r.stderr,/unexpected|unknown/i);assert.equal(head(f),sha);
});
test('rejects a symlink log destination', t => {
  const f=fixture(t);mkdirSync(join(f.dir,'logs'));const other=join(f.dir,'other');writeFileSync(other,'preserve');symlinkSync(other,join(f.dir,'logs','brain.log'));
  const r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(readFileSync(other,'utf8'),'preserve');
});
test('renders a valid launch agent with absolute paths and 900 second interval', {skip: process.platform === 'darwin' ? false : 'plutil is macOS-only'}, t => {
  const f=fixture(t);const r=f.invoke('--render-launch-agent');assert.equal(r.status,0,r.stderr);assert.match(r.stdout,/<integer>900<\/integer>/);
  const plist=join(f.dir,'test.plist');writeFileSync(plist,r.stdout);const lint=spawnSync('/usr/bin/plutil',['-lint',plist],{encoding:'utf8'});assert.equal(lint.status,0,lint.stdout+lint.stderr);
  const parsed=spawnSync('/usr/bin/plutil',['-convert','json','-o','-',plist],{encoding:'utf8'});assert.equal(parsed.status,0,parsed.stderr);
  const {executable,prefixArgs}=engineCommand(f.env);assert.deepEqual(JSON.parse(parsed.stdout).ProgramArguments,[executable,...prefixArgs,'--config',f.configPath,'--state-dir',join(f.dir,'state'),'--log-dir',join(f.dir,'logs')]);
});
test('launch agent pins the configured SSH agent socket for signing and transport', {skip: process.platform === 'darwin' ? false : 'plutil is macOS-only'}, t => {
  const f=fixture(t);f.config.sshAuthSock=join(f.dir,'bitwarden-agent.sock');f.save();
  const r=f.invoke('--render-launch-agent');assert.equal(r.status,0,r.stdout+r.stderr);
  const plist=join(f.dir,'agent.plist');writeFileSync(plist,r.stdout);
  const parsed=spawnSync('/usr/bin/plutil',['-convert','json','-o','-',plist],{encoding:'utf8'});assert.equal(parsed.status,0,parsed.stderr);
  assert.equal(JSON.parse(parsed.stdout).EnvironmentVariables.SSH_AUTH_SOCK,f.config.sshAuthSock);
});
test('Git children receive the configured socket and an explicit SSH IdentityAgent option', t => {
  const f=fixture(t);f.config.sshAuthSock=join(f.dir,`Bitwarden agent's "quoted".sock`);f.save();
  const evidence=join(f.dir,'ssh-env.txt');
  writeFileSync(join(f.repo,'.git/hooks/pre-push'),`#!/bin/sh\nprintf '%s\\n%s\\n' "$SSH_AUTH_SOCK" "$GIT_SSH_COMMAND" >> '${evidence}'\n`,{mode:0o700});
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);
  const lines=readFileSync(evidence,'utf8').split('\n');assert.equal(lines[0],f.config.sshAuthSock);assert.ok(lines[1].includes('IdentityAgent='));
  const parsed=spawnSync('/bin/sh',['-c',lines[1]+' -F /dev/null -G fixture.invalid'],{env:f.env,encoding:'utf8'});assert.equal(parsed.status,0,parsed.stderr);
  assert.equal(parsed.stdout.split('\n').find(line=>line.startsWith('identityagent ')),`identityagent ${f.config.sshAuthSock}`);allEqual(f);
});
test('timeout terminates a hanging hook and blocks pushes', t => {
  const f=fixture(t);f.config.commandTimeoutSeconds=1;f.save();writeFileSync(join(f.repo,'.git/hooks/pre-commit'),'#!/bin/sh\nsleep 30\n',{mode:0o700});writeFileSync(join(f.repo,'tracked.txt'),'timeout\n');
  const sha=head(f),start=Date.now();const r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.ok(Date.now()-start<8000);assert.match(r.stdout+r.stderr,/timed out/i);assert.equal(head(f),sha);allEqual(f);
});
test('unavailable SSH signing key fails without unsigned fallback', t => {
  const f=fixture(t);f.git(f.repo,'config','commit.gpgsign','true');f.git(f.repo,'config','gpg.format','ssh');f.git(f.repo,'config','user.signingkey',join(f.dir,'missing-key'));
  const sha=head(f);writeFileSync(join(f.repo,'tracked.txt'),'signing\n');
  const r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);allEqual(f);assert.equal(f.git(f.repo,'config','commit.gpgsign'),'true');
});
test('refuses overlapping staged and unstaged versions without discarding the index snapshot', t => {
  const f=fixture(t);writeFileSync(join(f.repo,'tracked.txt'),'staged version\n');f.git(f.repo,'add','tracked.txt');writeFileSync(join(f.repo,'tracked.txt'),'before\n');
  const index=readFileSync(join(f.repo,'.git/index')),sha=head(f);const r=f.invoke();
  assert.equal(r.status,1,r.stdout+r.stderr);assert.match(r.stdout+r.stderr,/staged.*unstaged|overlap/i);assert.equal(head(f),sha);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);
  assert.equal(f.git(f.repo,'show',':tracked.txt'),'staged version');
});
test('rejects a later nested-repository group before committing earlier groups or modifying the real index', t => {
  const f=fixture(t);mkdirSync(join(f.repo,'a'));mkdirSync(join(f.repo,'b'));writeFileSync(join(f.repo,'a','new.md'),'first');
  f.git(join(f.repo,'b'),'init','-b','main');f.git(join(f.repo,'b'),'config','user.name','Fixture');f.git(join(f.repo,'b'),'config','user.email','fixture@example.test');writeFileSync(join(f.repo,'b','private.md'),'nested');f.git(join(f.repo,'b'),'add','.');f.git(join(f.repo,'b'),'commit','-m','chore: nested');
  f.config.repos[0].groups=[{path:'a',commitMessage:'chore(a): sync files'},{path:'b',commitMessage:'chore(b): sync files'}];f.save();
  const index=readFileSync(join(f.repo,'.git/index')),sha=head(f);const r=f.invoke();
  assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);allEqual(f);
});
test('candidate validation and dry run leave the real object database unchanged', t => {
  const f=fixture(t),objects=join(f.repo,'.git/objects');writeFileSync(join(f.repo,'brand-new.md'),'new object contents\n');
  const before=readdirSync(objects,{recursive:true}).sort();const r=f.invoke('--dry-run');assert.equal(r.status,0,r.stdout+r.stderr);
  assert.deepEqual(readdirSync(objects,{recursive:true}).sort(),before);
});
test('inherited Git routing variables cannot redirect writes into another clone', t => {
  const f=fixture(t),foreign=join(f.dir,'foreign');f.git(f.dir,'clone',f.repo,foreign);
  f.git(foreign,'config','user.name','Fixture');f.git(foreign,'config','user.email','fixture@example.test');f.git(foreign,'config','commit.gpgsign','false');
  f.git(foreign,'remote','set-url','origin',f.remotes[0].url);f.git(foreign,'remote','add','mirror',f.remotes[1].url);
  const initial=head(f),foreignHead=f.git(foreign,'rev-parse','HEAD');writeFileSync(join(f.repo,'tracked.txt'),'configured repo only\n');
  const r=f.invokeWithEnv([],{GIT_DIR:join(foreign,'.git'),GIT_WORK_TREE:f.repo});
  assert.equal(r.status,0,r.stdout+r.stderr);assert.notEqual(head(f),initial);assert.equal(f.git(foreign,'rev-parse','HEAD'),foreignHead);allEqual(f);
});

test('origin-ahead fast-forward reaches local and mirror without an empty commit', t => {
  const f=fixture(t),remote=advance(f,'origin',{'remote.txt':'origin\n'});
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);assert.equal(head(f),remote);allEqual(f);
  assert.equal(f.git(f.repo,'rev-list','--count','HEAD'),'2');
});
test('mirror-only commit reaches local and origin', t => {
  const f=fixture(t),remote=advance(f,'mirror',{'remote.txt':'mirror\n'});
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);assert.equal(head(f),remote);allEqual(f);
  assert.equal(readFileSync(join(f.repo,'remote.txt'),'utf8'),'mirror\n');
});
for(const name of ['origin','mirror'])test(`merged PR on ${name} reaches both remotes and preserves local edits`, t => {
  const f=fixture(t),clone=writer(f,name);f.git(clone,'switch','-c','feature');
  writeFileSync(join(clone,'pr.txt'),'merged PR\n');f.git(clone,'add','.');f.git(clone,'commit','-m','feat: PR change');
  f.git(clone,'switch','main');f.git(clone,'merge','--no-ff','-m','Merge pull request', 'feature');
  const merged=f.git(clone,'rev-parse','HEAD');assert.equal(f.git(clone,'rev-list','--parents','-n','1',merged).split(' ').length,3);
  f.git(clone,'push','origin','main');writeFileSync(join(f.repo,'local.txt'),'local pending\n');
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);f.git(f.repo,'merge-base','--is-ancestor',merged,'HEAD');
  assert.equal(readFileSync(join(f.repo,'pr.txt'),'utf8'),'merged PR\n');assert.equal(readFileSync(join(f.repo,'local.txt'),'utf8'),'local pending\n');
  const snapshot=head(f),retry=f.invoke();assert.equal(retry.status,0,retry.stdout+retry.stderr);assert.equal(head(f),snapshot);allEqual(f);
});
test('both remote histories merge in origin then mirror order regardless of config order', t => {
  const f=fixture(t),origin=advance(f,'origin',{'origin.txt':'origin\n'}),mirror=advance(f,'mirror',{'mirror.txt':'mirror\n'});
  f.config.repos[0].remotes.reverse();f.save();writeFileSync(join(f.repo,'local.txt'),'local\n');
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);
  assert.equal(f.git(f.repo,'rev-parse','HEAD^2'),mirror);assert.equal(f.git(f.repo,'rev-parse','HEAD^1^2'),origin);
  assert.equal(f.git(f.repo,'show','-s','--format=%s','HEAD^1'),'chore(sync): merge origin');
  assert.equal(f.git(f.repo,'show','-s','--format=%s','HEAD'),'chore(sync): merge mirror');
  for(const [file,contents] of [['origin.txt','origin\n'],['mirror.txt','mirror\n'],['local.txt','local\n']])assert.equal(readFileSync(join(f.repo,file),'utf8'),contents);
});
test('both fetches finish before any local commit', t => {
  const f=fixture(t),origin=advance(f,'origin',{'origin.txt':'origin\n'}),mirror=advance(f,'mirror',{'mirror.txt':'mirror\n'});
  writeFileSync(join(f.repo,'.git/hooks/pre-commit'),`#!/bin/sh\ntest "$(git rev-parse refs/remotes/origin/main)" = '${origin}' && test "$(git rev-parse refs/remotes/mirror/main)" = '${mirror}'\n`,{mode:0o700});
  writeFileSync(join(f.repo,'local.txt'),'local\n');
  const r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);
});
test('remote gitlink is rejected before local commit or merge', t => {
  const f=fixture(t),clone=writer(f,'mirror');
  f.git(clone,'update-index','--add','--cacheinfo',`160000,${head(f)},nested`);f.git(clone,'commit','-m','chore: remote gitlink');f.git(clone,'push','origin','main');
  writeFileSync(join(f.repo,'tracked.txt'),'local pending\n');
  const sha=head(f),index=readFileSync(join(f.repo,'.git/index')),tips=remoteHeads(f);
  const r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.match(r.stdout,/gitlink|submodule/i);
  assert.equal(head(f),sha);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);assert.deepEqual(remoteHeads(f),tips);
  assert.equal(readFileSync(join(f.repo,'tracked.txt'),'utf8'),'local pending\n');assert.equal(existsSync(join(f.repo,'nested')),false);
});
test('local and remote conflict preserves merge state and blocks both pushes', t => {
  const f=fixture(t);advance(f,'mirror',{'tracked.txt':'remote version\n'});writeFileSync(join(f.repo,'tracked.txt'),'local version\n');
  const tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.deepEqual(remoteHeads(f),tips);
  assert.ok(existsSync(join(f.repo,'.git/MERGE_HEAD')));assert.ok(f.git(f.repo,'ls-files','--unmerged').includes('tracked.txt'));
  const contents=readFileSync(join(f.repo,'tracked.txt'),'utf8');assert.ok(contents.includes('local version'));assert.ok(contents.includes('remote version'));
  assert.match(r.stdout,/manual|resolve.*conflict/i);
  const retry=f.invoke();assert.equal(retry.status,1,retry.stdout+retry.stderr);assert.deepEqual(remoteHeads(f),tips);assert.equal(readFileSync(join(f.repo,'tracked.txt'),'utf8'),contents);
});
test('origin and mirror conflict blocks both pushes after the origin fast-forward', t => {
  const f=fixture(t),origin=advance(f,'origin',{'tracked.txt':'origin version\n'});advance(f,'mirror',{'tracked.txt':'mirror version\n'});
  const tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.deepEqual(remoteHeads(f),tips);assert.equal(head(f),origin);
  assert.ok(existsSync(join(f.repo,'.git/MERGE_HEAD')));assert.ok(f.git(f.repo,'ls-files','--unmerged').includes('tracked.txt'));
});
test('ignored local file is not overwritten by fetched content', t => {
  const f=fixture(t),clone=writer(f,'mirror');writeFileSync(join(clone,'.env'),'remote tracked value\n');f.git(clone,'add','-f','.env');f.git(clone,'commit','-m','chore: track env');f.git(clone,'push','origin','main');
  writeFileSync(join(f.repo,'.env'),'local private value\n');
  const sha=head(f),tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);assert.deepEqual(remoteHeads(f),tips);
  assert.equal(readFileSync(join(f.repo,'.env'),'utf8'),'local private value\n');
});
for(const failure of ['hook','signing'])test(`merge ${failure} failure preserves policy and blocks pushes`, t => {
  const f=fixture(t);advance(f,'origin',{'remote.txt':'remote\n'});writeFileSync(join(f.repo,'local.txt'),'local\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: local');
  if(failure==='hook')writeFileSync(join(f.repo,'.git/hooks/pre-merge-commit'),'#!/bin/sh\nexit 1\n',{mode:0o700});
  else {f.git(f.repo,'config','commit.gpgsign','true');f.git(f.repo,'config','gpg.format','ssh');f.git(f.repo,'config','user.signingkey',join(f.dir,'missing-key'));}
  const sha=head(f),tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);assert.deepEqual(remoteHeads(f),tips);
  assert.equal(f.git(f.repo,'config','commit.gpgsign'),failure==='signing'?'true':'false');assert.ok(existsSync(join(f.repo,'.git/MERGE_HEAD')));
});
test('remote advancement after fetch rejects one push and converges on the next cycle', t => {
  const f=fixture(t),clone=writer(f,'origin'),marker=join(f.dir,'raced');
  writeFileSync(join(clone,'racing.txt'),'remote race\n');f.git(clone,'add','.');f.git(clone,'commit','-m','chore: racing update');const remote=f.git(clone,'rev-parse','HEAD');
  writeFileSync(join(f.repo,'.git/hooks/pre-push'),`#!/bin/sh\nif [ "$1" = origin ] && [ ! -e ${shellQuote(marker)} ]; then\n  : > ${shellQuote(marker)}\n  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR\n  /usr/bin/git -C ${shellQuote(clone)} push origin main || exit 1\nfi\n`,{mode:0o700});
  writeFileSync(join(f.repo,'local.txt'),'local\n');const first=f.invoke();assert.equal(first.status,1,first.stdout+first.stderr);
  assert.equal(remoteHead(f,'origin'),remote);assert.equal(remoteHead(f,'mirror'),head(f));
  const retry=f.invoke();assert.equal(retry.status,0,retry.stdout+retry.stderr);allEqual(f);f.git(f.repo,'merge-base','--is-ancestor',remote,'HEAD');
  assert.equal(readFileSync(join(f.repo,'racing.txt'),'utf8'),'remote race\n');assert.equal(readFileSync(join(f.repo,'local.txt'),'utf8'),'local\n');
});
test('a prior origin integration resumes without duplicate merges', t => {
  const f=fixture(t),origin=advance(f,'origin',{'origin.txt':'origin\n'}),mirror=advance(f,'mirror',{'mirror.txt':'mirror\n'});
  writeFileSync(join(f.repo,'local.txt'),'local\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: local');f.git(f.repo,'fetch','origin');f.git(f.repo,'merge','--no-edit','-m','chore: prior origin merge',origin);
  const prior=head(f),r=f.invoke();assert.equal(r.status,0,r.stdout+r.stderr);allEqual(f);
  assert.equal(f.git(f.repo,'rev-parse','HEAD^1'),prior);assert.equal(f.git(f.repo,'rev-parse','HEAD^2'),mirror);assert.equal(f.git(f.repo,'rev-list','--merges','--count','HEAD'),'2');
});
test('dry run with remote changes leaves refs and object database unchanged', t => {
  const f=fixture(t);advance(f,'mirror',{'remote.txt':'not fetched by dry run\n'});writeFileSync(join(f.repo,'local.txt'),'local pending\n');
  const sha=head(f),index=readFileSync(join(f.repo,'.git/index')),refs=f.git(f.repo,'for-each-ref'),objects=readdirSync(join(f.repo,'.git/objects'),{recursive:true}).sort(),tips=remoteHeads(f);
  const r=f.invoke('--dry-run');assert.equal(r.status,0,r.stdout+r.stderr);assert.match(r.stdout,/would fetch.*origin.*mirror/i);
  assert.equal(head(f),sha);assert.deepEqual(readFileSync(join(f.repo,'.git/index')),index);assert.equal(f.git(f.repo,'for-each-ref'),refs);
  assert.deepEqual(readdirSync(join(f.repo,'.git/objects'),{recursive:true}).sort(),objects);assert.deepEqual(remoteHeads(f),tips);
});
test('concurrent local edits remain intact when a merge hook fails', t => {
  const f=fixture(t);advance(f,'mirror',{'remote.txt':'remote\n'});writeFileSync(join(f.repo,'local.txt'),'local\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: local');
  writeFileSync(join(f.repo,'.git/hooks/pre-merge-commit'),'#!/bin/sh\nprintf "concurrent user edit\\n" > tracked.txt\nexit 1\n',{mode:0o700});
  const tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.deepEqual(remoteHeads(f),tips);
  assert.equal(readFileSync(join(f.repo,'tracked.txt'),'utf8'),'concurrent user edit\n');assert.ok(existsSync(join(f.repo,'.git/MERGE_HEAD')));
});
test('a successful merge with concurrent untracked edits still blocks pushes', t => {
  const f=fixture(t);advance(f,'mirror',{'remote.txt':'remote\n'});writeFileSync(join(f.repo,'local.txt'),'local\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: local');
  writeFileSync(join(f.repo,'.git/hooks/pre-merge-commit'),'#!/bin/sh\nprintf "concurrent\\n" > concurrent.txt\n',{mode:0o700});
  const tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.deepEqual(remoteHeads(f),tips);assert.equal(readFileSync(join(f.repo,'concurrent.txt'),'utf8'),'concurrent\n');
});
test('unrelated fetched histories are refused without a local commit or push', t => {
  const f=fixture(t),other=join(f.dir,'unrelated');mkdirSync(other);f.git(other,'init','-b','main');f.git(other,'config','user.name','Fixture');f.git(other,'config','user.email','fixture@example.test');
  writeFileSync(join(other,'other.txt'),'unrelated\n');f.git(other,'add','.');f.git(other,'commit','-m','chore: unrelated');f.git(other,'push',f.remotes[1].url,'+main:main');
  writeFileSync(join(f.repo,'local.txt'),'local pending\n');const sha=head(f),tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);assert.deepEqual(remoteHeads(f),tips);
  assert.equal(readFileSync(join(f.repo,'local.txt'),'utf8'),'local pending\n');assert.match(r.stdout,/unrelated|common ancestor/i);
});
test('saved rerere resolution cannot replace conflict contents during sync', t => {
  const f=fixture(t);advance(f,'origin',{'tracked.txt':'remote conflict version\n'});
  writeFileSync(join(f.repo,'tracked.txt'),'local conflict version\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: local conflict');const local=head(f);
  f.git(f.repo,'config','rerere.enabled','true');f.git(f.repo,'config','rerere.autoupdate','true');f.git(f.repo,'fetch','origin');
  const training=spawnSync('/usr/bin/git',['merge','--no-edit','origin/main'],{cwd:f.repo,env:f.env,encoding:'utf8'});assert.equal(training.status,1,training.stdout+training.stderr);
  writeFileSync(join(f.repo,'tracked.txt'),'remembered resolution\n');f.git(f.repo,'add','tracked.txt');f.git(f.repo,'commit','-m','chore: train saved resolution');
  // Restore only this disposable fixture to reproduce the same recorded conflict.
  f.git(f.repo,'reset','--hard',local);
  const tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.deepEqual(remoteHeads(f),tips);assert.ok(existsSync(join(f.repo,'.git/MERGE_HEAD')));
  const contents=readFileSync(join(f.repo,'tracked.txt'),'utf8');assert.ok(contents.includes('local conflict version'),contents);assert.ok(contents.includes('remote conflict version'),contents);assert.ok(contents.includes('<<<<<<<'),contents);
  assert.equal(f.git(f.repo,'config','rerere.enabled'),'true');assert.equal(f.git(f.repo,'config','rerere.autoupdate'),'true');
});
test('custom branch merge options cannot silently discard a remote history tree', t => {
  const f=fixture(t);advance(f,'origin',{'remote.txt':'remote work\n'});writeFileSync(join(f.repo,'local.txt'),'local work\n');f.git(f.repo,'add','.');f.git(f.repo,'commit','-m','chore: local');
  f.git(f.repo,'config','branch.main.mergeOptions','-s ours');
  const sha=head(f),tips=remoteHeads(f),r=f.invoke();assert.equal(r.status,1,r.stdout+r.stderr);assert.equal(head(f),sha);assert.deepEqual(remoteHeads(f),tips);
  assert.match(r.stdout,/mergeOptions|custom.*merge/i);assert.equal(f.git(f.repo,'config','branch.main.mergeOptions'),'-s ours');
});
