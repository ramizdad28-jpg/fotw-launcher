// Synthetic positive/negative controls for the hosted Windows E2E job.
// Run only AFTER the unmodified distributable has been copied and hashed.
// node preview/qa/fixture.cjs <disposable copy of preview/> <empty game directory>
// Both arguments must be disjoint children of RUNNER_TEMP.
'use strict';

const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs/promises');
const {spawnSync} = require('node:child_process');
const {createHash} = require('node:crypto');

assert.equal(process.platform, 'win32');
assert.equal(process.env.GITHUB_ACTIONS, 'true');
assert.equal(process.env.RUNNER_ENVIRONMENT, 'github-hosted');
assert(process.env.RUNNER_TEMP && path.isAbsolute(process.env.RUNNER_TEMP));
assert(process.env.GITHUB_WORKSPACE && path.isAbsolute(process.env.GITHUB_WORKSPACE));

const root = path.resolve(process.env.RUNNER_TEMP);
const workspace = path.resolve(process.env.GITHUB_WORKSPACE);
const exe = 'FallenOfTheWild.exe';
const version = '0.0.7-fixture';
const productionPin = '221ffec05931fea442f2ae3ba491bfab7f8bb40f7ca822e0a3606ac4850fdeec';
const appId = 'com.ramveric.studios.launcher.preview';
const sampleSave = 'RAMVERIC synthetic save, CI only\n';
const marker = 'started\n';
const digest = data => createHash('sha256').update(data).digest('hex');

function below(parent, child) {
  const relative = path.relative(parent, child);
  return !!relative && relative !== '..' && !relative.startsWith('..' + path.sep) && !path.isAbsolute(relative);
}

// Resolve every existing component. Refuse aliases, reparse links, alternate
// data streams and files linked to a different copy of the source tree.
async function checked(input, kind = 'directory') {
  assert(input && path.isAbsolute(input), 'Use an absolute path');
  const full = path.resolve(input);
  assert(below(root, full), 'Only a child of RUNNER_TEMP is allowed');
  assert(!below(workspace, full) && !below(full, workspace) && path.relative(full,workspace), 'Refusing checkout path');
  assert.equal(path.relative(root, await fs.realpath(root)), '', 'Unexpected runner temp alias');
  let file = root;
  for (const part of path.relative(root, full).split(path.sep)) {
    assert(!/[:*?"<>|]|[. ]$/.test(part), 'Ambiguous path segment');
    file = path.join(file, part);
    if (kind === 'create') {
      await fs.mkdir(file).catch(e => { if (e.code !== 'EEXIST') throw e; });
    }
    const s = await fs.lstat(file);
    assert(!s.isSymbolicLink(), 'Unexpected link');
    assert.equal(path.relative(file, await fs.realpath(file)), '', 'Unexpected reparse path');
    if (file === full && kind === 'file') {
      assert(s.isFile() && s.nlink === 1, 'Expected a separate regular file');
    } else {
      assert(s.isDirectory());
    }
  }
  return full;
}

async function makeStub() {
  const work = await fs.mkdtemp(path.join(root, 'rv-stub-'));
  // Append rather than overwrite so a second invocation can never be hidden
  // by a pre-existing, identical marker from the first successful launch.
  const source = [
    '#![windows_subsystem = "windows"]',
    'use std::io::Write;',
    'fn main() {',
    '    let mut m = std::fs::OpenOptions::new().create(true).append(true).open("started.txt").unwrap();',
    '    m.write_all(b"started\\n").unwrap();',
    '    m.sync_all().unwrap();',
    '}'
  ].join('\n');
  await fs.writeFile(path.join(work,'stub.rs'),source,{flag:'wx'});
  const compile = spawnSync('rustc', [
    '--edition=2021','-Copt-level=s','-Cdebuginfo=0','-Cstrip=symbols',
    'stub.rs','-o',exe
  ], {cwd:work, stdio:'inherit', windowsHide:true});
  if (compile.error) throw compile.error;
  assert.equal(compile.status,0,'Synthetic launcher target did not compile');
  const image = await fs.readFile(path.join(work,exe));
  assert.equal(image.toString('ascii',0,2),'MZ');
  return image;
}

async function prepare(copyPath, gamePath) {
  const copy = await checked(copyPath);
  assert(gamePath && path.isAbsolute(gamePath));
  const game = path.resolve(gamePath);
  assert(!below(copy,game) && !below(game,copy) && path.relative(copy,game), 'Use separate test directories');
  const install = await checked(path.join(copy,'src-tauri/src/install.rs'),'file');
  const config = await checked(path.join(copy,'src-tauri/tauri.conf.json'),'file');
  const inventory = await checked(path.join(copy,'fotw-0.0.7-files.json'),'file');
  const recovery = await checked(path.join(copy,'src-tauri/src/recover.rs'),'file');
  const recoverySource = await fs.readFile(recovery,'utf8');
  assert.equal(JSON.parse(await fs.readFile(inventory,'utf8')).length,44);
  assert.equal(recoverySource.split('Some("0.0.7".to_owned())').length,2);
  const text = await fs.readFile(install,'utf8');
  const pin = /(const\s+FOTW_INDEX_SHA256\s*:\s*&(?:'static\s+)?str\s*=\s*")([0-9a-f]{64})("\s*;)/g;
  const matches = [...text.matchAll(pin)];
  assert.equal(matches.length,1,'Expected a single named offline index pin');
  assert.equal(matches[0][2],productionPin,'Review the new release pin before generating another fixture');
  const app = JSON.parse(await fs.readFile(config,'utf8'));
  assert.equal(app.identifier,appId);
  assert.equal(app.app.windows.length,1);
  assert.equal(typeof app.app.windows[0].title,'string');

  await checked(game,'create');
  assert.deepEqual(await fs.readdir(game),[],'Test directory must be empty');
  const image = await makeStub();
  const entry = {path:exe, size:image.length, sha256:digest(image)};
  const index = {version, exe, args:[], files:{[exe]:entry}};
  const fingerprint = digest(JSON.stringify([version,exe,[],[[exe,entry.size,entry.sha256]]]));
  assert.notEqual(fingerprint,productionPin);
  await fs.writeFile(path.join(game,exe),image,{flag:'wx'});
  const saves = await checked(path.join(game,'FallenOfTheWild/Saved/SaveGames'),'create');
  const state = await checked(path.join(game,'.fotw'),'create');
  await fs.writeFile(path.join(saves,'check.sav'),sampleSave,{flag:'wx'});
  await fs.writeFile(path.join(state,'installed.json'),JSON.stringify(index),{flag:'wx'});

  // Keep the validator and all signature/key handling intact. Only the exact
  // synthetic reference data and the app identity differ in this disposable copy.
  app.identifier = appId + '.fixture';
  app.app.windows[0].title = 'RAMVERIC Launcher — TEST FIXTURE';
  const altered = text.replace(pin,(_,start,old,end) => start + fingerprint + end);
  assert.equal(altered.replace(fingerprint,productionPin),text);
  await fs.writeFile(config, JSON.stringify(app,null,2) + '\n');
  await fs.writeFile(install, altered);
  await fs.writeFile(inventory,JSON.stringify([[exe,entry.size]]));
  await fs.writeFile(recovery,recoverySource.replace('Some("0.0.7".to_owned())','Some("0.0.7-fixture".to_owned())'));
  console.log('TEST FIXTURE ONLY. Separate identity:', app.identifier, 'offline index SHA-256:', fingerprint);
}

async function verifySynthetic(folder, launched = false) {
  const game = await checked(folder);
  const read = async relative => fs.readFile(await checked(path.join(game,relative),'file'));
  assert.equal((await read('FallenOfTheWild/Saved/SaveGames/check.sav')).toString(), sampleSave);
  if (launched) assert.equal((await read('started.txt')).toString(), marker);
  const index = JSON.parse((await read('.fotw/installed.json')).toString());
  const bytes = await read(exe);
  assert.deepEqual(index,{
    version,exe,args:[],
    files:{[exe]:{path:exe,size:bytes.length,sha256:digest(bytes)}}
  },'Unexpected synthetic input');
  return {game,bytes};
}

// Only damage the one-file CI stub after its first successful launch. Keep
// its length unchanged so a size-only implementation fails the negative test.
async function damageSynthetic(folder) {
  const {game,bytes} = await verifySynthetic(folder,true);
  const target = await checked(path.join(game,exe),'file');
  const offset = bytes.length-1;
  const f = await fs.open(target,'r+');
  try {
    await f.write(Buffer.from([bytes[offset]^1]),0,1,offset);
    await f.sync();
  } finally {
    await f.close();
  }
  const changed = await fs.readFile(target);
  assert.equal(changed.length,bytes.length);
  assert.notEqual(digest(changed),digest(bytes));
}

if (require.main === module) {
  prepare(...process.argv.slice(2)).catch(e => {
    console.error(e);
    process.exitCode = 1;
  });
} else {
  module.exports = {verifySynthetic, damageSynthetic, marker};
}
