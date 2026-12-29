'use strict';

const { invoke } = window.__TAURI__.core;
const MAX_TORRENT_BYTES = 16 * 1024 * 1024;

const $ = (id) => document.getElementById(id);
const listEl = $('downloads');
const rows = new Map();

const STATES = {
  starting: 'Starting',
  metadata: 'Fetching details',
  verifying: 'Checking files',
  downloading: 'Downloading',
  paused: 'Paused',
  finishing: 'Finishing',
  complete: 'Complete',
  stopped: 'Stopped',
  failed: 'Failed',
};

function bytes(n) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i += 1;
  }
  return `${i === 0 ? n : n.toFixed(n < 10 ? 2 : 1)} ${units[i]}`;
}

function duration(secs) {
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m ${secs % 60}s`;
  if (secs < 86400) return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
  return `${Math.floor(secs / 86400)}d ${Math.floor((secs % 86400) / 3600)}h`;
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

let noticeTimer;
function notify(message) {
  const notice = $('notice');
  notice.textContent = message;
  notice.hidden = false;
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => { notice.hidden = true; }, 6000);
}

async function act(command, args) {
  try {
    await invoke(command, args);
    $('notice').hidden = true;
    await refresh();
    return true;
  } catch (error) {
    notify(String(error));
    return false;
  }
}

function createRow(id) {
  const item = el('li', 'item');
  const top = el('div', 'top');
  const name = el('div', 'name');
  const actions = el('div', 'actions');
  const toggle = el('button', '', 'Pause');
  toggle.type = 'button';
  const remove = el('button', '', 'Remove');
  remove.type = 'button';
  actions.append(toggle, remove);
  top.append(name, actions);

  const progress = el('div', 'progress');
  const fill = el('div');
  progress.append(fill);
  progress.setAttribute('role', 'progressbar');
  progress.setAttribute('aria-valuemin', '0');
  progress.setAttribute('aria-valuemax', '100');

  const stats = el('div', 'stats');
  item.append(top, progress, stats);

  toggle.addEventListener('click', () => act(toggle.dataset.command, { id }));
  remove.addEventListener('click', () => {
    if (remove.dataset.armed) {
      act('remove', { id });
      return;
    }
    // A second tap confirms; downloaded files are never deleted.
    remove.dataset.armed = '1';
    remove.textContent = 'Confirm';
    setTimeout(() => {
      delete remove.dataset.armed;
      remove.textContent = 'Remove';
    }, 3000);
  });

  return { item, name, toggle, progress, fill, stats };
}

function updateRow(row, d) {
  row.item.className = `item ${d.state}`;
  row.name.textContent = d.name;

  const checking = d.checked && d.checked[1] > 0;
  const percent = checking
    ? (d.checked[0] / d.checked[1]) * 100
    : d.total_bytes > 0 ? Math.min(100, (d.done_bytes / d.total_bytes) * 100) : 0;
  row.fill.style.width = `${percent}%`;
  row.progress.setAttribute('aria-valuenow', percent.toFixed(0));

  const resumable = d.state === 'paused' || d.state === 'failed' || d.state === 'stopped';
  row.toggle.hidden = d.state === 'complete';
  row.toggle.textContent = d.state === 'paused' ? 'Resume' : resumable ? 'Retry' : 'Pause';
  row.toggle.dataset.command = resumable ? 'resume' : 'pause';

  const parts = [el('span', 'state', STATES[d.state] || d.state)];
  if (checking) {
    parts.push(el('span', '', `${percent.toFixed(0)}% checked  ·  ${bytes(d.total_bytes)}`));
  } else if (d.total_bytes > 0) {
    const size = d.state === 'complete'
      ? bytes(d.total_bytes)
      : `${percent.toFixed(1)}%  ·  ${bytes(d.done_bytes)} of ${bytes(d.total_bytes)}`;
    parts.push(el('span', '', size));
  }
  if (d.state === 'downloading' || d.state === 'metadata') {
    if (d.state === 'downloading') parts.push(el('span', '', `${bytes(d.rate)}/s`));
    parts.push(el('span', '', `${d.peers} ${d.peers === 1 ? 'peer' : 'peers'}`));
    if (d.eta_secs !== null) parts.push(el('span', '', `${duration(d.eta_secs)} left`));
  }
  if (d.state === 'complete' && d.folder) {
    parts.push(el('span', 'folder', `in ${wrappable(d.folder)}`));
  }
  if (d.error) parts.push(el('span', 'error', d.error));
  row.stats.replaceChildren(...parts);
}

async function refresh() {
  let downloads;
  try {
    downloads = await invoke('list');
  } catch (error) {
    notify(String(error));
    return;
  }
  const seen = new Set();
  for (const d of downloads) {
    seen.add(d.id);
    let row = rows.get(d.id);
    if (!row) {
      row = createRow(d.id);
      rows.set(d.id, row);
      listEl.prepend(row.item);
    }
    updateRow(row, d);
  }
  for (const [id, row] of rows) {
    if (!seen.has(id)) {
      row.item.remove();
      rows.delete(id);
    }
  }
  $('empty').hidden = downloads.length > 0;
}

$('add').addEventListener('submit', async (event) => {
  event.preventDefault();
  const input = $('magnet');
  const uri = input.value.trim();
  if (!uri) {
    input.focus();
    return;
  }
  if (await act('add_magnet', { uri })) input.value = '';
});

$('open-file').addEventListener('click', () => $('file').click());

$('file').addEventListener('change', async (event) => {
  const file = event.target.files[0];
  event.target.value = '';
  if (!file) return;
  if (file.size > MAX_TORRENT_BYTES) {
    notify('That file is too large to be a torrent.');
    return;
  }
  const data = new Uint8Array(await file.arrayBuffer());
  await act('add_torrent', { bytes: Array.from(data) });
});

$('reveal').addEventListener('click', () => act('reveal'));

// Zero-width spaces let a long path wrap at its separators.
function wrappable(path) {
  return path.replace(/([\/\\])/g, '$1\u200b');
}

// Shows where new downloads are saved, with a picker where there is a choice.
async function showLocations() {
  let about;
  try {
    about = await invoke('about');
  } catch (error) {
    notify(String(error));
    return;
  }
  $('saved-to').textContent = about.output
    ? `Saving to ${wrappable(about.output)}`
    : 'No folder can be written to. Allow storage access to download.';
  $('reveal').hidden = !about.can_reveal;

  const select = $('location');
  const options = about.locations.map((place) => {
    const option = el('option', '', place.label);
    option.value = place.id;
    option.selected = place.selected;
    return option;
  });
  select.replaceChildren(...options);
  $('location-label').hidden = about.locations.length < 2;
}

$('location').addEventListener('change', async (event) => {
  await act('set_location', { id: event.target.value });
  await showLocations();
});

async function start() {
  await showLocations();
  await refresh();
  // Poll only while the window is visible.
  setInterval(() => {
    if (!document.hidden) refresh();
  }, 1000);
  // Storage can change while the app is away: a card goes in or comes out,
  // or access is allowed in the system's settings.
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) return;
    refresh();
    showLocations();
  });
  // Sent by the Android app once a permission prompt has been answered.
  window.addEventListener('storage-changed', showLocations);
}

start();
