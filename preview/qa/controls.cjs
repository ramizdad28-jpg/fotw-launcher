// Additional checks for the installed WebView2 application. These controls
// never receive a game key. The parent runner starts both the EXE and WebView
// behind a local, rejecting proxy and uses a disposable Windows profile.
'use strict';
const assert = require('node:assert/strict');

async function escapeDialog(page) {
  await page.keyboard.press('Escape');
  await page.locator('#modal').waitFor({state:'hidden'});
  await page.locator('#modal-heading').waitFor({state:'detached'});
}

async function gallery(session, shot, trace) {
  const {page} = session;
  const hero = page.locator('.hero-art');
  const first = await hero.getAttribute('src');
  const thumbnail = page.locator('.thumbs button[data-view="1"]');
  const second = await thumbnail.locator('img').getAttribute('src');
  assert(first && second && first !== second, 'Expected distinct FOTW media');
  await page.locator('.hero-toolbox button[data-step="1"]').click();
  assert.equal(await hero.getAttribute('src'),second);
  await page.keyboard.press('ArrowLeft');
  assert.equal(await hero.getAttribute('src'),first);

  await thumbnail.press('Enter');
  const picture = page.locator('#modal.lightbox[open] img');
  await picture.waitFor();
  assert.equal(await picture.getAttribute('src'),second);
  await page.keyboard.press('ArrowLeft');
  assert.equal(await picture.getAttribute('src'),first);
  const caption = page.locator('#modal-heading');
  const count = Number((await caption.innerText()).match(/1\s*\/\s*(\d+)/)?.[1]);
  assert(Number.isInteger(count) && count >= 2 && count <= 100,'Invalid gallery count');

  // Follow every image through a complete keyboard cycle, including wraparound.
  const seen = new Set();
  for (let i=1; i<=count; i++) {
    const src = await picture.evaluate(async img => {
      await img.decode();
      return img.naturalWidth && img.naturalHeight && img.getAttribute('src');
    });
    assert(src && !seen.has(src),'Gallery repeated a frame or failed to decode it');
    seen.add(src);
    const numbers = (await caption.innerText()).match(/\d+/g).map(Number);
    assert.deepEqual(numbers,[i,count]);
    if (i===2) await shot(session,'checks/gallery');
    await page.keyboard.press('ArrowRight');
  }
  assert.equal(await picture.getAttribute('src'),first);
  await escapeDialog(page);
  assert.equal(await hero.getAttribute('src'),first);
  trace('hero navigation and ' + count + ' decoded gallery images via Enter, arrows and Escape');
}

async function notes(session, shot, trace) {
  const {page} = session;
  const preview = page.locator('.news-short');
  const metadata = async parent => (await parent.locator('.news-meta span').allTextContents()).map(s => s.trim());
  const meta = await metadata(preview);
  const text = await preview.locator('p').textContent();
  assert(meta.length >= 2 && meta[0] && text.trim(), 'Missing FOTW release metadata or text');
  await preview.locator('button[data-act="notes"]').press('Enter');
  const article = page.locator('#modal[open] article').first();
  await article.waitFor();
  assert.match(await page.locator('#modal-heading').innerText(),/Последние изменения/iu);
  assert.deepEqual(await metadata(article),meta);
  assert.equal(await article.locator('p').textContent(),text);
  await shot(session,'checks/patch-notes');
  await escapeDialog(page);
  trace('release notes open with Enter, match the game page, and close with Escape');
}

async function direct(page, expected, toggle) {
  const box = page.locator('#direct');
  const read = () => page.evaluate(async () => (await window.__TAURI__.core.invoke('snapshot')).direct);
  assert.equal(await box.isChecked(),expected,'Unexpected R2 switch state');
  assert.equal(await read(),expected,'Unexpected native R2 setting');
  if (!toggle) return;
  // Wait for configure() to complete and rebuild the settings view. A DOM
  // checkbox alone changes immediately even if the native write later fails.
  const before = await box.elementHandle();
  await box.press('Space');
  await before.waitForElementState('hidden');
  await before.dispose();
  assert.equal(await box.isChecked(),!expected,'R2 switch was not updated');
  assert.equal(await read(),!expected,'R2 setting was not saved');
}

async function install(session, shot, trace, phase) {
  const {page} = session;
  const context = page.context();
  const external = /^https?:\/\/(?!(?:tauri|ipc)\.localhost(?:[/:]|$))/i;
  let attempts = 0;
  const block = route => {
    attempts++;
    return route.abort('blockedbyclient');
  };
  await page.route(external,block);
  try {
    await context.setOffline(false);
    await page.waitForFunction(() => navigator.onLine);
    // Fail closed rather than triggering a real manifest request if this is
    // unexpectedly not a clean profile. Do not fetch any credential values.
    const clean = await page.evaluate(async () => {
      const view = await window.__TAURI__.core.invoke('snapshot');
      const g = view.games.find(g => g.id === 'fotw');
      return g?.key_required === true && g.has_key === false && !g.installed && !g.pending;
    });
    assert(clean,'Install check requires a fresh keyless Preview profile');
    const install = page.locator('#primary[data-act="install"]');
    assert.match(await install.innerText(),/Установить/iu);
    await install.click();
    const key = page.locator('#modal[open] #access-key[type="password"]');
    await key.waitFor();
    assert.equal(await key.inputValue(),'');
    assert(await key.evaluate(e => e.required && document.activeElement === e));
    assert.match(await page.locator('#modal-heading').innerText(),/Установка игры/iu);
    await page.locator('#link-instead').waitFor();
    await escapeDialog(page);
    trace('install asks for a key without submitting any credential');

    phase('offline download and recovery');
    await context.setOffline(true);
    await page.waitForFunction(() => navigator.onLine === false);
    await page.locator('#network').filter({hasText:'Без сети'}).waitFor();
    await install.click();
    await page.locator('body[data-page="downloads"]').waitFor({state:'attached'});
    await page.locator('#task-error[role="alert"]').filter({hasText:'Нет подключения к интернету'}).waitFor();
    assert.equal(await page.locator('#modal[open]').count(),0,'Offline mode should explain the network problem before requesting a key');
    assert.equal(await page.locator('.task [role="progressbar"]').getAttribute('aria-valuenow'),'0');
    assert.equal((await page.locator('#speed').innerText()).trim(),'—');
    const retry = page.locator('.task button[data-act="check"]');
    assert.match(await retry.innerText(),/Повторить/iu);
    assert(await retry.isEnabled());
    await shot(session,'checks/offline-download');
    await context.setOffline(false);
    await page.waitForFunction(() => navigator.onLine);
    await retry.click();
    await key.waitFor();
    assert.equal(await key.inputValue(),'');
    await escapeDialog(page);
    assert.equal(attempts,0,'WebView tried to contact an external origin');
    trace('offline install gives a network error, zero progress and retry; reconnection restores the key prompt');
  } finally {
    await context.setOffline(false);
    await page.unroute(external,block);
  }
}

module.exports = async function controls({session,nav,trace,shot,phase}) {
  const {page} = session;
  const step = typeof phase === 'function' ? phase : label => console.log('CONTROL',label);
  step('FOTW gallery');
  await gallery(session,shot,trace);
  step('FOTW release notes');
  await notes(session,shot,trace);

  step('native directory dialog bridge');
  await page.locator('#link-game').click();
  const browse = page.locator('#modal[open] #browse-folder');
  await browse.waitFor();
  assert(await browse.isEnabled());
  assert(await browse.evaluate(b => typeof b.onclick === 'function' &&
    typeof window.__TAURI__?.dialog?.open === 'function'), 'Missing Tauri directory dialog bridge');
  await require('./picker.cjs')(session);
  await escapeDialog(page);
  trace('native picker opened and cancelled; form, library and linked installation unchanged');

  step('install without a key');
  await install(session,shot,trace,step);
  await nav(page,'settings');
  step('R2 preference');
  await direct(page,false,true);
  trace('R2 is initially disabled and can be enabled by keyboard');
  await nav(page,'fotw');
};

// Call on the Settings page of both restarted processes. The first restart
// expects R2 on and turns it off; the next restart verifies that it stayed off.
module.exports.restart = async function restart({session,trace,expected}) {
  assert.equal(typeof expected,'boolean');
  await direct(session.page,expected,expected);
  trace(expected ? 'R2 persisted across restart and was turned off' : 'R2 remains disabled after the next restart');
};
