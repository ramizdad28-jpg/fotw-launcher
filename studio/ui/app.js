'use strict';
const $ = id => document.getElementById(id);
const tauri = window.__TAURI__;
const invoke = (cmd, params = {}) => tauri.core.invoke(cmd, params);
const dialog = $('modal');
const stage = $('stage');
const escapeText = text => String(text ?? '').replace(/[&<>"']/g, c =>
  ({'&':'&amp;', '<':'&lt;', '>':'&gt;', '"':'&quot;', "'":'&#39;'})[c]);
const icon = name => `<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
const photo = name => `media/${name}.${name.startsWith('fotw-') ? 'jpg' : 'png'}`;
const bytes = value => {
  const n = Math.max(0, Number(value || 0));
  const i = Math.min(3, Math.max(0, Math.floor(Math.log10(Math.max(1,n)) / 3)));
  return (n / 1000 ** i).toLocaleString('ru-RU', {maximumFractionDigits:i === 0 ? 0 : 2})
    + ' ' + ['Б','КБ','МБ','ГБ'][i];
};
const date = text => /^\d{4}-\d\d-\d\d$/.test(text)
  ? new Date(text + 'T12:00:00Z').toLocaleDateString('ru-RU',{day:'numeric', month:'long',year:'numeric',timeZone:'UTC'})
  : String(text ?? '');
const pad = n => String(n).padStart(2, '0');
const gameOf = id => data.games.find(g => g.id === id);
const disabled = yes => yes ? 'disabled' : '';
const byId = Object.create(null);
const frames = Object.create(null);
let page = 'fotw';
let data;
let operation = null;
let task = null;
let timer;
let modalFrame = null;
let lastGame = 'fotw';
let launcherStatus = 'Установщик проверяется по цифровой подписи студии.';
let offeredVersion = null;
let checkingLauncher = false;

function toast(message) {
  clearTimeout(timer);
  $('notice').textContent = message;
  $('notice').hidden = false;
  timer = setTimeout(() => $('notice').hidden = true, 4600);
}

function netStatus() {
  $('network').innerHTML = navigator.onLine
    ? 'Лаунчер студии' : icon('offline') + 'Без сети';
}

function updateState(view) {
  data = view;
  document.documentElement.dataset.theme = data.theme;
  if (!task) {
    const queued = data.games.find(g => g.pending && g.pending === g.digest);
    if (queued) task = {id:queued.id, phase:'paused', text:'Загрузка приостановлена'};
  }
}

function sidebar() {
  const before = document.activeElement?.id;
  const nav = $('games');
  if (!nav.childElementCount) {
    for (const g of data.games) {
      const b = document.createElement('button');
      b.id = 'nav-' + g.id;
      b.dataset.nav = g.id;
      b.setAttribute('aria-label', g.title);
      b.innerHTML = `<img src="${photo(g.id === 'wings' ? 'airliner' : g.media[0])}" alt="">
        <span>${escapeText(g.title)}<small hidden></small></span>`;
      nav.append(b);
    }
  }
  for (const g of data.games) {
    const small = $('nav-' + g.id).querySelector('small');
    const active = task?.id === g.id && task.phase === 'download';
    small.hidden = !g.ready;
    small.className = g.installed && !byId[g.id] ? 'ready' : '';
    small.textContent = active ? 'Загрузка' : byId[g.id] ? 'Проверьте папку'
      : data.running.includes(g.id) ? 'Запущена' : g.installed ? 'Установлена' : 'Не установлена';
  }
  for (const b of document.querySelectorAll('[data-nav]')) {
    if (b.dataset.nav === page) b.setAttribute('aria-current','page');
    else b.removeAttribute('aria-current');
  }
  $('download-dot').hidden = !task || task.phase === 'done';
  if (before?.startsWith('nav-') && document.activeElement !== $(before)) $(before)?.focus();
  netStatus();
}

function go(id, focus = false) {
  if (!data || (!gameOf(id) && !['downloads','settings'].includes(id))) return;
  if (gameOf(id)) lastGame = id;
  const changed = page !== id;
  page = id;
  render(changed);
  if (focus) $('nav-' + id).focus();
}

function titleArt(g) {
  if (g.id === 'backrooms') return 'Backrooms:<span class="subtitle">Recovered</span>';
  if (g.id === 'wings') return 'Wings <i>&amp;</i><span>Wreckage</span>';
  return `<span>${escapeText(g.title)}</span>`;
}

function mainAction(g) {
  if (!g.ready) return '<span id="development">В разработке</span>';
  const running = data.running.includes(g.id);
  const failed = !!byId[g.id];
  const transferring = task?.id === g.id && task.phase === 'download';
  const pending = !!g.pending || task?.id === g.id && task.phase === 'paused';
  const labels = {
    validate:'Проверяем…',play:'Запускаем…',deep:'Проверяем…',rollback:'Проверяем…',link:'Проверяем…'
  };
  const locked = !transferring && operation?.id === g.id && labels[operation.op];
  if (locked && ['play','deep'].includes(operation.op)) {
    return `<button id="primary" class="main-button" disabled>${icon('shield')}<span id="verify-percent">Проверяем…</span></button>
      <button class="ghost" data-act="cancel-check">${icon('close')}Отмена</button>`;
  }
  const [action, glyph, label] = transferring ? ['downloads','down','К загрузке']
    : running ? ['running','play','Игра запущена']
    : failed ? ['link','folder','Указать папку']
    : g.installed ? ['play','play','Играть']
    : pending ? ['resume','down','Продолжить']
    : ['install','down','Установить'];
  let secondary = '';
  if (!transferring && !running) {
    if (!g.installed) {
      secondary = `<button id="link-game" class="ghost" data-act="link" ${disabled(locked)}>${icon('folder')}Указать папку</button>`;
    } else if (failed) {
      secondary = `<button class="ghost" data-act="verify" ${disabled(locked)}>${icon('refresh')}Проверить снова</button>`;
    } else {
      const hasUpdate = g.digest && g.version !== g.installed[1];
      const text = pending ? 'К загрузке' : hasUpdate ? 'Обновить' : 'Проверить обновления';
      secondary = `<button class="ghost" data-act="${pending?'downloads':hasUpdate?'offer':'check'}" ${disabled(locked)}>${icon('refresh')}${text}</button>`;
    }
  }
  return `<button id="primary" data-act="${action}" class="main-button" ${disabled(locked || running && !transferring)}>
    ${icon(glyph)}${escapeText(locked || label)}</button>${secondary}`;
}

function heroTools(g,index) {
  const set = g.media.length > 1;
  const arrows = set ? `<span class="frame-count">${pad(index + 1)} <span>/ ${pad(g.media.length)}</span></span>
    <button data-step="-1" aria-label="Предыдущий кадр">${icon('back')}</button>
    <button data-step="1" aria-label="Следующий кадр">${icon('next')}</button>` : '';
  return `<div class="hero-toolbox">${arrows}<button class="${g.ready?'expand':'media-view'}"
    data-view="${index}" aria-label="Открыть на весь экран" title="Открыть на весь экран">
    ${icon('expand')}${g.ready?'':escapeText(g.caption)}</button></div>`;
}

function changes(g) {
  const item = g.news?.[0];
  if (!item) return '<p>Изменения пока не опубликованы.</p>';
  return `<div class="news-meta"><span class="release">${escapeText(item.version)}</span>
    <span>${escapeText(date(item.date))}</span></div><p>${escapeText(item.text)}</p>`;
}

function info(g) {
  if (!g.ready) {
    return `<section class="soon-details" aria-label="Доступность">
      <dl><div><dt>Версия</dt><dd>Не объявлена</dd></div>
      <div><dt>Последние изменения</dt><dd>Не опубликованы</dd></div>
      <div><dt>Установка</dt><dd>Пока недоступна</dd></div></dl>
      <div class="art-link">${g.media.map((m,i)=>`<button class="thumb" data-view="${i}"
        aria-label="Открыть ${g.id==='wings'?'концепт':'обложку'} ${i+1}"><img src="${photo(m)}" alt="">
        ${icon('expand')}</button>`).join('')}</div>
    </section>`;
  }
  const label = g.installed ? 'Папка игры' : 'Папка установки';
  const path = g.installed?.[0] || `${data.library}\\RAMVERIC Games\\${g.id}`;
  const start = g.media.length > 3 ? 1 : 0;
  const thumbs = g.media.slice(start,start+3).map((m,i)=>`<button class="thumb"
    data-view="${i+start}" aria-label="${escapeText(g.caption)} · ${i+start+1}"><img src="${photo(m)}" alt="">
    ${i===2 && g.media.length>4 ? `<span class="more-wide">+${g.media.length-3}</span><span class="more-small">+${g.media.length-2}</span>` : ''}</button>`).join('');
  return `<div class="details">
      <section>
        <div class="section-head"><h2>${escapeText(g.caption)}</h2><button class="link" data-view="0">Все ${g.media.length}${icon('arrow')}</button></div>
        <div class="thumbs">${thumbs}</div>
      </section>
      <section class="news-short"><div class="section-head"><h2>Последние изменения</h2>
        ${g.news?.length?`<button class="link" data-act="notes">Читать${icon('arrow')}</button>`:''}</div>
        ${changes(g)}
      </section>
    </div>
    <footer class="path-line">
      ${icon('folder')}<span class="label">${label}</span><span class="ellip" title="${escapeText(path)}">${escapeText(path)}</span>
      <div class="path-ops">${g.installed ? `<button data-act="verify" class="link">${icon('shield')}Проверить</button>
        <i class="dot-divider"></i><button class="link" data-act="link" id="link-game">Изменить</button>` :
        `<button class="link" data-act="library">Изменить</button>`}</div>
    </footer>`;
}

function gamePage(g) {
  const index = frames[g.id] || 0;
  const v = g.installed?.[1] || g.version;
  const extra = g.ready ? `<span class="alpha">${escapeText(g.channel==='alpha'?'Альфа':g.channel)} ${escapeText(v)}</span>` : '';
  const subtitle = g.ready && !g.installed ? `<span class="size-hint">${bytes(g.size)}</span>` : '';
  return `<div class="game ${g.ready?'released':'upcoming'}">
    <section class="hero">
      <img class="hero-art" alt="" src="${photo(g.media[index])}">
      <div class="hero-copy">
        <div class="eyebrow">${escapeText(g.tag)}${extra}${subtitle}</div>
        <h1 aria-label="${escapeText(g.title)}">${titleArt(g)}</h1>
        <p>${escapeText(g.description)}</p>
        ${byId[g.id]?`<p id="game-error" role="alert">${escapeText(byId[g.id])}</p>`:''}
        <div class="hero-actions">${mainAction(g)}</div>
      </div>${heroTools(g,index)}
    </section>
    ${info(g)}
  </div>`;
}

function render(reset = false) {
  if (!data) return;
  const g = gameOf(page);
  const before = document.activeElement;
  const previous = stage.scrollTop;
  sidebar();
  if (g) document.body.dataset.game = page; else delete document.body.dataset.game;
  document.body.dataset.page = page;
  const label = g?.title || (page === 'settings' ? 'Настройки' : 'Загрузки');
  stage.setAttribute('aria-label',label);
  stage.innerHTML = g ? gamePage(g) : page === 'settings' ? settingsPage() : downloadsPage();
  if (page === 'downloads') paintProgress();
  paintVerification();
  stage.scrollTop = reset ? 0 : previous;
  if (!reset && before?.id && !before.isConnected) $(before.id)?.focus({preventScroll:true});
}

function settingsPage() {
  return `<section class="section-page prefs">
    <h1>Настройки</h1>
    ${data.warning?`<p class="error" role="alert">${escapeText(data.warning)}</p>`:''}
    <h2>Лаунчер</h2>
    <div class="pref">
      <div><span class="label">RAMVERIC Launcher ${escapeText(data.build)}</span>
        <p id="launcher-status" role="status">${escapeText(launcherStatus)}</p></div>
      <button class="secondary" id="launcher-check" data-act="launcher" ${disabled(checkingLauncher)}>
        ${icon('refresh')}${offeredVersion?'Обновить до '+escapeText(offeredVersion):'Проверить обновления'}</button>
    </div>
    <div class="pref">
      <div><label class="label" for="theme">Тема оформления</label><p>Цвет меню, окон и разделов библиотеки.</p></div>
      <select id="theme" aria-label="Тема оформления">
        <option value="dark" ${data.theme==='dark'?'selected':''}>Тёмная</option>
        <option value="light" ${data.theme==='light'?'selected':''}>Светлая</option>
      </select>
    </div>
    <div class="pref">
      <div><span class="label">Папка для новых установок</span>
        <p class="readable">${escapeText(data.library)}\\RAMVERIC Games</p></div>
      <button class="secondary" data-act="library">${icon('folder')}Выбрать</button>
    </div>
    <h2>Игры и загрузки</h2>
    ${data.games.filter(g=>g.ready).map(g=>`
      <div class="pref">
        <div><span class="label">${escapeText(g.title)}</span>
          <p class="readable">${escapeText(g.installed?.[0] || 'Подключите установленную игру без повторной загрузки.')}</p>
        </div><div class="action-group">
          ${g.previous?`<button class="link" data-act="rollback" data-id="${g.id}">${g.installed?'Прежняя версия':'Вернуть папку'}</button>`:''}
          ${g.installed?`<button class="link" data-act="unlink" data-id="${g.id}">Отключить</button>`:''}
          <button class="secondary" data-act="link" data-id="${g.id}">${icon('folder')}Указать папку</button>
        </div>
      </div>
      ${g.key_required?`<div class="pref">
        <div><span class="label">Ключ для загрузки ${g.id==='fotw'?'FOTW':escapeText(g.title)}</span>
          <p>${g.has_key?'Сохранён в RAMVERIC Launcher с защитой Windows.':'Нужен только для загрузок и проверки обновлений.'}</p>
        </div><div class="action-group">
          ${g.has_key?`<button class="link" data-id="${g.id}" data-act="forget">Забыть</button>`:''}
          <button class="secondary" data-id="${g.id}" data-act="key">${icon('key')}${g.has_key?'Заменить':'Ввести ключ'}</button>
        </div>
      </div>`:''}`).join('')}
    <div class="pref">
      <div><label class="label" for="direct">Прямая загрузка FOTW через R2</label>
        <p>Попробуйте, если обычная загрузка прерывается. Применится со следующей попытки.</p></div>
      <input id="direct" type="checkbox" role="switch" ${data.direct?'checked':''}>
    </div>
    <h2>Диагностика</h2>
    <div class="pref">
      <div><span class="label">Журнал ошибок</span><p>Хранится на этом компьютере. Отчёты не отправляются.</p></div>
      <button id="log-open" class="secondary" data-act="log">${icon('doc')}Открыть</button>
    </div>
    <div class="about">${icon('info')}<span>Для подключения установленной FOTW укажите папку с FallenOfTheWild.exe. Ключ из старого лаунчера не переносится.</span></div>
  </section>`;
}

function downloadsPage() {
  const heading = '<h1>Загрузки</h1>';
  if (!task) return `<section class="section-page">${heading}
    <div class="empty">${icon('down')}<h2>Загрузок пока нет</h2><p>Здесь появятся прогресс установки, скорость и доступные действия.</p>
      <button class="secondary" data-nav="${lastGame}">К библиотеке${icon('arrow')}</button>
    </div></section>`;
  const g = gameOf(task.id);
  const busy = task.phase === 'download';
  const result = task.phase === 'done';
  const checking = task.phase === 'check';
  const failed = task.phase === 'error';
  const resume = g.pending || task.canResume;
  const refresh = resume && (failed || task.phase === 'paused') ?
    `<button class="link" data-id="${g.id}" data-act="check">Проверить версию</button>` : '';
  const tools = task.finalizing && busy ? '<span class="muted">Завершаем установку…</span>' : busy ?
    `<button class="secondary" id="pause" data-act="pause" ${disabled(task.pausing)}>${icon('pause')}${task.pausing?'Останавливаем…':'Пауза'}</button>` :
    checking ? '' : result ?
      `<button class="secondary" data-nav="${g.id}">Открыть игру${icon('arrow')}</button>` :
      `<button class="secondary" data-id="${g.id}" data-act="${resume?'resume':'check'}">${icon('refresh')}${resume?'Продолжить':'Повторить'}</button>`;
  return `<section class="section-page">${heading}
    <article class="task">
      <div class="task-head"><img src="${photo(g.media[0])}" alt="">
        <div><h2>${escapeText(g.title)}</h2>
          <div class="small ${result?'success':''}" id="phase" role="status">${escapeText(task.text)}</div>
        </div>
        <button class="link" data-nav="${g.id}">К игре${icon('next')}</button>
      </div>
      <div class="task-info"><b id="percent"></b><span id="amount"></span><span id="speed"></span></div>
      <div class="progress" role="progressbar" aria-label="Ход загрузки" aria-valuemin="0" aria-valuemax="100">
        <span id="meter"></span>
      </div>
      <div class="task-path readable">${escapeText(data.library)}\\RAMVERIC Games\\${g.id}</div>
      <div id="task-error" class="error" role="alert">${failed?escapeText(task.error):''}</div>
      <div class="task-footer"><span id="file-name" class="ellip"></span>
        <div class="action-group">
          ${failed?'<button class="link" data-nav="settings">Настройки</button>':''}${refresh}${tools}
        </div>
      </div>
    </article>
  </section>`;
}

function paintProgress() {
  if (!task || !$('meter')) return;
  const p = task.progress || {};
  const done = task.phase === 'done';
  const total = done ? gameOf(task.id).size : p.total || gameOf(task.id).size || 0;
  const n = done ? total : p.done || 0;
  const ratio = Math.max(0, Math.min(100, 100 * n / (total || 1)));
  const percent = ratio.toLocaleString('ru-RU',{maximumFractionDigits:1}) + ' %';
  $('meter').style.width = ratio + '%';
  $('meter').parentElement.setAttribute('aria-valuenow',String(Math.round(ratio)));
  $('percent').textContent = task.phase==='check'?'Проверка…':percent;
  $('amount').textContent = `${bytes(n)} из ${bytes(total)}`;
  $('speed').textContent = task.phase === 'download' ? `${bytes(p.speed)} / с` : '—';
  if (task.phase === 'paused' && !task.progress) {
    $('percent').textContent = 'Пауза';
    $('amount').textContent = 'Прогресс уточнится при продолжении';
    $('meter').parentElement.removeAttribute('aria-valuenow');
  }
  const file = done ? 'Установка проверена' : p.file || '';
  $('file-name').textContent = file;
  $('file-name').title = file;
  if (task.phase === 'download') {
    $('phase').textContent = task.finalizing ? 'Подключаем проверенную версию' : p.retry || (/^(Проверка|Копирование)/.test(file) ? file.split(' ').slice(0,2).join(' ') :
      p.count ? `Загрузка · файл ${p.index} из ${p.count}` : 'Подготовка загрузки…');
    $('task-error').textContent = p.retry || '';
  }
}

function paintVerification() {
  const p = operation?.progress;
  if (!p || !p.total) return;
  const fraction = Math.min(1,Math.max(0,p.done/p.total));
  const digits = Math.floor(fraction*100) + ' %';
  const detail = `Проверка файлов · ${digits} · ${bytes(p.done)} из ${bytes(p.total)}`;
  if ($('link-hint') && operation.op === 'link') $('link-hint').textContent = detail;
  if ($('verify-percent') && operation.id === page) {
    $('verify-percent').textContent = 'Проверка ' + digits;
    $('primary').title = detail;
  }
  if ($('confirm')?.disabled && operation.op === 'rollback') $('confirm').textContent = 'Проверка ' + digits;
}

function openModal(title, content, wide = false) {
  dialog.className = wide ? 'wide' : '';
  dialog.innerHTML = `<div class="modal-head"><h2 id="modal-heading">${escapeText(title)}</h2>
    <button class="icon-btn" data-act="dismiss" aria-label="Закрыть окно">${icon('close')}</button></div>${content}`;
  if (!dialog.open) dialog.showModal();
  dialog.scrollTop = 0;
}
function finishDialog() {
  if (dialog.open) dialog.close();
  modalFrame = null;
}

function lightbox(g,i) {
  modalFrame = {id:g.id, i};
  const set = g.media.length>1;
  const title = g.caption === 'Концепты' ? 'Концепт' : g.caption === 'Обложка' ? 'Обложка' : 'Кадр из игры';
  const caption = title + (set ? ` · ${i+1} / ${g.media.length}` : '');
  dialog.className = 'lightbox';
  dialog.innerHTML = `<img src="${photo(g.media[i])}" alt="${escapeText(g.title+' — '+caption)}">
    <button class="glass" data-act="dismiss" aria-label="Закрыть просмотр" title="Закрыть (Esc)">${icon('close')}</button>
    <div class="viewer-controls"><span id="modal-heading">${escapeText(caption)}</span>
      ${set ? `<button class="icon-btn" aria-label="Предыдущий кадр" data-step="-1">${icon('back')}</button>
        <button class="icon-btn" aria-label="Следующий кадр" data-step="1">${icon('next')}</button>`:''}
    </div>`;
  if (!dialog.open) dialog.showModal();
}

function stepFrame(delta) {
  const g = gameOf(modalFrame?.id || page);
  if (!g || g.media.length<2) return;
  const count = g.media.length;
  const index = ((modalFrame?.i ?? frames[g.id] ?? 0) + delta + count) % count;
  if (modalFrame) {
    lightbox(g,index);
    dialog.querySelector(`[data-step="${delta}"]`)?.focus({preventScroll:true});
  } else {
    frames[g.id] = index;
    stage.querySelector('.hero-art').src = photo(g.media[index]);
    stage.querySelector('.hero-toolbox').outerHTML = heroTools(g,index);
    stage.querySelector(`[data-step="${delta}"]`)?.focus({preventScroll:true});
  }
}

async function pickDir(title) {
  // The Rust backend revalidates the returned path. No access to legacy settings.
  if (!tauri.dialog) throw new Error('В этой версии нет диалога Windows. Введите путь вручную.');
  return tauri.dialog.open({directory:true,multiple:false,title});
}

function editFolder(g) {
  openModal('Подключить установленную игру',`
    <p>Укажите папку с файлом <strong>${escapeText(g.exe)}</strong>. RAMVERIC Launcher сверит установку с проверенными данными. Игра и сохранения останутся на месте.</p>
    <form id="link-form">
      <label for="install-path">Папка игры</label>
      <div class="input-group">
        <input id="install-path" type="text" required autocomplete="off" spellcheck="false"
          value="${escapeText(g.installed?.[0] || '')}" placeholder="Выберите папку или вставьте путь">
        <button class="secondary" type="button" id="browse-folder">${icon('folder')}Обзор</button>
      </div>
      <span class="hint" id="link-hint" role="status">При первом подключении проверяются все файлы. Это может занять несколько минут.</span>
      <div class="error" id="link-error" role="alert"></div>
      <div class="dialog-actions">
        <button type="button" class="link" id="link-proof" hidden>Проверить версию с ключом</button>
        <button type="button" class="secondary" data-act="dismiss">Отмена</button>
        <button type="submit" class="primary" id="link-confirm">Проверить папку</button>
      </div>
    </form>`);
  const field = $('install-path');
  field.focus();
  field.select();
  const form = $('link-form');
  const button = $('link-confirm');
  const error = $('link-error');
  const hint = $('link-hint');
  const proof = $('link-proof');
  $('browse-folder').onclick = async () => {
    try {
      const path = await pickDir('Папка с ' + g.exe);
      if (path) {field.value=path; error.textContent='';}
    } catch (e) { error.textContent=String(e); }
  };
  proof.onclick = () => {
    const current = field.value;
    keyPrompt(g,'link',current);
  };
  form.onsubmit = async ev => {
    ev.preventDefault();
    if (button.disabled) return;
    const path = field.value.trim().replace(/^"(.*)"$/,'$1');
    if (!path) {error.textContent='Выберите папку игры.';return;}
    button.disabled = true;
    field.disabled = true;
    $('browse-folder').disabled = true;
    proof.hidden = true;
    error.textContent = '';
    hint.textContent = 'Проверяем файлы на диске…';
    try {
      await run(g.id,{op:'link',path});
      delete byId[g.id];
      if (task?.id === g.id) task = null;
      finishDialog();
      go(g.id);
      toast('Установка проверена. Игра готова к запуску.');
    } catch (e) {
      if (!form.isConnected) return;
      error.textContent = String(e);
      proof.hidden = !/подтверждены|индекс|Размер файла|файлов игры|контрольная сумма/i.test(String(e));
      button.disabled = false;
      field.disabled = false;
      form.querySelector('#browse-folder').disabled = false;
      hint.textContent = '';
      field.focus();
    }
  };
}

async function run(id, action) {
  if (operation) throw new Error('Дождитесь завершения операции или поставьте загрузку на паузу.');
  const current = {id,op:action.op};
  operation = current;
  render();
  try {
    const result = await invoke('perform',{id,action});
    if (result?.view) updateState(result.view);
    return result;
  } finally {
    if (operation === current) operation = null;
    render();
  }
}

async function configure(choice) {
  try {
    updateState(await invoke('configure',{choice}));
    render();
    if (choice.op === 'library') toast('Новые установки будут в выбранной папке. Уже установленные игры остаются на месте.');
  } catch (e) {
    render();
    toast(String(e));
  }
}

async function verify(g,deep = false) {
  if (operation) {toast('Сначала завершите текущую операцию.');return;}
  try {
    await run(g.id,{op:deep?'deep':'validate'});
    delete byId[g.id];
    if (deep) toast('Проверка завершена. Все файлы совпадают.');
  } catch (e) {
    if (String(e) === 'Проверка отменена.') {toast(String(e));return;}
    byId[g.id] = String(e);
    if (page !== g.id) toast(String(e));
  }
  render();
}

async function play(g) {
  if (operation) {toast('Дождитесь завершения операции или приостановите загрузку.');return;}
  try {
    await run(g.id,{op:'play'});
    delete byId[g.id];
  } catch (e) {
    if (String(e) === 'Проверка отменена.') {toast(String(e));return;}
    byId[g.id] = String(e);
  }
  render();
}

async function changeLibrary() {
  if (operation) {toast('Приостановите загрузку, чтобы изменить папку.');return;}
  const path = await pickDir('Куда поместить папку RAMVERIC Games');
  if (!path || data.library===path) return;
  if (data.games.some(g => g.pending)) {
    confirmAction('Выбрать другой диск?', 'Уже полученные файлы останутся в прежней папке. На другом диске этот пакет начнёт загружаться заново.', 'Сменить папку',
      async () => configure({op:'library',path}));
  } else await configure({op:'library',path});
}

function confirmAction(title,text,label,fn) {
  openModal(title,`<p class="readable">${escapeText(text)}</p>
    <div id="confirm-error" class="error" role="alert"></div>
    <div class="dialog-actions"><button class="secondary" data-act="dismiss">Отмена</button>
      <button id="confirm" class="primary">${escapeText(label)}</button></div>`);
  const button = $('confirm');
  button.onclick = async () => {
    button.disabled = true;
    try {
      await fn();
      if (button.isConnected) finishDialog();
    } catch (e) {
      if ($('confirm-error')) $('confirm-error').textContent = String(e);
      else toast(String(e));
      button.disabled = false;
    }
  };
}

function keyPrompt(g,mode = 'install',path = '') {
  openModal(mode==='install'?'Установка игры':mode==='key'?'Ключ доступа':'Проверка версии',`
    <p>Для получения подписанного списка файлов ${escapeText(g.title)} нужен ключ доступа. RAMVERIC Launcher сохранит его отдельно под защитой Windows.</p>
    <form id="key-form">
      <label for="access-key">Ключ доступа</label>
      <input id="access-key" autocomplete="off" type="password" maxlength="4096" required
        placeholder="Введите ключ" spellcheck="false">
      <div class="error" role="alert" id="key-error"></div>
      <div class="dialog-actions">${!g.installed?'<button type="button" class="link" id="link-instead">Игра уже установлена</button>':''}
        <button type="button" class="secondary" data-act="dismiss">Отмена</button>
        <button type="submit" class="primary" id="send-key">Проверить</button>
      </div>
    </form>`);
  const field = $('access-key');
  const button = $('send-key');
  const error = $('key-error');
  field.focus();
  if ($('link-instead')) $('link-instead').onclick = () => editFolder(g);
  $('key-form').onsubmit = async ev => {
    ev.preventDefault();
    if (button.disabled) return;
    const key = field.value.trim();
    if (!key) {error.textContent='Укажите ключ доступа.';return;}
    field.value = '';
    button.textContent = 'Проверяем…';
    button.disabled = true;
    error.textContent = '';
    try {
      await check(g,mode,key,path);
    } catch (e) {
      error.textContent = String(e);
      button.textContent = 'Повторить';
      button.disabled = false;
      field.focus();
    }
  };
}

async function check(g, mode = 'install', key = null, path = '') {
  if (operation) {toast('Сейчас выполняется другая операция.');return;}
  if (!navigator.onLine) {
    const message = 'Нет подключения к интернету. Проверьте сеть и повторите загрузку. Установленная игра доступна без сети.';
    task = {id:g.id,phase:'error',text:'Загрузка недоступна',error:message};
    if (dialog.open) finishDialog();
    go('downloads');
    return;
  }
  if (g.key_required && !g.has_key && !key) {keyPrompt(g,mode,path);return;}
  task = {id:g.id,phase:'check',text:'Проверяем подпись и версию…'};
  const input = $('access-key');
  const origin = page;
  try {
    await run(g.id,{op:'check',key});
    const fresh = gameOf(g.id);
    task = fresh.pending ? {id:g.id,phase:'paused',text:'Загрузка приостановлена'} : null;
    if (input && !input.isConnected || page !== origin) {
      toast('Версия проверена. Откройте страницу игры.');
      return;
    }
    finishDialog();
    if (mode === 'link') {
      editFolder(fresh);
      $('install-path').value = path;
      $('link-hint').textContent = 'Подписанный список получен. Проверьте папку ещё раз.';
    } else if (mode === 'key') {
      toast('Доступ подтверждён. Ключ сохранён в RAMVERIC Launcher.');
    } else if (fresh.installed?.[1] === fresh.version && !byId[g.id]) {
      toast('Установлена последняя подтверждённая версия.');
    } else offer(fresh);
  } catch (e) {
    task = {id:g.id,phase:'error',text:'Не удалось получить пакет',error:String(e)};
    if (String(e).includes('Проверка отменена')) {task = null;return;}
    if (input?.isConnected && dialog.open) throw e;
    go('downloads');
  } finally {render();}
}

function offer(g) {
  if (!g.digest) return check(g);
  const updating = !!g.installed;
  const label = updating ? 'Обновить' : 'Установить';
  openModal(`${label} ${g.title}`,`
    <p>Версия <strong>${escapeText(g.version)}</strong> · ${bytes(g.size)} на диске</p>
    <div class="line"></div>
    <p class="success">${icon('shield')} Подпись манифеста проверена</p>
    <p class="path readable">${escapeText(data.library)}\\RAMVERIC Games\\${g.id}</p>
    <span class="hint">Файлы будут проверены перед запуском. ${updating?
      'Прежняя версия останется на диске. Для локальных сохранений новая копия будет использовать ту же папку Saved. Не удаляйте прежнюю папку.':
      'Для каждой версии создаётся отдельная папка.'}</span>
    <div class="dialog-actions">
      <button data-act="dismiss" class="secondary">Отмена</button>
      <button id="start-transfer" class="primary">${icon('down')}${label}</button>
    </div>`);
  $('start-transfer').onclick = () => {
    finishDialog();
    transfer(g);
  };
}

async function transfer(g) {
  if (operation) {toast('Сейчас выполняется другая операция.');return;}
  if (!g.digest || !g.prepared && (!navigator.onLine || g.key_required && !g.has_key)) {await check(g);return;}
  task = {id:g.id,phase:'download',text:'Подготовка загрузки…',canResume:true};
  go('downloads');
  try {
    const result = await run(g.id,{op:'transfer',digest:g.digest});
    if (result.paused) {
      task.phase = 'paused';
      task.text = 'Загрузка приостановлена';
    } else {
      task = {id:g.id,phase:'done',text:'Готово к запуску'};
      delete byId[g.id];
      toast(g.title + ' — установка проверена.');
    }
  } catch (error) {
    updateState(await invoke('snapshot'));
    task = {id:g.id,phase:'error',text:'Загрузка остановлена',error:String(error),canResume:true,progress:task?.progress};
  } finally {render();}
}

async function checkLauncher() {
  if (checkingLauncher) return;
  if (offeredVersion) {
    const version = offeredVersion;
    confirmAction('Обновить RAMVERIC Launcher?',
      'После проверки подписи откроется установщик версии ' + version + '. Лаунчер закроется. Игры и сохранения останутся на месте.',
      'Обновить', async () => {
        if (operation || data.running.length) throw Error('Закройте игру и приостановите загрузки перед обновлением.');
        checkingLauncher = true;
        launcherStatus = 'Проверяем установщик…';
        render();
        try { await invoke('launcher_update',{version}); }
        catch (e) {
          offeredVersion = null;
          launcherStatus = String(e);
          throw e;
        } finally {checkingLauncher = false;render();}
      });
    return;
  }
  checkingLauncher = true;
  launcherStatus = 'Проверяем обновления…';
  render();
  try {
    offeredVersion = await invoke('launcher_check');
    launcherStatus = offeredVersion ? 'Доступна версия ' + offeredVersion : 'Установлена последняя версия.';
  } catch (e) {
    launcherStatus = 'Не удалось проверить обновления. ' + String(e);
  } finally {checkingLauncher = false;render();}
}

async function act(button) {
  const g = gameOf(button.dataset.id || page);
  switch (button.dataset.act) {
    case 'dismiss': finishDialog(); break;
    case 'launcher': await checkLauncher(); break;
    case 'library': await changeLibrary(); break;
    case 'link': editFolder(g); break;
    case 'verify': await verify(g,true); break;
    case 'play': await play(g); break;
    case 'install': await check(g); break;
    case 'check': await check(g,'check'); break;
    case 'offer': offer(g); break;
    case 'downloads': go('downloads'); break;
    case 'resume': await transfer(g); break;
    case 'key': keyPrompt(g,'key'); break;
    case 'forget':
      confirmAction('Забыть ключ?', 'Из RAMVERIC Launcher будет удалён только ключ загрузки. Установленная игра останется доступна.', 'Забыть ключ',
        async () => run(g.id,{op:'forget_key'}));
      break;
    case 'cancel-check':
      if (operation?.id === g.id && ['play','deep'].includes(operation.op)) {
        button.disabled = true;
        await invoke('pause');
      }
      break;
    case 'unlink':
      confirmAction('Отключить папку в RAMVERIC Launcher?',
        `Путь ${g.installed[0]} останется на диске вместе с игрой и сохранениями. RAMVERIC Launcher перестанет использовать его. Снова подключить игру можно через «Указать папку».`, 'Отключить',
        async () => {
          await run(g.id,{op:'unlink'});
          delete byId[g.id];
          if (task?.id === g.id) task = null;
          go(g.id);
          toast('Папка отключена. Файлы остались на месте.');
        });
      break;
    case 'rollback':
      confirmAction('Вернуться к предыдущей версии?',
        `После проверки будет подключена папка ${g.previous[0]}. Обе версии останутся на диске.`, 'Проверить и вернуть',
        async () => {await run(g.id,{op:'rollback'});delete byId[g.id];task=null;go(g.id);});
      break;
    case 'pause':
      if (task?.phase === 'download') {
        task.pausing = true;
        render();
        await invoke('pause');
      }
      break;
    case 'notes':
      openModal('Последние изменения',g.news.map(n=>
        `<article><div class="news-meta"><span class="release">${escapeText(n.version)}</span>
          <span>${escapeText(date(n.date))}</span></div><p>${escapeText(n.text)}</p></article>`).join(''),true);
      break;
    case 'log': {
      const log = await invoke('error_log');
      const entries = log ? log.split('\n').map(line => {
        const [time,area,reason] = line.split('\t');
        return `<div class="log"><strong>${escapeText(new Date(Number(time)*1000).toLocaleString('ru-RU'))} · ${escapeText(area)}</strong>${escapeText(reason)}</div>`;
      }).join('') : 'В журнале пока нет ошибок.';
      openModal('Журнал ошибок',`<div id="log-body">${entries}</div>`,true);
      break;
    }
  }
}

document.addEventListener('click', event => {
  const button = event.target.closest('button');
  if (!button || button.disabled) return;
  if (button.dataset.nav) go(button.dataset.nav);
  else if (button.dataset.step) stepFrame(Number(button.dataset.step));
  else if (button.dataset.view) lightbox(gameOf(page),Number(button.dataset.view));
  else if (button.dataset.act) act(button).catch(e=>toast(String(e)));
});
document.addEventListener('keydown', event => {
  if (!data || event.altKey || event.metaKey) return;
  const key = event.key;
  if (dialog.open) {
    if (modalFrame && (key === 'ArrowLeft'||key === 'ArrowRight')) {
      event.preventDefault();
      stepFrame(key === 'ArrowRight'?1:-1);
    }
    return;
  }
  if (event.ctrlKey && /^[1-4]$/.test(key)) {
    event.preventDefault();
    go(data.games[Number(key)-1].id,true);
    return;
  }
  const nav = [...document.querySelectorAll('#navigation button[data-nav]')];
  const current = nav.indexOf(event.target);
  if (current>=0 && ['ArrowDown','ArrowUp','Home','End'].includes(key)) {
    const i = key==='Home'?0:key==='End'?nav.length-1:(current+nav.length+(key==='ArrowDown'?1:-1))%nav.length;
    event.preventDefault();
    go(nav[i].dataset.nav,true);
  }
  if (gameOf(page) && (key === 'ArrowLeft'||key === 'ArrowRight')) {
    event.preventDefault();
    stepFrame(key === 'ArrowRight'?1:-1);
  }
});
document.addEventListener('change', event => {
  if (event.target.id === 'theme') configure({op:'theme',value:event.target.value});
  if (event.target.id === 'direct') configure({op:'direct',value:event.target.checked});
});
dialog.addEventListener('close', () => {
  if (dialog.open) return;
  if (operation && ['check','link','rollback'].includes(operation.op)) invoke('pause').catch(()=>{});
  modalFrame = null;
  dialog.replaceChildren();
  dialog.className = '';
});
dialog.addEventListener('click', event => {
  if (event.target !== dialog) return;
  const box = dialog.getBoundingClientRect();
  if (event.clientX<box.left || event.clientX>box.right || event.clientY<box.top || event.clientY>box.bottom) finishDialog();
});
window.addEventListener('online', netStatus);
window.addEventListener('offline', netStatus);

async function boot() {
  const win = tauri.window.getCurrentWindow();
  $('min-window').onclick = () => win.minimize();
  $('size-window').onclick = () => win.toggleMaximize();
  $('close-window').onclick = () => win.close();
  await tauri.event.listen('verification',({payload}) => {
    if (!operation || operation.id !== payload.id) return;
    operation.progress = payload.progress;
    paintVerification();
  });
  await tauri.event.listen('transfer',({payload}) => {
    if (task?.id !== payload.id || task.phase !== 'download') return;
    task.progress = payload.progress;
    if (payload.progress.file === 'Завершение установки' && !task.finalizing) {
      task.finalizing = true;
      if (page === 'downloads') render();
    }
    paintProgress();
  });
  await tauri.event.listen('game-exit',async ({payload}) => {
    updateState(await invoke('snapshot'));
    render();
    if (payload.code !== 0) toast('Игра завершилась с кодом ' + payload.code + '. Откройте журнал ошибок.');
  });
  updateState(await invoke('snapshot'));
  go('fotw');
  if (data.warning) toast(data.warning);
  for (const g of data.games.filter(g=>g.installed)) await verify(g);
}
boot().catch(() => {
  stage.innerHTML = '<div class="startup">Не удалось открыть библиотеку. Перезапустите RAMVERIC Launcher.</div>';
});
