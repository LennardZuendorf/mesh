#!/usr/bin/env node
import {constants as C, mkdirSync, lstatSync, openSync, closeSync, readSync, fstatSync, readFileSync, writeFileSync, unlinkSync, realpathSync, existsSync, rmSync} from 'node:fs';
import {join, resolve, isAbsolute, dirname} from 'node:path';
import {homedir} from 'node:os';
import {createHash, randomUUID} from 'node:crypto';
import {spawn} from 'node:child_process';
import {pathToFileURL} from 'node:url';

const DEFAULT_CONFIG=join(homedir(),'.config/repo-sync/repos.json');
const DEFAULT_STATE=join(homedir(),'.local/state/repo-sync');
const DEFAULT_LOGS=join(homedir(),'Library/Logs/repo-sync');
const GIT='/usr/bin/git';
const childEnv={...process.env,GIT_OPTIONAL_LOCKS:'0',GIT_TERMINAL_PROMPT:'0',GCM_INTERACTIVE:'Never',SSH_ASKPASS_REQUIRE:'never',GIT_SSH_COMMAND:'/usr/bin/ssh -o BatchMode=yes -o ConnectTimeout=10'};
for(const key of ['GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE','GIT_COMMON_DIR','GIT_OBJECT_DIRECTORY','GIT_ALTERNATE_OBJECT_DIRECTORIES','GIT_NAMESPACE','GIT_CEILING_DIRECTORIES','GIT_DISCOVERY_ACROSS_FILESYSTEM','GIT_IMPLICIT_WORK_TREE','GIT_PREFIX','GIT_INTERNAL_SUPER_PREFIX','GIT_GRAFT_FILE','GIT_SHALLOW_FILE','GIT_QUARANTINE_PATH','GIT_REPLACE_REF_BASE','GIT_NO_REPLACE_OBJECTS','GIT_CONFIG','GIT_CONFIG_PARAMETERS','GIT_CONFIG_COUNT'])delete childEnv[key];
for(const key of Object.keys(childEnv))if(/^GIT_CONFIG_(KEY|VALUE)_/.test(key))delete childEnv[key];
const activeChildren=new Set();
const activeLocks=new Set();

function ensureDirectory(path) {
  mkdirSync(path,{recursive:true,mode:0o700});
  if(!lstatSync(path).isDirectory() || lstatSync(path).isSymbolicLink()) throw new Error(`Not a regular directory: ${path}`);
}
function regularRead(path,encoding='utf8') {
  const fd=openSync(path,C.O_RDONLY|C.O_NOFOLLOW|C.O_NONBLOCK);
  try {if(!fstatSync(fd).isFile())throw new Error(`Not a regular file: ${path}`);return readFileSync(fd,encoding);} finally {closeSync(fd);}
}
function lock(path) {
  let fd;
  try {fd=openSync(path,'wx',0o600);} catch(e) {if(e.code==='EEXIST')return null;throw e;}
  const token=randomUUID();const identity=fstatSync(fd);
  try {writeFileSync(fd,JSON.stringify({pid:process.pid,token,created:new Date().toISOString()})+'\n');} finally {closeSync(fd);}
  const owns=()=>{
    const current=lstatSync(path);
    return current.isFile()&&current.ino===identity.ino&&current.dev===identity.dev&&JSON.parse(regularRead(path)).token===token;
  };
  const release=()=>{
    activeLocks.delete(release);
    try {if(owns())unlinkSync(path);}catch(e){if(e.code!=='ENOENT')process.stderr.write(`Lock cleanup failed: ${e.message}\n`);}
  };
  release.owns=owns;
  activeLocks.add(release);return release;
}
// Wire format and overlap rules are shared with meshed-core::ownership.
// Read at most one byte past the limit, even if a file grows after fstat.
function readOwnershipFile(path,limit,privateFile=false) {
  const fd=openSync(path,C.O_RDONLY|C.O_NOFOLLOW|C.O_NONBLOCK);
  try {
    const m=fstatSync(fd);
    if(!m.isFile() || m.size>limit || (privateFile && (!owned(m)||m.nlink!==1)))throw new Error('Invalid backup ownership file');
    const data=Buffer.alloc(m.size+1);
    let used=0;
    while(used<data.length){
      const size=readSync(fd,data,used,data.length-used,null);
      if(!size)break;
      used+=size;
    }
    if(used!==m.size)throw new Error('Backup ownership file changed');
    return new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(data.subarray(0,used));
  } finally {closeSync(fd);}
}
const owned=m=>m.uid===process.geteuid() && !(m.mode&0o077);
const cleanPath=p=>typeof p==='string' && !p.includes('\0') && p!=='/' && isAbsolute(p) && resolve(p)===p;
const decimal=s=>typeof s==='string' && /^(0|[1-9][0-9]{0,19})$/.test(s) && BigInt(s)<=0xffffffffffffffffn;
function loadClaims(state) {
  const marker=join(state,'backup-claims.required'),payload=join(state,'backup-claims.json');
  if(!lstatSync(marker,{throwIfNoEntry:false})&&!lstatSync(payload,{throwIfNoEntry:false}))return null;
  try {
    const read=path=>readOwnershipFile(path,4*1024*1024,true);
    const pin=read(marker),data=read(payload);
    const record=JSON.parse(data);
    const {registry,revision,private_paths,claims}=record;
    const sha256=createHash('sha256').update(data).digest('hex');
    // Re-encode the exact schema to reject duplicate, missing or unknown fields.
    if(!owned(lstatSync(state)) || !cleanPath(registry) || !Number.isSafeInteger(revision) || revision<0
      || !Array.isArray(private_paths) || !private_paths.every(cleanPath) || !Array.isArray(claims)
      || pin!==JSON.stringify({version:1,registry,revision,sha256}))throw new Error();
    const ids=new Set(),identities=new Set(),paths=new Set();
    const checked=claims.map(({source_id,root,dev,ino,common_dir})=>{
      const identity=dev+':'+ino;
      if(typeof source_id!=='string' || !source_id || /\p{Cc}/u.test(source_id) || ids.has(source_id)
        || !decimal(dev) || !decimal(ino) || identities.has(identity) || !cleanPath(root) || paths.has(root)
        || (common_dir!==null && (!cleanPath(common_dir)||paths.has(common_dir)||root===common_dir)))throw new Error();
      ids.add(source_id);
      identities.add(identity);
      paths.add(root);
      if(common_dir)paths.add(common_dir);
      return {source_id,root,dev,ino,common_dir};
    });
    if(data!==JSON.stringify({registry,revision,private_paths,claims:checked}))throw new Error();
    return {paths:[...paths,...private_paths,registry,realpathSync(state)],identities};
  } catch {throw new Error('Invalid backup ownership state');}
}
function gitPath(base,name,prefix) {
  const line=readOwnershipFile(join(base,name),8192).replace(/[\r\n]+$/,'');
  const value=line.slice(prefix.length);
  if(!line.startsWith(prefix)||!value||/[\0\n\r]/.test(value))throw new Error('Invalid Git directory');
  const path=isAbsolute(value)?value:base+'/'+value;
  const canonical=realpathSync.native(path);
  if(canonical!==resolve(path)||!lstatSync(canonical).isDirectory())throw new Error('Invalid Git directory');
  return canonical;
}
function checkClaims(ownership,repo) {
  const root=realpathSync.native(repo.path);
  if(repo.path.split('/').includes('..') && realpathSync.native(resolve(repo.path))!==root)throw new Error('Ambiguous repository path');
  const overlaps=p=>ownership.paths.some(q=>p===q||p.startsWith(q+'/')||q.startsWith(p+'/'));
  if(overlaps(root)||overlaps(repo.path)||lstatSync(repo.path).isSymbolicLink())throw new Error('Backup ownership conflict');
  for(let p=root;;p=dirname(p)){
    const {dev,ino}=lstatSync(p,{bigint:true});
    if(ownership.identities.has(dev+':'+ino))throw new Error('Backup ownership conflict');
    if(p==='/')break;
  }
  const dotgit=join(root,'.git');
  const git=lstatSync(dotgit).isDirectory()?dotgit:gitPath(root,'.git','gitdir: ');
  const common=lstatSync(join(git,'commondir'),{throwIfNoEntry:false})?gitPath(git,'commondir',''):git;
  if(overlaps(common)||!lstatSync(join(git,'HEAD')).isFile()||!lstatSync(join(common,'objects')).isDirectory()
    ||!lstatSync(join(common,'refs')).isDirectory())throw new Error('Backup ownership conflict or unknown identity');
  return {...repo,path:root};
}
function logWriter(path) {
  const fd=openSync(path,C.O_WRONLY|C.O_APPEND|C.O_CREAT|C.O_NOFOLLOW|C.O_NONBLOCK,0o600);
  if(!fstatSync(fd).isFile()){closeSync(fd);throw new Error(`Not a regular log file: ${path}`);}
  return {write(message){const line=`${new Date().toISOString()} ${message}\n`;writeFileSync(fd,line);process.stdout.write(line);},close(){closeSync(fd);}};
}
function keys(object,allowed,label) {
  if(!object||typeof object!=='object'||Array.isArray(object))throw new Error(`${label} must be an object`);
  for(const k of Object.keys(object))if(!allowed.includes(k))throw new Error(`Unknown ${label} key: ${k}`);
}
function message(value) {
  if(typeof value!=='string'||value.length>50||!/^\w+(\([\w-]+\))?!?: [^\r\n]+$/.test(value))throw new Error('commitMessage must be a Conventional Commit subject, at most 50 characters');
}
export function validateConfig(config) {
  keys(config,['version','repos','commandTimeoutSeconds','sshAuthSock'],'config');
  if(config.sshAuthSock!==undefined&&(typeof config.sshAuthSock!=='string'||!isAbsolute(config.sshAuthSock)||/[\0\r\n]/.test(config.sshAuthSock)))throw new Error('sshAuthSock must be an absolute socket path without line breaks');
  if(config.version!==1||!Array.isArray(config.repos)||config.repos.length===0)throw new Error('Expected version 1 and nonempty repos array');
  const timeout=config.commandTimeoutSeconds??120;
  if(!Number.isInteger(timeout)||timeout<1||timeout>300)throw new Error('commandTimeoutSeconds must be an integer from 1 to 300');
  const ids=new Set(),paths=new Set();
  for(const r of config.repos) {
    keys(r,['id','path','branch','commitMessage','remotes','groups'],'repository');
    if(typeof r.id!=='string'||! /^[a-z0-9][a-z0-9_-]*$/.test(r.id)||ids.has(r.id))throw new Error('Repository IDs must be unique safe names');ids.add(r.id);
    if(typeof r.path!=='string'||!isAbsolute(r.path)||r.path.includes('\0')||paths.has(resolve(r.path)))throw new Error('Repository paths must be unique absolute paths');paths.add(resolve(r.path));
    if(typeof r.branch!=='string'||!r.branch||r.branch.startsWith('-')||r.branch==='HEAD')throw new Error('Invalid branch');
    message(r.commitMessage);
    if(!Array.isArray(r.remotes)||r.remotes.length!==2||!['origin','mirror'].every(n=>r.remotes.some(x=>x.name===n)))throw new Error('Exactly origin and mirror remotes are required');
    for(const remote of r.remotes) {
      keys(remote,['name','url'],'remote');
      if(typeof remote.url!=='string'||/[\r\n\0]/.test(remote.url)||! /^(https:\/\/|ssh:\/\/|[\w.-]+@[\w.-]+:|\/)/.test(remote.url))throw new Error('Remote URLs must use HTTPS, SSH, or an absolute local path');
      if(remote.url.startsWith('https://')) {const url=new URL(remote.url);if(url.username||url.password)throw new Error('Do not put credentials in configuration');}
    }
    const groups=r.groups??[];
    if(!Array.isArray(groups))throw new Error('groups must be an array');
    const prefixes=[];
    for(const g of groups) {
      keys(g,['path','commitMessage'],'group');
      if(typeof g.path!=='string'||! /^[\w.-]+(?:\/[\w.-]+)*$/.test(g.path)||g.path.split('/').some(x=>x==='.'||x==='..'))throw new Error('Group path must be a relative directory without dot segments');
      if(prefixes.some(p=>p===g.path||p.startsWith(g.path+'/')||g.path.startsWith(p+'/')))throw new Error('Group paths must not overlap');
      prefixes.push(g.path);message(g.commitMessage);
    }
  }
  return {...config,commandTimeoutSeconds:timeout};
}
function runGit(repo,args,timeout,input,extraEnv={}) {
  return new Promise((accept,reject)=>{
    const child=spawn(GIT,['--literal-pathspecs',...args],{cwd:repo,env:{...childEnv,...extraEnv},detached:true,stdio:['pipe','pipe','pipe']});
    activeChildren.add(child);
    let out=[],err=[],size=0,timedOut=false,overflow=false,killTimer;
    const kill=()=>{try{process.kill(-child.pid,'SIGKILL');}catch(e){if(e.code!=='ESRCH')throw e;}};
    const timer=setTimeout(()=>{timedOut=true;kill();},timeout*1000);
    const collect=(bucket)=>(chunk)=>{size+=chunk.length;if(size>16*1024*1024){overflow=true;kill();}else bucket.push(chunk);};
    child.stdout.on('data',collect(out));child.stderr.on('data',collect(err));
    child.stdin.on('error',()=>{});child.stdin.end(input);
    child.on('error',e=>{clearTimeout(timer);clearTimeout(killTimer);activeChildren.delete(child);reject(e);});
    child.on('close',(code,signal)=>{clearTimeout(timer);activeChildren.delete(child);const result={code,stdout:Buffer.concat(out).toString('utf8'),stderr:Buffer.concat(err).toString('utf8')};
      if(timedOut)reject(new Error(`Git ${args[0]} timed out after ${timeout}s`));
      else if(overflow)reject(new Error('Git output exceeded 16 MiB'));
      else if(signal)reject(new Error(`Git terminated by ${signal}`));else accept(result);
    });
  });
}
const splitNul=value=>value.split('\0').filter(Boolean);
async function preflight(repo,git) {
  const canonical=realpathSync(repo.path);
  const root=await git(['rev-parse','--show-toplevel']);
  if(realpathSync(root.trim())!==canonical)throw new Error('Configured path is not the repository root');
  await git(['check-ref-format','--branch',repo.branch]);
  const branch=(await git(['symbolic-ref','--quiet','--short','HEAD'])).trim();
  if(branch!==repo.branch)throw new Error(`Expected branch ${repo.branch}, found ${branch}`);
  if((await git(['config','--get','--default','',`branch.${repo.branch}.mergeOptions`])).trim())throw new Error('Custom branch mergeOptions are unsupported; review that Git configuration before enabling automatic merges');
  const gitDir=(await git(['rev-parse','--absolute-git-dir'])).trim();
  for(const name of ['MERGE_HEAD','CHERRY_PICK_HEAD','REVERT_HEAD','REBASE_HEAD','BISECT_START','rebase-apply','rebase-merge','sequencer','index.lock'])if(existsSync(join(gitDir,name)))throw new Error(`Git operation or lock exists: ${name}`);
  if((await git(['ls-files','--unmerged','-z'])).length)throw new Error('Unmerged index entries exist');
  const index=splitNul(await git(['ls-files','--stage','-z']));
  if(index.some(entry=>entry.startsWith('160000 ')))throw new Error('Gitlinks/submodules exist; repair their parent tracking before enabling sync');
  for(const remote of repo.remotes)for(const direction of [[],['--push']]) {
    const urls=(await git(['remote','get-url',...direction,'--all',remote.name])).trim().split('\n');
    if(urls.length!==1||urls[0]!==remote.url)throw new Error(`Unexpected ${remote.name} ${direction.length?'push':'fetch'} URL`);
  }
  await git(['var','GIT_AUTHOR_IDENT']);await git(['var','GIT_COMMITTER_IDENT']);
  return (await git(['rev-parse','HEAD'])).trim();
}
async function assertNoRecreatedDeletions(repo,git) {
  const deleted=splitNul(await git(['diff','--cached','--diff-filter=D','--name-only','--no-renames','-z']));
  for(const path of deleted) {
    let present=false;
    try {lstatSync(join(repo.path,path));present=true;}catch(e){if(e.code!=='ENOENT')throw e;}
    if(present)throw new Error('Overlapping staged and unstaged paths; a staged deletion was recreated; commit or restage those paths explicitly first');
  }
}
async function changedPaths(git,repo) {
  await assertNoRecreatedDeletions(repo,git);
  const staged=splitNul(await git(['diff','--cached','--name-only','--no-renames','-z']));
  const working=[...splitNul(await git(['diff','--name-only','--no-renames','-z'])),...splitNul(await git(['ls-files','--others','--exclude-standard','-z']))];
  const stagedSet=new Set(staged);
  if(working.some(path=>stagedSet.has(path)))throw new Error('Overlapping staged and unstaged paths; commit or restage those paths explicitly first');
  return [...new Set([...staged,...working])].sort((a,b)=>Buffer.compare(Buffer.from(a),Buffer.from(b)));
}
async function stagePaths(paths,git,env) {
  const tracked=new Set(splitNul(await git(['ls-files','--cached','-z'],undefined,env)));
  const untracked=new Set(splitNul(await git(['ls-files','--others','--exclude-standard','-z'],undefined,env)));
  for(const [flag,candidates] of [['-u',tracked],['-A',untracked]]) {
    const selected=paths.filter(path=>candidates.has(path));
    if(selected.length)await git([...(env?['-c','core.splitIndex=false']:[]),'add',flag,'--pathspec-from-file=-','--pathspec-file-nul'],selected.join('\0')+'\0',env);
  }
}
async function validateCandidate(paths,git,options) {
  if(paths.length===0)return;
  const indexPath=(await git(['rev-parse','--path-format=absolute','--git-path','index'])).trim();
  const candidate=join(options.stateDir,`candidate-${randomUUID()}.index`);
  const objects=candidate+'.objects';
  const existingObjects=(await git(['rev-parse','--path-format=absolute','--git-path','objects'])).trim();
  const fd=openSync(candidate,'wx',0o600);
  try {writeFileSync(fd,regularRead(indexPath,null));}finally{closeSync(fd);}
  try {
    mkdirSync(objects,{mode:0o700});
    const env={GIT_INDEX_FILE:candidate,GIT_OBJECT_DIRECTORY:objects,GIT_ALTERNATE_OBJECT_DIRECTORIES:JSON.stringify(existingObjects)};
    await stagePaths(paths,git,env);
    const entries=splitNul(await git(['ls-files','--stage','-z'],undefined,env));
    if(entries.some(entry=>entry.startsWith('160000 ')))throw new Error('Candidate snapshot contains a nested repository; real index and HEAD were not changed');
  }finally{for(const path of [candidate,candidate+'.lock'])try{unlinkSync(path);}catch(e){if(e.code!=='ENOENT')throw e;}rmSync(objects,{recursive:true,force:true});}
}
const remoteOrder=['origin','mirror'];
async function fetchRemoteTips(repo,git,log) {
  const tips=new Map();
  for(const name of remoteOrder) {
    try {
      const ref=`refs/remotes/${name}/${repo.branch}`;
      await git(['fetch','--no-tags','--no-recurse-submodules','--no-write-fetch-head','--no-auto-maintenance',name,`+refs/heads/${repo.branch}:${ref}`]);
      const sha=(await git(['rev-parse','--verify',`${ref}^{commit}`])).trim();
      tips.set(name,sha);log.write(`${repo.id}: ${name} fetch OK ${sha}`);
    }catch(e){log.write(`${repo.id}: ${name} fetch FAILED: ${e.message}`);}
  }
  if(tips.size!==remoteOrder.length)throw new Error('Fetch failed; no local commits, merges, or pushes performed. Both remotes must be reachable; retry later');
  return tips;
}
async function assertSafeTree(git,label,sha) {
  const entries=splitNul(await git(['ls-tree','-rz',sha]));
  if(entries.some(entry=>entry.startsWith('160000 ')))throw new Error(`${label} contains gitlinks/submodules; no merge or push performed`);
}
function gitFailure(args,result) {
  return new Error(`Git ${args.join(' ')} failed (${result.code}): ${(result.stderr||result.stdout).trim()}`);
}
async function isAncestor(gitResult,older,newer) {
  const args=['merge-base','--is-ancestor',older,newer],result=await gitResult(args);
  if(result.code===0)return true;
  if(result.code===1)return false;
  throw gitFailure(args,result);
}
async function assertRelated(gitResult,local,remote,name) {
  const args=['merge-base',local,remote],result=await gitResult(args);
  if(result.code===1)throw new Error(`${name} has unrelated history (no common ancestor); manual reconciliation required before any local commit or push`);
  if(result.code!==0)throw gitFailure(args,result);
}
async function assertReadyToPush(repo,expectedHead,git) {
  if(await preflight(repo,git)!==expectedHead)throw new Error('Branch or HEAD moved concurrently; no further merges or pushes performed');
  if((await git(['status','--porcelain=v1','-z','--untracked-files=normal'])).length)throw new Error('Working tree or index changed concurrently; preserve the edits and retry when clean; no pushes performed');
  await assertSafeTree(git,'Local HEAD',expectedHead);
}
async function mergeCapturedTip(repo,name,sha,current,gitResult,git,log) {
  if(await isAncestor(gitResult,sha,current)){log.write(`${repo.id}: ${name} merge already incorporated ${sha}`);return current;}
  const fastForward=await isAncestor(gitResult,current,sha);
  try {
    const args=['merge',fastForward?'--ff-only':'--no-ff','--no-edit','--no-autostash','--no-overwrite-ignore','--no-rerere-autoupdate'];
    if(!fastForward)args.push('-m',`chore(sync): merge ${name}`);
    args.push(sha);await git(['-c','rerere.enabled=false',...args]);
    const merged=(await git(['rev-parse','HEAD'])).trim();
    if(fastForward) {
      if(merged!==sha)throw new Error('HEAD moved during fast-forward');
    }else {
      const parents=(await git(['rev-list','--parents','-n','1',merged])).trim().split(' ');
      if(parents.length!==3||parents[1]!==current||parents[2]!==sha)throw new Error('HEAD moved during merge');
    }
    log.write(`${repo.id}: ${name} merge ${fastForward?'fast-forward':'OK'} ${merged}`);
    return merged;
  }catch(e){
    throw new Error(`${name} merge failed: ${e.message}. No pushes performed; Git state and files were preserved. Manual recovery: stop the scheduler and inspect git status; resolve and commit an in-progress merge before retrying. No automatic merge abort or reset was attempted`);
  }
}
async function syncRepo(repo,config,options) {
  const hash=createHash('sha256').update(realpathSync(repo.path)).digest('hex');
  const release=lock(join(options.stateDir,`repo-${hash}.lock`));
  if(!release){process.stdout.write(`${repo.id}: sync lock occupied; skipped\n`);return true;}
  let log;
  try {
    log=logWriter(join(options.logDir,`${repo.id}.log`));
    const gitResult=(args,input,env)=>runGit(repo.path,args,config.commandTimeoutSeconds,input,env);
    const git=async(args,input,env)=>{const result=await gitResult(args,input,env);if(result.code!==0)throw gitFailure([args[0]],result);return result.stdout;};
    const initial=await preflight(repo,git);
    if(options.dryRun){
      const paths=await changedPaths(git,repo);await validateCandidate(paths,git,options);
      log.write(`${repo.id}: dry-run: ${paths.length} changed paths; ${repo.groups?.length??0} explicit groups; HEAD ${initial}; would fetch and reconcile origin then mirror before pushing; remote state/auth/signing not tested`);return true;
    }
    const tips=await fetchRemoteTips(repo,git,log);
    for(const [name,sha] of tips){await assertSafeTree(git,`${name} fetched tree`,sha);await assertRelated(gitResult,initial,sha,name);}
    if(await preflight(repo,git)!==initial)throw new Error('Branch or HEAD moved during fetch; no local commits, merges, or pushes performed');
    const paths=await changedPaths(git,repo);
    await validateCandidate(paths,git,options);
    const remaining=new Set(paths);
    const groups=[];
    for(const group of repo.groups??[]) {
      const members=paths.filter(p=>p===group.path||p.startsWith(group.path+'/'));
      members.forEach(p=>remaining.delete(p));groups.push({paths:members,message:group.commitMessage});
    }
    groups.push({paths:[...remaining],message:repo.commitMessage});
    let current=initial;
    for(const group of groups) {
      if(group.paths.length===0)continue;
      if((await git(['rev-parse','HEAD'])).trim()!==current||(await git(['symbolic-ref','--quiet','--short','HEAD'])).trim()!==repo.branch)throw new Error('Branch or HEAD moved concurrently; no further commits, merges, or pushes performed');
      const input=group.paths.join('\0')+'\0';
      await assertNoRecreatedDeletions(repo,git);
      await stagePaths(group.paths,git);
      if(splitNul(await git(['ls-files','--stage','-z'])).some(x=>x.startsWith('160000 ')))throw new Error('Gitlinks appeared after preflight; no further commits or pushes performed');
      const staged=new Set(splitNul(await git(['diff','--cached','--name-only','--no-renames','-z'])));
      if(group.paths.some(p=>staged.has(p))) {
        await assertNoRecreatedDeletions(repo,git);
        await git(['commit','--only','--pathspec-from-file=-','--pathspec-file-nul','-m',group.message],input);
        current=(await git(['rev-parse','HEAD'])).trim();log.write(`${repo.id}: committed ${current} (${group.message})`);
      }
    }
    for(const name of remoteOrder){
      await assertReadyToPush(repo,current,git);
      current=await mergeCapturedTip(repo,name,tips.get(name),current,gitResult,git,log);
    }
    const snapshot=current;
    await assertReadyToPush(repo,snapshot,git);
    let ok=true;
    for(const remote of remoteOrder.map(name=>repo.remotes.find(r=>r.name===name))) {
      try {const result=await runGit(repo.path,['push','--porcelain',remote.name,`${snapshot}:refs/heads/${repo.branch}`],config.commandTimeoutSeconds);
        if(result.code!==0)throw new Error((result.stderr||result.stdout).trim());log.write(`${repo.id}: ${remote.name} OK ${snapshot}`);
      }catch(e){ok=false;log.write(`${repo.id}: ${remote.name} FAILED: ${e.message}`);}
    }
    return ok;
  }catch(e){if(log)log.write(`${repo.id}: FAILED: ${e.message}`);else process.stderr.write(`${repo.id}: FAILED: ${e.message}\n`);return false;}
  finally{log?.close();release();}
}
function xml(value){return String(value).replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;').replaceAll("'",'&apos;');}
export function renderLaunchAgent(options,config={}) {
  const args=[realpathSync(process.execPath),realpathSync(process.argv[1]),'--config',options.config,'--state-dir',options.stateDir,'--log-dir',options.logDir];
  const sshEnvironment=config.sshAuthSock?`<key>EnvironmentVariables</key><dict><key>SSH_AUTH_SOCK</key><string>${xml(config.sshAuthSock)}</string></dict>\n`:'';
  return `<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0"><dict>\n<key>Label</key><string>com.lennarddib.repo-sync</string>\n<key>ProgramArguments</key><array>${args.map(a=>`<string>${xml(a)}</string>`).join('')}</array>\n${sshEnvironment}<key>StartInterval</key><integer>900</integer>\n<key>RunAtLoad</key><true/>\n<key>ProcessType</key><string>Background</string>\n<key>StandardOutPath</key><string>${xml(join(options.logDir,'scheduler.log'))}</string>\n<key>StandardErrorPath</key><string>${xml(join(options.logDir,'scheduler-error.log'))}</string>\n</dict></plist>\n`;
}
function parseArgs(argv) {
  const o={config:DEFAULT_CONFIG,stateDir:DEFAULT_STATE,logDir:DEFAULT_LOGS};
  const values={'--config':'config','--state-dir':'stateDir','--log-dir':'logDir','--repo':'repo'};
  for(let i=0;i<argv.length;i++) {
    const arg=argv[i];
    if(values[arg]){if(!argv[i+1]||argv[i+1].startsWith('--'))throw new Error(`Missing value for ${arg}`);o[values[arg]]=argv[++i];}
    else if(arg==='--check')o.check=true;else if(arg==='--dry-run')o.dryRun=true;else if(arg==='--render-launch-agent')o.render=true;else if(arg==='--help')o.help=true;else throw new Error(`Unknown argument: ${arg}`);
  }
  if([o.check,o.dryRun,o.render].filter(Boolean).length>1)throw new Error('Choose one of --check, --dry-run, --render-launch-agent');
  for(const name of ['config','stateDir','logDir'])o[name]=resolve(o[name]);
  return o;
}
export async function main(argv=process.argv.slice(2)) {
  const options=parseArgs(argv);
  if(options.help){process.stdout.write('repo-sync [--config PATH] [--repo ID] [--check | --dry-run | --render-launch-agent]\nDefault: fetch both remotes, commit eligible changes, merge both histories, and push. Read README before activating.\n');return 0;}
  if(options.check||options.render){const config=validateConfig(JSON.parse(regularRead(options.config)));if(options.render)process.stdout.write(renderLaunchAgent(options,config));else process.stdout.write(`Configuration OK: ${config.repos.map(r=>r.id).join(', ')}\n`);return 0;}
  ensureDirectory(options.stateDir);ensureDirectory(options.logDir);
  const release=lock(join(options.stateDir,'runner.lock'));
  if(!release){process.stdout.write('Global sync lock occupied; skipped\n');return 0;}
  try {
    const ownership=loadClaims(options.stateDir);
    const config=validateConfig(JSON.parse(regularRead(options.config)));
    if(config.sshAuthSock){
      childEnv.SSH_AUTH_SOCK=config.sshAuthSock;
      const option='IdentityAgent="'+config.sshAuthSock.replaceAll('\\','\\\\').replaceAll('"','\\"')+'"';
      childEnv.GIT_SSH_COMMAND='/usr/bin/ssh -o BatchMode=yes -o ConnectTimeout=10 -o '+"'"+option.replaceAll("'","'\\''")+"'";
    }
    const repos=options.repo?config.repos.filter(r=>r.id===options.repo):config.repos;
    if(!repos.length)throw new Error(`Unknown repository: ${options.repo}`);
    let ok=true;
    for(const repo of repos){
      if(!release.owns())throw new Error('Lost global sync lock');
      try{
        const admitted=ownership?checkClaims(ownership,repo):repo;
        if(!await syncRepo(admitted,config,options))ok=false;
      }catch(e){ok=false;process.stderr.write(`${repo.id}: FAILED: ${e.message}\n`);}
    }
    return ok?0:1;
  }finally{release();}
}
if(process.argv[1]&&import.meta.url===pathToFileURL(resolve(process.argv[1])).href) {
  for(const signal of ['SIGINT','SIGTERM'])process.once(signal,()=>{for(const child of activeChildren)try{process.kill(-child.pid,'SIGKILL');}catch{}for(const release of [...activeLocks])release();process.exit(signal==='SIGINT'?130:143);});
  try{process.exitCode=await main();}catch(e){process.stderr.write(`repo-sync: ${e.message}\n`);process.exitCode=1;}
}
