// Run only on a fresh Windows GitHub-hosted runner. No dev server, injected
// application code, production credentials or real installations are involved.
// node preview/qa/windows.cjs <absolute exe> <evidence directory> [synthetic fixture]
'use strict';

const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const fs = require('node:fs/promises');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { chromium } = require('playwright-core');
const controls = require('./controls.cjs');

assert.equal(process.platform, 'win32', 'Windows is required');
assert.equal(process.env.GITHUB_ACTIONS, 'true', 'This test runs in CI');
assert.equal(process.env.RUNNER_ENVIRONMENT, 'github-hosted', 'Use a disposable GitHub runner');
const [binary, destination, synthetic] = process.argv.slice(2);
assert(binary && path.isAbsolute(binary) && destination, 'Pass an absolute path to the executable and an evidence directory');
const out = path.resolve(destination, synthetic ? 'fixture' : '.');
const games = {
  fotw: 'Fallen of the Wild',
  backrooms: 'Backrooms: Recovered',
  civifront: 'CIVIFRONT',
  wings: 'WINGS & WRECKAGE'
};
const report = {
  binary: path.basename(binary), os: os.release(), fixture: !!synthetic,
  started: new Date().toISOString(), native: [], layouts: [], captures: [],
  tests: [], pageErrors: [], blockedConnections: 0
};
let scratch;
let deny;
let phase = 'start';
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const normalize = s => s.replace(/[\s:]/gu, '').toUpperCase();
const trace = message => {
  report.tests.push(message);
  console.log('PASS', message);
};

async function eventually(fn, label, timeout = 12000) {
  const end = Date.now() + timeout;
  let last;
  do {
    try {
      const result = await fn();
      if (result) return result;
    } catch (e) {
      last = e;
    }
    await delay(120);
  } while (Date.now() < end);
  throw new Error('Timed out waiting for ' + label + (last ? ' (' + last.message + ')' : ''));
}

function listen(server) {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(server.address().port));
  });
}

async function start(factor) {
  phase = 'WebView2 start ' + factor;
  const holder = net.createServer();
  const port = await listen(holder);
  await new Promise(resolve => holder.close(resolve));
  const remote = 'http://127.0.0.1:' + port;
  const profile = await fs.mkdtemp(path.join(scratch, 'webview-'));
  const sink = 'http://127.0.0.1:' + deny.address().port;
  const env = {};
  // Never pass repository credentials or Actions runtime tokens to the app.
  const allowed = /^(PATH|PATHEXT|SYSTEMROOT|WINDIR|COMSPEC|SYSTEMDRIVE|HOMEDRIVE|HOMEPATH|USERPROFILE|USERNAME|COMPUTERNAME|PROCESSOR_ARCHITECTURE|NUMBER_OF_PROCESSORS|PROGRAMFILES(?:\(X86\))?|PROGRAMW6432|PROGRAMDATA|PUBLIC|COMMONPROGRAMFILES(?:\(X86\))?|COMMONPROGRAMW6432|ALLUSERSPROFILE)$/i;
  for (const [k, v] of Object.entries(process.env)) if (allowed.test(k)) env[k] = v;
  Object.assign(env, {
    APPDATA: path.join(scratch, 'roaming'),
    LOCALAPPDATA: path.join(scratch, 'local'),
    TEMP: scratch,
    TMP: scratch,
    HTTP_PROXY: sink, HTTPS_PROXY: sink, ALL_PROXY: sink,
    NO_PROXY: '127.0.0.1,localhost,::1,tauri.localhost,ipc.localhost',
    WEBVIEW2_USER_DATA_FOLDER: profile,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: [
      '--remote-debugging-address=127.0.0.1', '--remote-debugging-port=' + port,
      '--proxy-server=' + sink, '--proxy-bypass-list=localhost;127.0.0.1;tauri.localhost;ipc.localhost',
      '--force-device-scale-factor=' + factor, '--disable-renderer-backgrounding',
      '--disable-background-timer-throttling', '--disable-backgrounding-occluded-windows',
      '--disable-gpu'
    ].join(' ')
  });
  await Promise.all([env.APPDATA, env.LOCALAPPDATA].map(dir => fs.mkdir(dir, {recursive:true})));
  const child = spawn(binary, [], { cwd: scratch, env, stdio: 'ignore' });
  let spawnError;
  child.once('error', e => { spawnError = e; });
  const session = {child};
  try {
    await eventually(async () => {
      if (spawnError || child.exitCode !== null) return true;
      const r = await fetch(remote + '/json/version', {signal: AbortSignal.timeout(1000)});
      return r.ok && (await r.json()).webSocketDebuggerUrl;
    }, 'local CDP endpoint', 30000);
    if (spawnError) throw spawnError;
    assert.equal(child.exitCode, null, 'Preview exited before the WebView2 connection');
    const browser = session.browser = await chromium.connectOverCDP(remote, {timeout: 20000, noDefaults: true});
    session.page = await eventually(() =>
      browser.contexts().flatMap(c => c.pages()).find(p => /^https?:\/\/tauri\.localhost(?:\/|$)/.test(p.url())),
      'embedded tauri.localhost page', 20000);
    const page = session.page;
    page.setDefaultTimeout(7500);
    page.on('pageerror', e => report.pageErrors.push(e.message.slice(0, 1000)));
    await page.bringToFront().catch(() => {});
    session.cdp = await page.context().newCDPSession(page);
    await page.locator('body[data-page="fotw"]').waitFor({state:'attached', timeout:20000});
    const metrics = await page.evaluate(() => ({
      width: innerWidth, height: innerHeight, dpr: devicePixelRatio,
      tauri: typeof window.__TAURI__?.core?.invoke === 'function'
    }));
    assert(metrics.tauri, 'Missing the native Tauri bridge');
    const native = {requested:factor, ...metrics, engine:browser.version()};
    report.native.push(native);
    console.log('WEBVIEW', JSON.stringify(native));
    await page.locator('#nav-fotw').waitFor();
    return session;
  } catch (e) {
    await diagnose(session);
    await teardown(session);
    throw e;
  }
}

async function teardown({child, browser}) {
  if (child.exitCode === null && !child.killed) child.kill();
  if (browser) await browser.close().catch(() => {});
}

async function closeWindow(session) {
  const {page, child} = session;
  phase = 'close and persist settings';
  try {
    await page.locator('#close-window').click({noWaitAfter:true});
  } catch (e) {
    if (!page.isClosed() && child.exitCode === null) throw e;
  }
  await eventually(() => child.exitCode !== null, 'Preview EXE exit');
  assert.equal(child.exitCode, 0, 'App terminated abnormally');
}

async function run(factor, scenario) {
  const session = await start(factor);
  try {
    await scenario(session);
    await closeWindow(session);
  } catch (e) {
    await diagnose(session);
    throw e;
  } finally {
    await teardown(session);
  }
}

async function diagnose({page, cdp, browser, child}) {
  console.error('Failure during', phase, 'exit code', child.exitCode);
  if (!page) {
    const script = 'Get-Process -Id ' + child.pid + ' -ErrorAction SilentlyContinue | Select-Object ProcessName,MainWindowTitle,Responding,SessionId; Get-CimInstance Win32_Process -Filter "ParentProcessId=' + child.pid + '" | ForEach-Object {Write-Host $_.Name ( $_.CommandLine -match "remote-debugging-port=" ) }';
    const result = spawnSync('pwsh',['-NoProfile','-Command',script],{encoding:'utf8',windowsHide:true});
    console.log('Window and WebView2 debug presence',result.stdout?.slice(0,600));
  }
  if (!page && browser) {
    console.error('Pages:', browser.contexts().flatMap(c => c.pages()).map(p => p.url().split('?')[0]));
  }
  if (!page || page.isClosed()) return;
  await page.evaluate(() => ({
    page: document.body?.dataset.page, theme: document.documentElement.dataset.theme,
    width: innerWidth, height: innerHeight, text: document.body?.innerText.slice(0, 1400)
  })).then(console.error).catch(() => {});
  if (cdp) {
    const data = await cdp.send('Page.captureScreenshot', {format:'png'}).catch(() => null);
    if (data) await fs.writeFile(path.join(out,'failure.png'), Buffer.from(data.data,'base64'));
  }
}

async function settle(page) {
  await page.evaluate(async () => {
    await document.fonts.ready;
    await Promise.all([...document.images]
      .filter(i => i.getClientRects().length && i.getBoundingClientRect().top < innerHeight)
      .map(i => i.decode()));
    const transitions = document.getAnimations().filter(a => a.playState === 'running' && a.effect?.getComputedTiming().endTime < 800);
    if (transitions.length) await Promise.race([
      Promise.allSettled(transitions.map(a => a.finished)),
      new Promise(resolve => setTimeout(resolve,900))
    ]);
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  });
}

async function shot({page, cdp}, name, expected) {
  await settle(page);
  const base = {format:'png', fromSurface:true, captureBeyondViewport:false};
  const capture = async opts => Buffer.from((await cdp.send('Page.captureScreenshot', opts)).data, 'base64');
  let png = await capture(base);
  const correct = () => !expected ||
    (Math.abs(png.readUInt32BE(16) - expected[0]) <= 1 && Math.abs(png.readUInt32BE(20) - expected[1]) <= 1);
  // Some WebView2 builds clip to the physical host even when the emulated
  // viewport is larger. Only capture the viewport, never the scrolling page.
  if (!correct()) {
    const rect = await page.evaluate(() => ({x:0, y:0, width:innerWidth, height:innerHeight, scale:1}));
    png = await capture({...base, captureBeyondViewport:true, clip:rect});
  }
  const file = path.join(out, name + '.png');
  await fs.mkdir(path.dirname(file), {recursive:true});
  await fs.writeFile(file, png);
  const entry = {
    file:name + '.png', width:png.readUInt32BE(16), height:png.readUInt32BE(20),
    bytes:png.length, sha256:sha256(png)
  };
  report.captures.push(entry);
  console.log('CAPTURE', JSON.stringify(entry));
  assert(correct(), name + ' incorrect screenshot dimensions');
  assert(png.length >= 10000, name + ' appears blank');
}

async function size({cdp,page}, width, height, dpr) {
  const x = Math.round(width / dpr);
  const y = Math.round(height / dpr);
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width:x, height:y, deviceScaleFactor:dpr, mobile:false,
    screenWidth:x, screenHeight:y, dontSetVisibleSize:false
  });
  await page.waitForFunction(([x,y,d]) =>
    innerWidth === x && innerHeight === y && Math.abs(devicePixelRatio - d) < 0.02,
    [x,y,dpr]);
}

async function nav(page, id) {
  phase = 'navigate to ' + id;
  const from = Date.now();
  await page.locator('#nav-' + id).click();
  await page.locator('body[data-page="' + id + '"]').waitFor({state:'attached'});
  return Date.now() - from;
}

async function expectPrimary(page, text) {
  await page.waitForFunction(t => document.querySelector('#primary')?.innerText.includes(t), text);
  await page.locator('#primary:enabled').waitFor();
}

async function checkPage(page, id) {
  const heading = await page.locator('h1:visible').first().textContent();
  assert.equal(normalize(heading), normalize(games[id]), 'Wrong heading on ' + id);
  if (id === 'fotw') {
    await expectPrimary(page,'Установить');
    await page.locator('#link-game').waitFor();
  } else {
    assert.match(await page.locator('#development').innerText(), /В\s+разработке/iu);
    assert.equal(await page.locator('#primary:visible').count(), 0, 'Dead install control on ' + id);
    if (id === 'wings') assert.match(await page.locator('body').innerText(), /концепт/iu);
  }
}

// Measure logical layout bounds and foreground/background contrast where a
// solid backdrop can be established. Artwork and gradients are left for
// visual review in the PNGs, not reported as measured contrast successes.
async function layout(page, id, preset, latency) {
  const data = await page.evaluate(() => {
    const problems = [];
    const root = document.scrollingElement;
    if (root.scrollWidth > root.clientWidth + 1) problems.push('horizontal page overflow');
    const shown = el => el.checkVisibility({checkOpacity:true, checkVisibilityCSS:true}) && el.getClientRects().length;
    const controls = 'button[id^=nav-],h1,#primary,#development,#link-game,#theme,#log-open';
    const bounds = {};
    for (const el of document.querySelectorAll(controls)) {
      if (!shown(el)) continue;
      const r = el.getBoundingClientRect();
      const key = el.id || el.localName;
      bounds[key] = [r.x,r.y,r.width,r.height].map(Math.round);
      if (r.left < -1 || r.right > innerWidth + 1) problems.push(key + ' outside horizontal viewport');
      if (el.scrollWidth > el.clientWidth + 2 && el.clientWidth > 0) problems.push(key + ' horizontal clipping');
      if (el.matches('button[id^=nav-]') && (r.top < -1 || r.bottom > innerHeight + 1))
        problems.push(key + ' outside sidebar');
      if (el.matches('button') && !el.getAttribute('aria-label') && !el.innerText.trim())
        problems.push(key + ' missing accessible label');
    }
    const ctx = document.createElement('canvas').getContext('2d',{willReadFrequently:true});
    const rgba = css => {
      ctx.clearRect(0,0,1,1);
      ctx.fillStyle = css;
      ctx.fillRect(0,0,1,1);
      return Array.from(ctx.getImageData(0,0,1,1).data, n => n / 255);
    };
    const lum = rgb => rgb.slice(0,3).map(v =>
      v <= 0.04045 ? v/12.92 : ((v+0.055)/1.055)**2.4
    ).reduce((s,v,i) => s + v * [0.2126,0.7152,0.0722][i], 0);
    const contrast = [];
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
      const n = walker.currentNode;
      const el = n.parentElement;
      if (!el || !n.textContent.trim() || !shown(el) || el.closest('svg,option,button:disabled')) continue;
      const r = el.getBoundingClientRect();
      if (r.bottom < 0 || r.top > innerHeight || r.width < 5 || r.height < 5) continue;
      const css = getComputedStyle(el);
      const fg = rgba(css.color);
      let bg;
      for (let ancestor=el; ancestor; ancestor=ancestor.parentElement) {
        const c = getComputedStyle(ancestor);
        if (c.backgroundImage !== 'none' || +c.opacity !== 1 || c.filter !== 'none') break;
        const color = rgba(c.backgroundColor);
        if (color[3] === 1) { bg=color; break; }
        if (color[3] > 0) break;
      }
      if (!bg || fg[3] === 0) continue;
      const a = lum(fg.map((v,i) => v * fg[3] + bg[i] * (1-fg[3])));
      const b = lum(bg);
      const px = parseFloat(css.fontSize);
      const target = px >= 24 || (px >= 18.66 && +css.fontWeight >= 700) ? 3 : 4.5;
      const ratio = (Math.max(a,b) + 0.05)/(Math.min(a,b) + 0.05);
      contrast.push({label:n.textContent.trim().slice(0,50), ratio:+ratio.toFixed(2), target});
    }
    return {
      viewport:[innerWidth,innerHeight], dpr:devicePixelRatio, bounds, problems,
      measured:contrast.length, lowContrast:contrast.filter(v => v.ratio < v.target),
      minimum:contrast.sort((a,b) => a.ratio-b.ratio)[0]?.ratio ?? null
    };
  });
  report.layouts.push({page:id, preset, clickToPageMs:latency, ...data});
  console.log('LAYOUT', preset, id, latency + 'ms', data.measured, 'solid labels', 'min', data.minimum,
    JSON.stringify([...data.problems,...data.lowContrast]));
}

async function link(session, folder, expected, capture) {
  phase = 'link ' + expected;
  const {page} = session;
  await page.locator('#link-game').click();
  const dialog = page.locator('dialog[open]:has(#install-path)');
  await dialog.waitFor();
  await page.locator('#install-path').fill(folder);
  await page.locator('#link-confirm').click();
  if (expected === 'valid') {
    await dialog.waitFor({state:'hidden',timeout:20000});
    await expectPrimary(page,'Играть');
  } else {
    await page.waitForFunction(() => /[а-яё]{3,}/iu.test(document.querySelector('#link-error')?.innerText || ''));
    const message = (await page.locator('#link-error').innerText()).trim();
    assert(message.length >= 8, 'Empty validation error');
    assert(await page.locator('#link-confirm').isEnabled(), 'Cannot retry after a path error');
    if (capture) await shot(session, capture);
    await page.keyboard.press('Escape');
    await dialog.waitFor({state:'hidden'});
    await expectPrimary(page,'Установить');
    report.tests.push({invalid:expected, reason:message.replaceAll(scratch,'<test-root>')});
  }
  trace('installation path ' + expected);
}

async function matrix(session) {
  const {page} = session;
  for (const [w,h] of [[1280,720],[1920,1080]]) {
    for (const factor of [1,1.25,1.5]) {
      const preset = w + 'x' + h + '-' + Math.round(factor * 100);
      const primary = w === 1280 && factor === 1;
      phase = 'set viewport ' + preset;
      await size(session,w,h,factor);
      for (const id of [...Object.keys(games),'settings','downloads']) {
        const latency = await nav(page,id);
        phase = preset + ' ' + id;
        await settle(page);
        if (games[id]) await checkPage(page,id);
        await layout(page,id,preset,latency);
        if (primary && games[id]) {
          await shot(session,id,[w,h]);
        } else if (primary || id === 'fotw' || (w === 1280 && factor === 1.5) || (w === 1920 && factor === 1 && games[id])) {
          await shot(session,'checks/' + preset + '-' + id,[w,h]);
        }
      }
    }
  }
  const main = report.captures.filter(e => !e.file.includes('/'));
  assert.equal(new Set(main.map(item => item.sha256)).size,4,'The four screenshots must be different');
  trace('four game pages, settings and downloads across six viewport / scale presets');
  await size(session,1280,720,1);
}

async function appearance(page, target) {
  await page.locator('#theme').selectOption(target);
  await page.waitForFunction(t => document.documentElement.dataset.theme === t, target);
  await settle(page);
}

async function exercise(session) {
  const {page} = session;
  const theme = () => page.locator('html').getAttribute('data-theme');
  assert.equal(await theme(), 'dark', 'Unexpected prior settings');
  await expectPrimary(page,'Установить');
  trace('clean Preview starts uninstalled');
  await matrix(session);
  phase = 'passenger aircraft and concept captions';
  await nav(page,'wings');
  const media = page.locator('.hero-art');
  assert.match(await media.getAttribute('src'),/\/wings\.png$/);
  await page.locator('button[data-step="1"]').press('Enter');
  assert.match(await media.getAttribute('src'),/\/airliner\.png$/);
  await shot(session,'checks/airliner',[1280,720]);
  await page.locator('.hero-toolbox .media-view').click();
  await page.locator('#modal.lightbox[open] #modal-heading').filter({hasText:'Концепт'}).waitFor();
  await page.keyboard.press('Escape');
  await page.locator('#modal').waitFor({state:'hidden'});
  trace('both civil aviation concepts are viewable and labelled');
  await nav(page,'fotw');
  await controls({session,nav,trace,shot,phase: label => { phase = label; }});
  phase = 'keyboard navigation';
  await page.locator('#nav-fotw').focus();
  await page.keyboard.press('ArrowDown');
  await page.locator('body[data-page="backrooms"]').waitFor({state:'attached'});
  await page.locator('#nav-settings').focus();
  await page.keyboard.press('Enter');
  await page.locator('body[data-page="settings"]').waitFor({state:'attached'});
  trace('ArrowDown and Enter operate real navigation controls');
  await nav(page,'fotw');
  await link(session,path.join(scratch,'Нет установки'),'missing');
  const empty = path.join(scratch,'Другая папка');
  await fs.mkdir(empty);
  await link(session,empty,'empty','checks/invalid-path');
  await nav(page,'settings');
  phase = 'error log';
  await page.locator('#log-open').click();
  const log = page.locator('dialog[open] #log-body');
  await log.waitFor();
  assert((await log.innerText()).trim(), 'Empty log dialog without any status text');
  await shot(session,'checks/log');
  await page.keyboard.press('Escape');
  await log.waitFor({state:'hidden'});
  trace('validation errors can be reviewed and dismissed');
  phase = 'change theme';
  await appearance(page,'light');
  await shot(session,'checks/settings-light');
  await nav(page,'fotw');
  await shot(session,'checks/fotw-light');
  trace('dark to light');
}

async function restarted(session, expectedTheme, nextTheme) {
  const {page} = session;
  await page.waitForFunction(t => document.documentElement.dataset.theme === t, expectedTheme);
  await expectPrimary(page,'Установить');
  await settle(page);
  await shot(session,'checks/native-' + Math.round(report.native.at(-1).requested*100));
  await nav(page,'settings');
  await controls.restart({session,trace,expected:!!nextTheme});
  assert.equal(await page.locator('#theme').inputValue(),expectedTheme,'Theme did not survive restart');
  if (nextTheme) await appearance(page,nextTheme);
  trace('new EXE process restores ' + expectedTheme + ' independently of WebView storage');
}

async function testFixture() {
  const fixture = require('./fixture.cjs');
  const {game:folder} = await fixture.verifySynthetic(path.resolve(synthetic));
  const marker = path.join(folder,'started.txt');
  const save = path.join(folder,'FallenOfTheWild','Saved','SaveGames','check.sav');
  const snapshot = await fs.readFile(save);
  await assert.rejects(fs.access(marker), {code:'ENOENT'});
  const invalid = path.join(scratch,'Установка без EXE');
  await fs.mkdir(path.join(invalid,'.fotw'),{recursive:true});
  await fs.copyFile(path.join(folder,'.fotw','installed.json'),path.join(invalid,'.fotw','installed.json'));
  await run(1, async session => {
    await size(session,1280,720,1);
    await expectPrimary(session.page,'Установить');
    await link(session,invalid,'missing-exe','no-exe');
    const noIndex = path.join(scratch,'Копия без индекса');
    await fs.mkdir(noIndex);
    await fs.copyFile(path.join(folder,'FallenOfTheWild.exe'),path.join(noIndex,'FallenOfTheWild.exe'));
    await link(session,noIndex,'valid');
    await assert.rejects(fs.access(path.join(noIndex,'.fotw')),{code:'ENOENT'});
    await assert.rejects(fs.access(path.join(noIndex,'started.txt')),{code:'ENOENT'});
    trace('offline discovery with no local index did not write to the game folder');
    await link(session,folder,'valid');
    await shot(session,'linked');
    assert.deepEqual(await fs.readFile(save),snapshot);
  });
  await run(1, async session => {
    const {page} = session;
    await size(session,1280,720,1);
    phase = 'offline synthetic launch after restart';
    // The Rust process has used a closed local proxy since before startup.
    // Also take the embedded browser offline and confirm it observes that.
    await page.context().setOffline(true);
    await page.waitForFunction(() => navigator.onLine === false);
    await expectPrimary(page,'Играть');
    await assert.rejects(fs.access(marker),{code:'ENOENT'});
    await shot(session,'offline');
    await page.locator('#primary').click();
    await eventually(async () => (await fs.readFile(marker,'utf8')) === fixture.marker,'synthetic process marker',20000);
    assert.deepEqual(await fs.readFile(save),snapshot);
    trace('offline test EXE created its marker after restart; synthetic save unchanged');

    phase = 'same-size corrupt EXE must be refused at launch';
    await expectPrimary(page,'Играть');
    // On Windows the native test process can still own the file for a few
    // milliseconds after creating its marker. Wait only for that lock.
    for (let i=0;;i++) {
      try {
        await fixture.damageSynthetic(folder);
        break;
      } catch (e) {
        if (i >= 20 || !['EBUSY','EPERM','EACCES'].includes(e.code)) throw e;
        await delay(150);
      }
    }
    await page.locator('#primary').click();
    await page.locator('#game-error').filter({hasText:/Контрольная сумма файла игры не совпала/iu}).waitFor();
    await expectPrimary(page,'Указать папку');
    await shot(session,'blocked');
    assert.equal(await fs.readFile(marker,'utf8'),fixture.marker,'Test process ran twice');
    assert.deepEqual(await fs.readFile(save),snapshot);
    await page.context().setOffline(false);
    trace('same-size corrupt EXE blocked with an explicit checksum error; no second start');
    phase = 'disconnect folder without touching files';
    await nav(page,'settings');
    const unlink = page.locator('button[data-act="unlink"]');
    await unlink.click();
    await page.keyboard.press('Escape');
    await page.locator('#modal').waitFor({state:'hidden'});
    await unlink.click();
    await page.locator('#confirm').click();
    await expectPrimary(page,'Установить');
    await fs.access(path.join(folder,'FallenOfTheWild.exe'));
    await fs.access(path.join(folder,'.fotw','installed.json'));
    assert.deepEqual(await fs.readFile(save),snapshot);
    trace('cancelling and confirming disconnect in Preview preserved the EXE, index and save');
  });
  assert.deepEqual(await fs.readFile(save),snapshot);
  assert.equal(await fs.readFile(marker,'utf8'),fixture.marker);
  report.saveSha256 = sha256(snapshot);
}

async function main() {
  await fs.mkdir(out,{recursive:true});
  const exe = await fs.readFile(binary);
  assert.equal(exe.toString('ascii',0,2),'MZ');
  report.binarySha256 = sha256(exe);
  console.log('RUN',report.binary,report.binarySha256, 'synthetic:',!!synthetic);
  scratch = await fs.mkdtemp(path.join(process.env.RUNNER_TEMP,'rv-e2e-'));
  deny = net.createServer(socket => {
    report.blockedConnections++;
    socket.destroy();
  });
  await listen(deny);
  try {
    if (synthetic) {
      await testFixture();
    } else {
      await run(1, exercise);
      await run(1.25, session => restarted(session,'light','dark'));
      await run(1.5, session => restarted(session,'dark'));
      const clipping = report.layouts.filter(x => x.problems.length).map(x => [x.preset,x.page,x.problems]);
      assert.deepEqual(clipping, [], 'Layout clipping detected: ' + JSON.stringify(clipping));
      assert(report.layouts.every(x => x.measured > 0),'No solid contrast sample available');
      const low = report.layouts.filter(x=>x.lowContrast.length).map(x=>[x.preset,x.page,x.lowContrast]);
      assert.deepEqual(low, [], 'Low contrast on solid backgrounds: ' + JSON.stringify(low));
    }
    assert.deepEqual(report.pageErrors, [], 'Unhandled WebView errors: ' + JSON.stringify(report.pageErrors));
    report.success = true;
  } catch (e) {
    report.success = false;
    report.failedDuring = phase;
    report.error = String(e.stack || e);
    throw e;
  } finally {
    deny.close();
    report.finished = new Date().toISOString();
    await fs.writeFile(path.join(out,'report.json'),JSON.stringify(report,null,2) + '\n');
  }
}

main().catch(e => {
  console.error(e);
  process.exitCode = 1;
});
