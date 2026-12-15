import { formatVerification, isNewerRevision, repositorySummary, statusAnnouncement } from './status.mjs';

const { invoke, Channel } = window.__TAURI__.core;
const list = document.querySelector('#repositories');
const aggregate = document.querySelector('#aggregate');
const attention = document.querySelector('#attention');
const connection = document.querySelector('#connection');
const announcement = document.querySelector('#announcement');
const header = document.querySelector('.header');
const footer = document.querySelector('footer');
const repositories = new Map();
let revision = null;
let model = null;
let announcedModel = null;
let lastHeight = null;

function element(tag, className, parent) {
  const node = document.createElement(tag);
  node.className = className;
  parent.append(node);
  return node;
}
function setText(node, value) {
  if (node.textContent !== value) node.textContent = value;
}
function setState(node, value, neutral = false) {
  setText(node, value);
  node.dataset.state = neutral ? "neutral" : value;
}
function fit() {
  // Sum the content, not the list viewport, which can be clamped or stretched.
  const style = getComputedStyle(list);
  const content = [...list.children].reduce((sum, child) => sum + child.getBoundingClientRect().height + parseFloat(getComputedStyle(child).marginBottom), 0);
  const height = Math.ceil(header.getBoundingClientRect().height + content + parseFloat(style.paddingTop) + parseFloat(style.paddingBottom) + footer.getBoundingClientRect().height);
  if (height !== lastHeight) {
    lastHeight = height;
    invoke('fit_status', { contentHeight: height }).catch(() => {});
  }
}
function makeRepository(repo) {
  const details = document.createElement('details');
  const summary = element('summary', '', details);
  element('span', 'chevron', summary).setAttribute('aria-hidden', 'true');
  const copy = element('span', 'repo-copy', summary);
  const name = element('span', 'repo-name', copy);
  const meta = element('div', 'repo-meta', copy);
  const state = element('span', 'state', summary);
  const destinationList = element('div', 'destination-list', details);
  details.addEventListener('toggle', () => requestAnimationFrame(fit));
  details.open = repo.defaultOpen;
  return { details, name, meta, state, destinationList, destinations: new Map() };
}
function makeDestination(parent) {
  const node = element('div', 'destination', parent);
  const head = element('div', 'destination-head', node);
  const name = element('span', 'destination-name', head);
  const state = element('span', 'state', head);
  const detail = element('div', 'destination-detail', node);
  return { node, name, state, detail };
}
function detailText(destination, now) {
  const parts = [];
  if (!destination.enabled) parts.push('Disabled');
  if (destination.lastResult) parts.push('Last result');
  if (destination.stale) parts.push('Stale');
  if (destination.reason) parts.push(destination.reason);
  const verified = formatVerification(destination.verifiedAtMs, now);
  if (verified) {
    const label = destination.outcome === 'Synchronized' && !destination.stale && !destination.lastResult ? 'Verified' : 'Last verified';
    parts.push(`${label} ${verified.age}${verified.age === verified.exact ? '' : ` | ${verified.exact}`}`);
  }
  return parts.join(' | ');
}
function patchRepository(view, repo, now) {
  setText(view.name, repo.name);
  setState(view.state, repo.state, repo.stale);
  setText(view.meta, repositorySummary(repo, now));
  const keys = new Set();
  let cursor = view.destinationList.firstElementChild;
  for (const destination of repo.destinations) {
    keys.add(destination.key);
    let item = view.destinations.get(destination.key);
    if (!item) {
      item = makeDestination(view.destinationList);
      view.destinations.set(destination.key, item);
    }
    setText(item.name, destination.name);
    setState(item.state, destination.outcome, destination.stale || !destination.enabled || destination.lastResult);
    setText(item.detail, detailText(destination, now));
    if (item.node !== cursor) view.destinationList.insertBefore(item.node, cursor);
    cursor = item.node.nextElementSibling;
  }
  for (const [key, item] of view.destinations) if (!keys.has(key)) {
    item.node.remove();
    view.destinations.delete(key);
  }
  if (!view.noEnabled) view.noEnabled = element('div', 'destination-detail no-enabled', view.destinationList);
  setText(view.noEnabled, repo.enabledCount === 0 ? 'No enabled destinations' : '');
  view.destinationList.append(view.noEnabled);
}
function render(reset = false, announce = true) {
  if (!model) return;
  const focused = document.activeElement;
  const bounds = list.getBoundingClientRect();
  const disclosure = focused?.closest('details');
  const focusedRect = disclosure?.getBoundingClientRect();
  const focusAnchor = disclosure && list.contains(disclosure) && focusedRect.bottom > bounds.top && focusedRect.top < bounds.bottom ? focused : null;
  const surviving = new Set(model.repositories.map(repo => repo.key));
  const survivingNodes = new Set([...repositories].filter(([key]) => surviving.has(key)).map(([, view]) => view.details));
  const visibleAnchor = !focusAnchor && [...list.children].find(node => {
    if (!survivingNodes.has(node)) return false;
    const rect = node.getBoundingClientRect();
    return rect.bottom > bounds.top && rect.top < bounds.bottom;
  });
  const anchor = focusAnchor || visibleAnchor;
  const oldTop = anchor ? anchor.getBoundingClientRect().top : null;
  const oldScroll = list.scrollTop;
  setText(aggregate, model.aggregate);
  setText(connection, model.connected ? 'Connected' : '');
  const count = model.attentionCount;
  setText(attention, count > 0 ? `${count} ${count === 1 ? 'repository needs' : 'repositories need'} attention` : '');
  const now = Date.now();
  const keys = new Set();
  let cursor = list.firstElementChild;
  for (const repo of model.repositories) {
    keys.add(repo.key);
    let view = repositories.get(repo.key);
    if (!view) {
      view = makeRepository(repo);
      repositories.set(repo.key, view);
    }
    if (reset) view.details.open = repo.defaultOpen;
    patchRepository(view, repo, now);
    if (view.details !== cursor) list.insertBefore(view.details, cursor);
    cursor = view.details.nextElementSibling;
  }
  for (const [key, view] of repositories) if (!keys.has(key)) {
    view.details.remove();
    repositories.delete(key);
  }
  let empty = list.querySelector('.empty');
  if (model.connected && model.repositories.length === 0) {
    if (!empty) empty = element('div', 'empty', list);
    setText(empty, 'No repositories');
  } else if (empty) empty.remove();
  if (reset) list.scrollTop = 0;
  else {
    list.scrollTop = oldScroll;
    if (oldTop !== null && anchor.isConnected) {
      if (focusAnchor) focusAnchor.focus({ preventScroll: true });
      list.scrollTop += anchor.getBoundingClientRect().top - oldTop;
    }
  }
  if (announce) {
    const message = statusAnnouncement(model, announcedModel);
    if (message) setText(announcement, message);
    announcedModel = model;
  }
  requestAnimationFrame(fit);
}
const channel = new Channel();
channel.onmessage = event => {
  if (!event || !['status', 'opened'].includes(event.type)) return;
  const newer = isNewerRevision(event.revision, revision);
  const equalOpen = event.type === 'opened' && event.revision === revision;
  if (!newer && !equalOpen) return;
  revision = event.revision;
  model = event.model;
  render(event.type === 'opened', true);
};
invoke('subscribe_status', { channel }).catch(() => {});
const reveal = document.querySelector('#reveal');
const configStatus = document.querySelector('#config-status');
function setConfigAvailability(value) {
  reveal.hidden = value === 'hidden';
  reveal.disabled = value !== 'available';
  setText(configStatus, value === 'unavailable' ? 'Config unavailable. Relaunch the preview to check again.' : '');
  requestAnimationFrame(fit);
}
invoke('config_availability').then(setConfigAvailability).catch(() => {});
reveal.addEventListener('click', () => invoke('reveal_config').catch(() => setConfigAvailability('unavailable')));
document.querySelector('#quit').addEventListener('click', () => invoke('quit_mesh'));
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') {
    event.preventDefault();
    invoke('dismiss_status');
  }
});
document.addEventListener('visibilitychange', () => { if (!document.hidden) render(false, false); });
setInterval(() => { if (!document.hidden) render(false, false); }, 60000);
new ResizeObserver(() => requestAnimationFrame(fit)).observe(document.body);
